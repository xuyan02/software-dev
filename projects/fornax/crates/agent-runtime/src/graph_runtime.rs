//! Runs a Fornax agent graph with graph-lang's own model and tool stack.
//!
//! This module is the only bridge to graph-lang: a caller builds a graph-lang
//! model gateway and tool registry, and this module loads the graph and maps
//! the Fornax run request onto graph-lang's context.

use crate::{AgentRunRequest, RunError, RunResult};
use async_trait::async_trait;
use graph_lang as gl;
use serde_json::{Value, json};
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

/// How the bridge redacts the text it writes about a call: the arguments, and a
/// tool's failure message.
///
/// The bridge is the first log line a model-supplied command reaches - earlier
/// than `shell` or `service_start` see the same text - so the process that owns
/// the secrets has to supply the rule. agentd passes its `redact_log_line`; the
/// default only truncates, which keeps this crate free of credential knowledge.
pub type LogRedactor = Arc<dyn Fn(&str) -> String + Send + Sync>;

/// The redactor `tools_for_graph` uses when the caller has no secret-aware one.
/// A model can put a whole file into `arguments`, so the line is still bounded.
pub fn default_log_redactor() -> LogRedactor {
    Arc::new(|text: &str| {
        const MAX_CHARS: usize = 4096;
        if text.chars().count() <= MAX_CHARS {
            return text.to_owned();
        }
        let mut truncated: String = text.chars().take(MAX_CHARS).collect();
        truncated.push('\u{2026}');
        truncated
    })
}

/// Convert Fornax's tool registry into graph-lang's, logging arguments with the
/// default redactor.
///
/// Fornax tools stay `Send + Sync`; graph-lang's registry uses `Rc` because a
/// graph runs on one thread.
pub fn tools_for_graph(tools: &crate::ToolRegistry) -> Rc<gl::llm::ToolRegistry> {
    tools_for_graph_with(tools, default_log_redactor())
}

/// As `tools_for_graph`, with the caller's rule for the per-call log line.
pub fn tools_for_graph_with(
    tools: &crate::ToolRegistry,
    redact_log: LogRedactor,
) -> Rc<gl::llm::ToolRegistry> {
    let mut registry = gl::llm::ToolRegistry::new();

    for name in tools.names() {
        let Some(tool) = tools.get(&name) else {
            continue;
        };

        if registry
            .register(Rc::new(FornaxTool {
                name: name.clone(),
                tool,
                redact_log: Arc::clone(&redact_log),
            }))
            .is_err()
        {
            tracing::warn!(tool = %name, "duplicate graph-lang tool");
        }
    }

    Rc::new(registry)
}

struct FornaxToolRuntime {
    registry: Rc<gl::llm::ToolRegistry>,
}

#[async_trait(?Send)]
impl gl::runtime::ToolRuntime for FornaxToolRuntime {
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
        Ok(output.structured.unwrap_or(Value::String(output.content)))
    }
}

struct FornaxTool {
    name: String,
    tool: Arc<dyn crate::Tool>,
    redact_log: LogRedactor,
}

#[async_trait(?Send)]
impl gl::llm::Tool for FornaxTool {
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
        // so this is the one place that can log every call an agent makes. The
        // arguments and any failure message go through `redact_log` first: a
        // command lives in them, and a token must not survive this hop when
        // `shell` redacts the very same text one hop later.
        let started = std::time::Instant::now();
        let arguments_log = (self.redact_log)(&arguments.to_string());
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
                target: "fornax_agent_runtime::tool",
                "{} {} {}ms ok {}B",
                self.name,
                arguments_log,
                elapsed_ms,
                output.content.len()
            ),
            Ok(output) => tracing::warn!(
                target: "fornax_agent_runtime::tool",
                "{} {} {}ms failed: {}",
                self.name,
                arguments_log,
                elapsed_ms,
                (self.redact_log)(&output.content)
            ),
            Err(error) => tracing::warn!(
                target: "fornax_agent_runtime::tool",
                "{} {} {}ms failed: {}",
                self.name,
                arguments_log,
                elapsed_ms,
                (self.redact_log)(&error.message)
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

/// The capsule kinds a graph declares.
pub async fn graph_capsules(path: &Path) -> Result<Vec<gl::def::CapsuleKind>, RunError> {
    let builder = gl::loader::GraphBuilder::new(Arc::new(gl::loader::FileGraphRegistry::new()));
    let graph = builder
        .build(path)
        .await
        .map_err(|error| RunError::Graph(error.to_string()))?;
    Ok(graph.capsules().to_vec())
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
    let builder = gl::loader::GraphBuilder::new(Arc::new(gl::loader::FileGraphRegistry::new()));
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
    context.tools = Some(Rc::new(FornaxToolRuntime {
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

#[cfg(test)]
mod tests {
    //! The bridge is the only path from a graph's `tool(...)` call to a Fornax
    //! tool, and these tests are the only place it is executed: the graph tests in
    //! `tests/` run with an empty registry, so nothing above was ever asserted.
    use super::*;
    use crate::{ToolOutput, ToolRegistry};
    use graph_lang::llm::{ScriptedModel, Tool as GraphToolTrait, ToolError as GraphToolError};
    use std::sync::Mutex;

    /// What a fake tool answers. `Failure` carries a `ToolError` so the code and
    /// message can be checked on both sides of the bridge.
    #[derive(Clone)]
    enum Outcome {
        Success(ToolOutput),
        Failure(crate::ToolError),
    }

    type RecordedCalls = Arc<Mutex<Vec<(Value, crate::ToolContext)>>>;

    /// Records every call it receives, at both layers: the graph-lang arguments
    /// and the Fornax context the bridge built for it.
    struct RecordingTool {
        name: String,
        outcome: Outcome,
        calls: RecordedCalls,
    }

    #[async_trait::async_trait]
    impl crate::Tool for RecordingTool {
        fn definition(&self) -> crate::ToolDefinition {
            crate::ToolDefinition {
                name: self.name.clone(),
                description: "records its arguments".to_string(),
                input_schema: json!({ "type": "object", "properties": {} }),
            }
        }

        async fn call(
            &self,
            arguments: Value,
            context: &crate::ToolContext,
        ) -> Result<ToolOutput, crate::ToolError> {
            self.calls
                .lock()
                .expect("calls lock")
                .push((arguments, context.clone()));
            match &self.outcome {
                Outcome::Success(output) => Ok(output.clone()),
                Outcome::Failure(error) => Err(error.clone()),
            }
        }
    }

    fn recording_tool(name: &str, outcome: Outcome) -> (Arc<RecordingTool>, RecordedCalls) {
        let calls = RecordedCalls::default();
        (
            Arc::new(RecordingTool {
                name: name.to_string(),
                outcome,
                calls: Arc::clone(&calls),
            }),
            calls,
        )
    }

    fn graph_context() -> gl::llm::ToolContext {
        gl::llm::ToolContext {
            run_id: "run-1".to_string(),
            agent_id: Some("agent-1".to_string()),
            task_id: Some("task-1".to_string()),
            project_id: Some("project-1".to_string()),
        }
    }

    /// A log sink that keeps every byte the subscriber writes, so a test can
    /// assert what a call actually logged instead of trusting the format string.
    #[derive(Clone, Default)]
    struct CapturedLogs(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for CapturedLogs {
        fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("log lock").extend_from_slice(buffer);
            Ok(buffer.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for CapturedLogs {
        type Writer = CapturedLogs;

        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    impl CapturedLogs {
        fn contents(&self) -> String {
            String::from_utf8(self.0.lock().expect("log lock").clone()).expect("utf8 log")
        }
    }

    /// A graph that calls `tool(name, { value = 9 })` and answers with the
    /// `value` the tool returned. The fake tools below answer `value + 1` for
    /// the 9 they receive, so a wrong argument cannot pass as a right one.
    async fn run_calling_graph(
        tool_name: &str,
        tools: Rc<gl::llm::ToolRegistry>,
    ) -> Result<RunResult, RunError> {
        let path = std::env::temp_dir().join(format!(
            "fornax-graph-tool-bridge-{}.graph",
            uuid::Uuid::now_v7()
        ));
        let source = format!(
            r#"
def fn fornax.test.calltool {{
  input lang.string
  output lang.string
  script lang.string """
  local result = tool("{tool_name}", {{ value = 9 }})
  return "value:" .. result.value
  """
}}

node fornax.test.calltool call
entry call
exit lang.string
edge call -> exit
"#
        );
        std::fs::write(&path, source).expect("write graph");
        let request = AgentRunRequest::new("agent-1", "task-1", "system", "call it")
            .with_project_id("project-1");
        let model = Rc::new(ScriptedModel::new(Vec::new()));
        let result = run_graph("test:bridge", &path, model, tools, &request).await;
        let _ = std::fs::remove_file(&path);
        result
    }

    /// The whole path in one test: a graph calls a tool, the bridge passes the
    /// arguments and context through to the Fornax tool, and the tool's
    /// `structured` value comes back into the graph.
    #[tokio::test]
    async fn a_graph_tool_call_passes_arguments_and_returns_structured_value() {
        let (tool, calls) = recording_tool(
            "fake_echo",
            Outcome::Success(ToolOutput::success("ok").with_structured(json!({ "value": 10 }))),
        );
        let mut fornax_tools = ToolRegistry::new();
        fornax_tools.register(tool).expect("register fake tool");

        let result = run_calling_graph("fake_echo", tools_for_graph(&fornax_tools))
            .await
            .expect("run graph");

        assert_eq!(result.final_message.as_deref(), Some("value:10"));
        let calls = calls.lock().expect("calls lock");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, json!({ "value": 9 }));
        assert_eq!(
            calls[0].1,
            crate::ToolContext {
                run_id: "task-1".to_string(),
                agent_id: Some("agent-1".to_string()),
                task_id: Some("task-1".to_string()),
                project_id: Some("project-1".to_string()),
            }
        );
    }

    /// A tool failure keeps its message on the way back into the graph; the
    /// graph is what reports it, so the run fails instead of answering a value.
    #[tokio::test]
    async fn a_graph_tool_failure_reports_the_tool_message() {
        let (tool, calls) = recording_tool(
            "fake_fail",
            Outcome::Failure(crate::ToolError::new(42, "boom from the tool")),
        );
        let mut fornax_tools = ToolRegistry::new();
        fornax_tools.register(tool).expect("register fake tool");

        let error = run_calling_graph("fake_fail", tools_for_graph(&fornax_tools))
            .await
            .expect_err("the graph must fail when the tool fails");

        assert!(error.to_string().contains("boom from the tool"), "{error}");
        assert_eq!(calls.lock().expect("calls lock").len(), 1);
    }

    /// `FornaxTool` is the exact point where Fornax's output becomes
    /// graph-lang's: content, `structured`, `images` and the error code all have
    /// to survive that conversion, and no graph-level assertion can see images.
    #[tokio::test]
    async fn fornax_tool_copies_structured_images_and_the_error_code() {
        let image = crate::ToolImage {
            media_type: "image/png".to_string(),
            data_base64: "AAAA".to_string(),
        };
        let (tool, calls) = recording_tool(
            "fake_image",
            Outcome::Success(
                ToolOutput::success("one screenshot")
                    .with_structured(json!({ "ok": true }))
                    .with_images(vec![image.clone()]),
            ),
        );
        let fornax_tool = FornaxTool {
            name: "fake_image".to_string(),
            tool: tool.clone(),
            redact_log: default_log_redactor(),
        };

        let output = fornax_tool
            .call(json!({ "path": "screenshot.png" }), &graph_context())
            .await
            .expect("tool answers");

        assert_eq!(output.content, "one screenshot");
        assert!(!output.is_error);
        assert_eq!(output.structured, Some(json!({ "ok": true })));
        assert_eq!(output.images.len(), 1);
        assert_eq!(output.images[0].media_type, image.media_type);
        assert_eq!(output.images[0].data_base64, image.data_base64);
        assert_eq!(
            calls.lock().expect("calls lock")[0].1.agent_id.as_deref(),
            Some("agent-1")
        );

        let (tool, _) = recording_tool(
            "fake_fail",
            Outcome::Failure(crate::ToolError::new(42, "boom from the tool")),
        );
        let fornax_tool = FornaxTool {
            name: "fake_fail".to_string(),
            tool,
            redact_log: default_log_redactor(),
        };
        let error: GraphToolError = fornax_tool
            .call(json!({}), &graph_context())
            .await
            .expect_err("tool failure");
        assert_eq!(error.code, 42);
        assert_eq!(error.message, "boom from the tool");
    }

    /// A name the registry does not know must be an unknown-tool error at the
    /// graph boundary, not a silent success.
    #[tokio::test]
    async fn an_unknown_tool_name_fails_the_graph() {
        let fornax_tools = ToolRegistry::new();
        let graph_tools = tools_for_graph(&fornax_tools);
        assert!(graph_tools.names().is_empty());

        let error = run_calling_graph("not_a_tool", graph_tools)
            .await
            .expect_err("an unregistered tool must fail the graph");
        assert!(error.to_string().contains("not_a_tool"), "{error}");
    }

    /// The bridge logs the arguments of every call, so it is the first line a
    /// model-supplied command reaches - earlier than `shell` redacts the same
    /// text. The redactor it is given has to own that line, otherwise a token
    /// one hop away from a redacted log ends up verbatim in the agent log.
    #[test]
    fn tool_arguments_are_redacted_before_the_call_is_logged() {
        const TOKEN: &str = "token-that-must-not-be-logged";
        let captured = CapturedLogs::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(captured.clone())
            .with_ansi(false)
            .with_max_level(tracing::Level::INFO)
            .finish();
        tracing::subscriber::with_default(subscriber, || {
            // Callsite interest is process-global: another test's subscriber can
            // leave the `tracing::info!` callsite cached as disabled, and then
            // this scoped subscriber sees no line at all. Rebuild the cache
            // under the subscriber this test actually asserts against.
            tracing::callsite::rebuild_interest_cache();
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime")
                .block_on(async {
                    let (tool, _) =
                        recording_tool("fake_shell", Outcome::Success(ToolOutput::success("ok")));
                    let redact: LogRedactor = Arc::new(|text: &str| text.replace(TOKEN, "***"));
                    FornaxTool {
                        name: "fake_shell".to_string(),
                        tool,
                        redact_log: Arc::clone(&redact),
                    }
                    .call(
                        json!({ "command": format!("GIT_TOKEN={TOKEN} ./server") }),
                        &graph_context(),
                    )
                    .await
                    .expect("tool answers");

                    let (tool, _) = recording_tool(
                        "fake_failing_shell",
                        Outcome::Failure(crate::ToolError::new(
                            1,
                            format!("stderr: GIT_TOKEN={TOKEN}"),
                        )),
                    );
                    FornaxTool {
                        name: "fake_failing_shell".to_string(),
                        tool,
                        redact_log: redact,
                    }
                    .call(
                        json!({ "command": format!("GIT_TOKEN={TOKEN} ./server") }),
                        &graph_context(),
                    )
                    .await
                    .expect_err("the fake tool fails");
                });
        });

        let logs = captured.contents();
        assert!(
            logs.contains("fake_shell"),
            "the call line was not logged: {logs}"
        );
        assert!(!logs.contains(TOKEN), "the token reached the log: {logs}");
        assert!(
            logs.contains("GIT_TOKEN=***"),
            "the redactor was not applied: {logs}"
        );
    }
}
