//! Runs a Foundry agent graph with graph-lang's own model and tool stack.
//!
//! This module deliberately knows nothing about graph-agent. A caller builds a
//! graph-lang model gateway and tool registry, and this module loads the graph
//! and maps the Foundry run request onto graph-lang's context.

use crate::{AgentRunRequest, RunError, RunResult};
use async_trait::async_trait;
use graph_lang as gl;
use serde_json::{Value, json};
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

/// Convert Foundry's tool registry into graph-lang's.
///
/// Foundry tools stay `Send + Sync`; graph-lang's registry uses `Rc` because a
/// graph runs on one thread.
pub fn tools_for_graph(tools: &crate::ToolRegistry) -> Rc<gl::llm::ToolRegistry> {
    let mut registry = gl::llm::ToolRegistry::new();

    for name in tools.names() {
        let Some(tool) = tools.get(&name) else {
            continue;
        };

        if registry
            .register(Rc::new(FoundryTool {
                name: name.clone(),
                tool,
            }))
            .is_err()
        {
            tracing::warn!(tool = %name, "duplicate graph-lang tool");
        }
    }

    Rc::new(registry)
}

/// L1-L4 in a role name, for the shared review scope prompt.
fn review_level(role: &str) -> Option<u8> {
    let rest = if let Some(position) = role.rfind("reviewer_l") {
        &role[position + "reviewer_l".len()..]
    } else if let Some(position) = role.find("code_review_l") {
        &role[position + "code_review_l".len()..]
    } else {
        return None;
    };

    rest.chars().next()?.to_digit(10).map(|level| level as u8)
}

struct FoundryToolRuntime {
    registry: Rc<gl::llm::ToolRegistry>,
}

#[async_trait(?Send)]
impl gl::runtime::ToolRuntime for FoundryToolRuntime {
    async fn call(
        &self,
        name: &str,
        arguments: &Value,
        context: &gl::llm::ToolContext,
    ) -> Result<Value, String> {
        let output = self
            .registry
            .call(name, arguments.clone(), context)
            .await
            .map_err(|error| error.message)?;
        if output.is_error {
            return Err(output.content);
        }
        Ok(output
            .structured
            .unwrap_or_else(|| Value::String(output.content)))
    }
}

/// Keep one log line bounded; tool arguments can carry whole patches.
fn truncate(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut truncated: String = text.chars().take(max_chars).collect();
    truncated.push('…');
    truncated
}

struct FoundryTool {
    name: String,
    tool: Arc<dyn crate::Tool>,
}

#[async_trait(?Send)]
impl gl::llm::Tool for FoundryTool {
    fn definition(&self) -> gl::llm::ToolDefinition {
        let definition = self.tool.definition();
        gl::llm::ToolDefinition {
            name: definition.name,
            description: definition.description,
            input_schema: definition.input_schema,
        }
    }

    async fn call(
        &self,
        arguments: Value,
        context: &gl::llm::ToolContext,
    ) -> Result<gl::llm::ToolOutput, gl::llm::ToolError> {
        // Both graph-lang tool paths (the LLM loop and Lua's `tool`) end here,
        // so this is the one place that can log every call an agent makes.
        let started = std::time::Instant::now();
        tracing::info!(
            target: "foundry_agent_runtime::tool",
            tool = %self.name,
            arguments = %truncate(&arguments.to_string(), 400),
            "tool call started"
        );
        let output = self
            .tool
            .call(
                arguments,
                &crate::ToolContext {
                    run_id: context.run_id.clone(),
                    agent_id: context.agent_id.clone(),
                    task_id: context.task_id.clone(),
                    project_id: context.project_id.clone(),
                },
            )
            .await;
        let elapsed_ms = started.elapsed().as_millis() as u64;
        match &output {
            Ok(output) if !output.is_error => tracing::info!(
                target: "foundry_agent_runtime::tool",
                tool = %self.name,
                elapsed_ms,
                result_bytes = output.content.len(),
                "tool call finished"
            ),
            Ok(output) => tracing::warn!(
                target: "foundry_agent_runtime::tool",
                tool = %self.name,
                elapsed_ms,
                error = %truncate(&output.content, 400),
                "tool call failed"
            ),
            Err(error) => tracing::warn!(
                target: "foundry_agent_runtime::tool",
                tool = %self.name,
                elapsed_ms,
                error = %truncate(&error.message, 400),
                "tool call failed"
            ),
        }
        let output = output.map_err(|error| gl::llm::ToolError::new(error.code, error.message))?;

        Ok(gl::llm::ToolOutput {
            content: output.content,
            is_error: output.is_error,
            images: output
                .images
                .into_iter()
                .map(|image| gl::llm::ToolImage {
                    media_type: image.media_type,
                    data_base64: image.data_base64,
                })
                .collect(),
            structured: output.structured,
        })
    }
}

/// Run one graph on the current thread.
///
/// The future is not `Send` because graph-lang deliberately uses `Rc`; callers
/// that need a `Send` future must run this on a dedicated thread.
pub async fn run_graph(
    name: &str,
    path: &Path,
    model: Rc<dyn gl::llm::ModelGateway>,
    tools: Rc<gl::llm::ToolRegistry>,
    request: &AgentRunRequest,
) -> Result<RunResult, RunError> {
    let builder =
        gl::loader::GraphBuilder::new(std::sync::Arc::new(gl::loader::FileGraphRegistry::new()));
    let graph = builder
        .build(path)
        .await
        .map_err(|error| RunError::Graph(error.to_string()))?;

    let rendered_context = request.context.render();
    let user_message = if rendered_context.is_empty() {
        request.user_message.clone()
    } else {
        format!("{rendered_context}\n\n{}", request.user_message)
    };

    let mut context = graph.context();
    context.model = Some(model);
    context.model_name = String::new();
    context.tools = Some(Rc::new(FoundryToolRuntime {
        registry: Rc::clone(&tools),
    }));
    context.llm_tools = Some(tools);
    context.tool_context = gl::llm::ToolContext {
        run_id: request.task_id.clone(),
        agent_id: Some(request.agent_id.clone()),
        task_id: Some(request.task_id.clone()),
        project_id: request.project_id.clone(),
    };
    context.task = request.task_input.clone();
    context.state = json!({
        "system_prompt": request.system_prompt,
        "stage": request.stage,
        "task_input": request.task_input,
        "task_id": request.task_id,
        "project_id": request.project_id,
        "agent_id": request.agent_id,
        "review_level": review_level(name),
    });

    let agent = gl::runtime::Agent::new(name, graph);
    let output = agent
        .run(
            &mut context,
            gl::runtime::TypedValue {
                schema: "lang.string".to_owned(),
                value: Value::String(user_message),
            },
        )
        .await
        .map_err(|error| RunError::Graph(error.to_string()))?;

    let message = match &output.value {
        Value::String(message) => message.clone(),
        Value::Object(object) => object
            .get("message")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| output.value.to_string()),
        value => value.to_string(),
    };

    Ok(RunResult {
        final_message: Some(message),
    })
}
