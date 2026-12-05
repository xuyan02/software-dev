use super::context::Context;
use super::typed_value::{NodeError, TypedValue};
use crate::convert;
use crate::def::{FnNodeDef, LlmNodeDef};
use crate::llm::parse::{parse_json_content, tool_error_json};
use crate::llm::tool::codes;
use crate::llm::{DEFAULT_MAX_TOOL_ROUNDS, LlmImage, LlmMessage, LlmRequest};
use crate::schema::SchemaId;
use async_trait::async_trait;
use mlua::LuaSerdeExt;
use serde_json::json;
use std::collections::HashMap;
use template_core::{Scope, Template};

#[async_trait(?Send)]
pub trait Node {
    fn input_schemas(&self) -> &[SchemaId];
    fn output_schema(&self) -> &SchemaId;

    async fn run(&self, ctx: &mut Context, input: TypedValue) -> Result<TypedValue, NodeError>;
}

pub struct LlmNode {
    def: LlmNodeDef,
    system: Vec<Template>,
    users: HashMap<SchemaId, Template>,
}

impl LlmNode {
    /// `system_prompts` are the already-resolved texts, in declaration order.
    pub fn new(def: LlmNodeDef, system_prompts: Vec<String>) -> Result<Self, NodeError> {
        let mut system = Vec::with_capacity(system_prompts.len());

        for prompt in system_prompts {
            system
                .push(Template::parse(&prompt).map_err(|error| NodeError::Llm(error.to_string()))?);
        }

        let mut users = HashMap::new();

        for (schema, prompt) in &def.user_prompts {
            let template =
                Template::parse(prompt).map_err(|error| NodeError::Llm(error.to_string()))?;
            users.insert(schema.clone(), template);
        }

        Ok(Self { def, system, users })
    }
}

#[async_trait(?Send)]
impl Node for LlmNode {
    fn input_schemas(&self) -> &[SchemaId] {
        &self.def.input_schemas
    }

    fn output_schema(&self) -> &SchemaId {
        &self.def.output_schema
    }

    async fn run(&self, ctx: &mut Context, input: TypedValue) -> Result<TypedValue, NodeError> {
        let input_value = input.value;
        let input_data = convert::to_data(&input_value).map_err(NodeError::Other)?;
        let context_data = convert::to_data(&json!({
            "task": ctx.task.clone(),
            "state": ctx.state.clone(),
        }))
        .map_err(NodeError::Other)?;

        let mut prompt_scope = Scope::new();
        prompt_scope.set_root("input", input_data.clone());
        prompt_scope.set_root("ctx", context_data.clone());

        let user = match self.users.get(&input.schema) {
            Some(template) => template
                .render(&prompt_scope)
                .map_err(|error| NodeError::Llm(error.to_string()))?,
            None => format!("{}:\n{}", input.schema, input_value),
        };

        let raw_schema = self
            .def
            .llm_schema
            .as_deref()
            .unwrap_or(&self.def.output_schema);
        let schema_value = ctx
            .schemas
            .get(raw_schema)
            .map(|schema| schema.schema.clone());

        let mut system_parts = Vec::with_capacity(self.system.len());

        for template in &self.system {
            let rendered = template
                .render(&prompt_scope)
                .map_err(|error| NodeError::Llm(error.to_string()))?;

            if !rendered.trim().is_empty() {
                system_parts.push(rendered);
            }
        }

        let mut system = system_parts.join("\n\n");

        if let Some(schema) = &schema_value {
            system.push_str("\n\nReturn only one JSON value matching this schema:\n");
            system.push_str(&schema.to_string());
        }

        let model = ctx
            .model
            .clone()
            .ok_or_else(|| NodeError::Llm("llm model is not configured".to_owned()))?;
        let model_name = ctx.model_name.clone();
        let params = ctx.llm_params.clone();
        // Tool choice is runtime configuration, not graph configuration.
        let tools = ctx
            .llm_tools
            .as_ref()
            .map(|registry| registry.definitions())
            .unwrap_or_default();
        let tool_context = ctx.tool_context().clone();

        let mut messages = Vec::new();

        if !system.trim().is_empty() {
            messages.push(LlmMessage::system(system));
        }
        messages.push(LlmMessage::user(user));

        let mut output_retries = 0u8;
        let max_tool_rounds = params.max_tool_rounds.unwrap_or(DEFAULT_MAX_TOOL_ROUNDS);
        let mut tool_rounds = 0usize;

        loop {
            tracing::info!("llm {} messages", messages.len());
            let started = std::time::Instant::now();
            let complete = model.complete(LlmRequest {
                model: model_name.clone(),
                params: params.clone(),
                messages: messages.clone(),
                tools: tools.clone(),
                response_schema: schema_value.clone(),
            });
            let response = match params.timeout {
                Some(limit) => tokio::time::timeout(limit, complete).await.map_err(|_| {
                    NodeError::Llm(format!("llm request timed out after {limit:?}"))
                })?,
                None => complete.await,
            }
            .map_err(|error| NodeError::Llm(error.to_string()))?;

            tracing::info!(
                "llm {}ms {}in/{}out",
                started.elapsed().as_millis(),
                response.usage.input_tokens,
                response.usage.output_tokens
            );
            ctx.add_usage(response.usage);

            let message = response.message;
            messages.push(message.clone());

            if message.tool_calls.is_empty() {
                let raw = match parse_json_content(&message.content) {
                    Ok(raw) => match ctx.validate(raw_schema, &raw) {
                        Ok(()) => raw,
                        Err(error) if output_retries == 0 => {
                            output_retries += 1;
                            messages.push(LlmMessage::user(format!(
                                "Your previous response was invalid: {error}\n\
                                 Return only one JSON value matching the required schema."
                            )));
                            continue;
                        }
                        Err(error) => return Err(error),
                    },
                    Err(error) if output_retries == 0 => {
                        output_retries += 1;
                        messages.push(LlmMessage::user(format!(
                            "Your previous response was invalid: {error}\n\
                             Return only one JSON value matching the required schema."
                        )));
                        continue;
                    }
                    Err(error) => return Err(NodeError::Llm(error)),
                };

                let output = match &self.def.transform {
                    Some(transform) => {
                        let raw_data = convert::to_data(&raw).map_err(NodeError::Other)?;
                        let mut transform_scope = Scope::new();
                        transform_scope.set_root("input", input_data.clone());
                        transform_scope.set_root("llm", raw_data);
                        transform_scope.set_root("ctx", context_data.clone());

                        let value = transform
                            .eval(&mut transform_scope)
                            .map_err(|error| NodeError::Other(error.to_string()))?;

                        convert::from_data(&value).map_err(NodeError::Other)?
                    }
                    None => raw,
                };

                ctx.validate(&self.def.output_schema, &output)?;

                return Ok(TypedValue {
                    schema: self.def.output_schema.clone(),
                    value: output,
                });
            }

            tool_rounds += 1;
            if tool_rounds > max_tool_rounds {
                return Err(NodeError::Llm(format!(
                    "llm node `{}` ran {max_tool_rounds} tool rounds without a final answer",
                    self.def.name
                )));
            }

            let registry = ctx.llm_tools.clone();

            for call in message.tool_calls {
                let mut images = Vec::new();
                let content = if let Some(error) = &call.argument_error {
                    tool_error_json(codes::INVALID_ARGUMENTS, error)
                } else {
                    match &registry {
                        Some(registry) => {
                            match registry
                                .call(&call.name, call.arguments, &tool_context)
                                .await
                            {
                                Ok(output) => {
                                    images = output
                                        .images
                                        .into_iter()
                                        .map(|image| LlmImage {
                                            media_type: image.media_type,
                                            data_base64: image.data_base64,
                                        })
                                        .collect();
                                    serde_json::Value::String(output.content)
                                }
                                Err(error) => tool_error_json(error.code, &error.message),
                            }
                        }
                        None => {
                            tool_error_json(codes::UNKNOWN_TOOL, "no tool registry is configured")
                        }
                    }
                };

                let content = match content {
                    serde_json::Value::String(text) => text,
                    value => value.to_string(),
                };

                messages.push(LlmMessage::tool(call.id, content));

                if !images.is_empty() {
                    messages.push(
                        LlmMessage::user("Images returned by the previous tool call.")
                            .with_images(images),
                    );
                }
            }
        }
    }
}

pub struct FnNode {
    def: FnNodeDef,
}

impl FnNode {
    pub fn new(def: FnNodeDef) -> Self {
        Self { def }
    }
}

#[async_trait(?Send)]
impl Node for FnNode {
    fn input_schemas(&self) -> &[SchemaId] {
        &self.def.input_schemas
    }

    fn output_schema(&self) -> &SchemaId {
        &self.def.output_schema
    }

    async fn run(&self, ctx: &mut Context, input: TypedValue) -> Result<TypedValue, NodeError> {
        let script = self
            .def
            .scripts
            .iter()
            .find(|script| {
                script
                    .input_schemas
                    .iter()
                    .any(|schema| schema == &input.schema)
            })
            .ok_or_else(|| {
                NodeError::Other(format!(
                    "no script for input schema `{}` in fn node `{}`",
                    input.schema, self.def.name
                ))
            })?;

        let lua = mlua::Lua::new_with(mlua::StdLib::ALL_SAFE, mlua::LuaOptions::default())
            .map_err(lua_error)?;

        let globals = lua.globals();
        globals
            .set("input", lua.to_value(&input.value).map_err(lua_error)?)
            .map_err(lua_error)?;

        let context_value = json!({
            "task": ctx.task.clone(),
            "state": ctx.state.clone(),
        });
        globals
            .set("ctx", lua.to_value(&context_value).map_err(lua_error)?)
            .map_err(lua_error)?;

        let tools = ctx.tools.clone();
        let tool_context = ctx.tool_context().clone();
        let tool = lua
            .create_async_function(move |lua, (name, arguments): (String, mlua::Value)| {
                let tools = tools.clone();
                let tool_context = tool_context.clone();
                async move {
                    let tools = tools.as_ref().ok_or_else(|| {
                        mlua::Error::RuntimeError("tool runtime is not configured".to_owned())
                    })?;

                    let arguments: serde_json::Value = lua.from_value(arguments)?;
                    let result = tools
                        .call(&name, &arguments, &tool_context)
                        .await
                        .map_err(mlua::Error::RuntimeError)?;

                    lua.to_value(&result)
                }
            })
            .map_err(lua_error)?;
        globals.set("tool", tool).map_err(lua_error)?;

        let log = lua.create_table().map_err(lua_error)?;
        for level in ["info", "warn", "error"] {
            let closure_level = level.to_owned();
            let key = level.to_owned();
            let function = lua
                .create_function(move |_, message: String| {
                    match closure_level.as_str() {
                        "info" => tracing::info!("{}", message),
                        "warn" => tracing::warn!("{}", message),
                        "error" => tracing::error!("{}", message),
                        _ => {}
                    }
                    Ok(())
                })
                .map_err(lua_error)?;
            log.set(key, function).map_err(lua_error)?;
        }
        globals.set("log", log).map_err(lua_error)?;

        let value: mlua::Value = lua
            .load(&script.source)
            .eval_async()
            .await
            .map_err(lua_error)?;
        let output: serde_json::Value = lua.from_value(value).map_err(lua_error)?;

        ctx.validate(&self.def.output_schema, &output)?;

        Ok(TypedValue {
            schema: self.def.output_schema.clone(),
            value: output,
        })
    }
}

fn lua_error(error: mlua::Error) -> NodeError {
    NodeError::Lua(error.to_string())
}
