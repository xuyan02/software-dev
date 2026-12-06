use super::context::Context;
use super::typed_value::{NodeError, TypedValue};
use crate::convert;
use crate::def::{FnNodeDef, LlmNodeDef};
use crate::llm::parse::{parse_json_content, tool_error_json};
use crate::llm::tool::codes;
use crate::llm::{
    DEFAULT_MAX_OUTPUT_RETRIES, DEFAULT_MAX_TOOL_ROUNDS, LlmImage, LlmMessage, LlmRequest,
    ModelError,
};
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

        let mut output_retries = 0u32;
        let max_output_retries = params
            .max_output_retries
            .unwrap_or(DEFAULT_MAX_OUTPUT_RETRIES);
        let max_tool_rounds = params.max_tool_rounds.unwrap_or(DEFAULT_MAX_TOOL_ROUNDS);
        let mut tool_rounds = 0usize;
        // Compaction is driven by the provider's own prompt count, never by a
        // local token estimate. The levels are structural: keep the newest N
        // tool results, compact every older one away.
        const COMPACT_KEEP_TOOL_RESULTS: [usize; 4] = [12, 6, 3, 1];
        // A single tool answer can be larger than the remaining window on its
        // own (a project-wide comment listing is several MB). Structural
        // compaction cannot help when that answer is the newest one it keeps,
        // so cap the retained tool outputs as well.
        const MAX_TOOL_RESULT_CHARS: usize = 200_000;
        let mut compact_level = 0usize;
        let mut effective_window = model.context_window();
        let mut context_retries = 0u32;

        loop {
            let complete = model.complete(LlmRequest {
                model: model_name.clone(),
                params: params.clone(),
                messages: messages.clone(),
                tools: tools.clone(),
                response_schema: schema_value.clone(),
            });
            let result = match params.timeout {
                Some(limit) => tokio::time::timeout(limit, complete).await.map_err(|_| {
                    NodeError::Llm(format!("llm request timed out after {limit:?}"))
                })?,
                None => complete.await,
            };
            let response = match result {
                Ok(response) => response,
                Err(ModelError::ContextWindow(body)) if context_retries < 3 => {
                    context_retries += 1;
                    // The provider's error names the real maximum; use it
                    // instead of trusting the configured window.
                    if let Some(limit) = parse_context_limit(&body) {
                        effective_window = Some(limit);
                    }
                    let keep = COMPACT_KEEP_TOOL_RESULTS
                        .get(compact_level)
                        .copied()
                        .unwrap_or(1);
                    compact_history(&mut messages, keep);
                    truncate_tool_results(&mut messages, MAX_TOOL_RESULT_CHARS);
                    compact_level += 1;
                    tracing::warn!(
                        attempt = context_retries,
                        keep_recent_tool_results = keep,
                        body = %body.chars().take(200).collect::<String>(),
                        "LLM context window exceeded; compacting history and retrying"
                    );
                    continue;
                }
                Err(error) => return Err(NodeError::Llm(error.to_string())),
            };
            let usage = response.usage;
            ctx.add_usage(usage);

            let message = response.message;
            messages.push(message.clone());

            // The provider has counted this exact request and response. If
            // prompt+completion crosses 80% of the window, compact now rather
            // than waiting for the next request to discover it.
            if let Some(window) = effective_window
                && (usage.input_tokens + usage.output_tokens) as usize > window * 4 / 5
                && compact_level < COMPACT_KEEP_TOOL_RESULTS.len()
            {
                compact_history(&mut messages, COMPACT_KEEP_TOOL_RESULTS[compact_level]);
                truncate_tool_results(&mut messages, MAX_TOOL_RESULT_CHARS);
                compact_level += 1;
            }

            if message.tool_calls.is_empty() {
                let raw = match parse_json_content(&message.content) {
                    Ok(raw) => match ctx.validate(raw_schema, &raw) {
                        Ok(()) => raw,
                        Err(error) if output_retries < max_output_retries => {
                            output_retries += 1;
                            messages.push(LlmMessage::user(format!(
                                "Your previous response was invalid: {error}\n\
                                 Return only one JSON value matching the required schema."
                            )));
                            continue;
                        }
                        Err(error) => return Err(error),
                    },
                    Err(error) if output_retries < max_output_retries => {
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

/// Keep a tool loop inside the model's context window.
///
/// The loop accumulates every tool result and every reasoning trace; a full
/// repository review reads enough files to exceed a 128k-token window. Older
/// reasoning traces are dropped (the model does not need them), then the
/// oldest tool outputs are replaced by a note, and only then are the largest
/// remaining outputs truncated. Message/tool-call pairing is preserved.
/// Drop older reasoning traces and keep only the newest `keep_recent` tool
/// results. This is structural: no local token count is computed, the caller
/// decides when to call it from the provider's own `input_tokens` report.
fn compact_history(messages: &mut [LlmMessage], keep_recent: usize) {
    let last = messages.len().saturating_sub(1);
    for (index, message) in messages.iter_mut().enumerate() {
        if index != last {
            message.reasoning_content = None;
        }
    }

    let tool_positions: Vec<usize> = messages
        .iter()
        .enumerate()
        .filter(|(_, message)| message.tool_call_id.is_some())
        .map(|(index, _)| index)
        .collect();
    let Some(first_kept) = tool_positions.len().checked_sub(keep_recent) else {
        return;
    };
    let note = "[earlier tool output compacted to fit the context window]";
    for index in tool_positions.iter().take(first_kept) {
        if messages[*index].content != note {
            messages[*index].content = note.to_string();
        }
    }
}

/// Bound every retained tool result by a character cap.
///
/// Compaction removes old results, but the newest one can itself be larger
/// than the window. Truncating the content keeps the tool-call pairing intact
/// and the model can ask for a narrower page if it needs the rest.
fn truncate_tool_results(messages: &mut [LlmMessage], max_chars: usize) {
    const NOTE: &str =
        "\n[tool output truncated to fit the context window; request a narrower page]";
    for message in messages.iter_mut() {
        if message.tool_call_id.is_none() || message.content.len() <= max_chars {
            continue;
        }
        let mut end = max_chars;
        while end > 0 && !message.content.is_char_boundary(end) {
            end -= 1;
        }
        message.content.truncate(end);
        message.content.push_str(NOTE);
    }
}

/// The real maximum context the provider named in a context-window error,
/// e.g. "This model's maximum context length is 131072 tokens".
fn parse_context_limit(body: &str) -> Option<usize> {
    let text = body.to_ascii_lowercase();
    for marker in [
        "maximum context length is ",
        "context length is ",
        "context window is ",
    ] {
        let Some(index) = text.find(marker) else {
            continue;
        };
        let digits: String = text[index + marker.len()..]
            .chars()
            .take_while(|ch| ch.is_ascii_digit() || *ch == ',' || *ch == '_')
            .filter(|ch| ch.is_ascii_digit())
            .collect();
        if let Ok(limit) = digits.parse::<usize>() {
            return Some(limit);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::LlmToolCall;

    #[test]
    fn history_is_compacted_to_the_context_window() {
        let mut messages = vec![LlmMessage::system("system"), LlmMessage::user("task")];
        for index in 0..20 {
            messages.push(LlmMessage::assistant(
                "",
                vec![LlmToolCall {
                    id: index.to_string(),
                    name: "code".to_string(),
                    arguments: json!({}),
                    argument_error: None,
                }],
            ));
            messages.push(LlmMessage::tool(index.to_string(), "x".repeat(50_000)));
        }
        compact_history(&mut messages, 3);
        let note = "[earlier tool output compacted to fit the context window]";
        let compacted = messages
            .iter()
            .filter(|message| message.tool_call_id.is_some() && message.content == note)
            .count();
        assert_eq!(compacted, 17, "only the newest three tool results survive");
        assert_eq!(messages.len(), 42, "tool calls and results stay paired");
        assert_eq!(messages[41].content, "x".repeat(50_000));
    }

    #[test]
    fn oversized_tool_results_are_truncated() {
        let mut messages = vec![
            LlmMessage::assistant(
                "",
                vec![LlmToolCall {
                    id: "call".to_string(),
                    name: "code".to_string(),
                    arguments: json!({}),
                    argument_error: None,
                }],
            ),
            LlmMessage::tool("call".to_string(), "界".repeat(300_000)),
        ];
        truncate_tool_results(&mut messages, 100_000);
        let content = &messages[1].content;
        assert!(content.starts_with('界'));
        assert!(content.contains("truncated to fit the context window"));
        assert!(
            content.len() <= 100_000 + 80,
            "truncated output stays near the cap: {} bytes",
            content.len()
        );
    }

    #[test]
    fn older_reasoning_is_dropped() {
        let mut messages = vec![LlmMessage::system("system")];
        let mut first = LlmMessage::assistant("plan", Vec::new());
        first.reasoning_content = Some("r".repeat(20_000));
        let mut last = LlmMessage::assistant("answer", Vec::new());
        last.reasoning_content = Some("current".to_string());
        messages.push(first);
        messages.push(last);
        compact_history(&mut messages, 0);
        assert!(messages[1].reasoning_content.is_none());
        assert_eq!(messages[2].reasoning_content.as_deref(), Some("current"));
    }

    #[test]
    fn a_context_error_names_the_real_window() {
        assert_eq!(
            parse_context_limit(
                "This model's maximum context length is 131,072 tokens. However, you requested 140000."
            ),
            Some(131072)
        );
        assert_eq!(parse_context_limit("invalid api key"), None);
    }
}
