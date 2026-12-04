//! Requirement-analysis agent and its deterministic verification.
//!
//! The graph prepares the requirement branch, runs one analysis LLM node,
//! verifies the requirement space, and uploads the result. Verification accepts
//! the space only when `arche check` reports no problems and the requirement
//! subtree has no open review comments.

use crate::tool_shell::{ShellResult, call_shell, command_error, quote};
use crate::{AgentRunRequest, ArchePrepareNode, ArcheUploadNode, RunError, RunResult, Shell};
use async_trait::async_trait;
use graph_agent::{
    Context, Graph, GraphError, LlmNode, ModelGateway, Node, NodeError, PromptTemplate,
    ToolRegistry, TransitionIndex,
};
use serde_json::{Value, json};
use std::sync::Arc;

const PREPARE_NODE: &str = "arche_prepare";
const ANALYSIS_NODE: &str = "requirement_analysis";
const VERIFY_NODE: &str = "requirement_analysis_verify";
const UPLOAD_NODE: &str = "arche_upload";
const COMPLETE_NODE: &str = "task_complete";
const DONE_EXIT: &str = "done";
const FAILED_EXIT: &str = "failed";

/// The requirement-analysis agent graph.
///
/// ```text
/// ArchePrepareNode -> LlmNode -> RequirementAnalysisVerifyNode -> ArcheUploadNode
/// ```
pub struct RequirementAnalysisAgent {
    graph: Graph,
}

impl RequirementAnalysisAgent {
    pub fn new(
        shell: Arc<dyn Shell>,
        system: PromptTemplate,
        user: PromptTemplate,
    ) -> Result<Self, GraphError> {
        let graph = Graph::builder("requirement-analysis")
            .entry(PREPARE_NODE)
            .exit(DONE_EXIT)
            .exit(FAILED_EXIT)
            .node(
                PREPARE_NODE,
                ArchePrepareNode::new(Arc::clone(&shell), "requirements/", true),
            )
            .llm_node(ANALYSIS_NODE, RequirementAnalysisNode { system, user })
            .node(VERIFY_NODE, RequirementAnalysisVerifyNode::new())
            .node(UPLOAD_NODE, ArcheUploadNode::new()?)
            .node(COMPLETE_NODE, TaskCompleteNode)
            .edge(PREPARE_NODE, 0, ANALYSIS_NODE)
            .edge(PREPARE_NODE, 1, FAILED_EXIT)
            .edge(ANALYSIS_NODE, 0, VERIFY_NODE)
            .edge(VERIFY_NODE, 0, UPLOAD_NODE)
            .edge(VERIFY_NODE, 1, FAILED_EXIT)
            .edge(UPLOAD_NODE, 0, COMPLETE_NODE)
            .edge(UPLOAD_NODE, 1, FAILED_EXIT)
            .edge(COMPLETE_NODE, 0, DONE_EXIT)
            .edge(COMPLETE_NODE, 1, FAILED_EXIT)
            .build()?;
        Ok(Self { graph })
    }

    pub fn graph(&self) -> &Graph {
        &self.graph
    }
}

/// Run one requirement-analysis turn through the agent graph.
pub async fn run(
    model: Arc<dyn ModelGateway>,
    tools: Arc<ToolRegistry>,
    shell: Option<Arc<dyn Shell>>,
    request: AgentRunRequest,
) -> Result<RunResult, RunError> {
    let shell = shell.ok_or_else(|| {
        RunError::Graph("requirement analysis requires an agent shell".to_owned())
    })?;
    let system = PromptTemplate::parse(&request.system_prompt)
        .map_err(|error| RunError::Graph(error.to_string()))?;
    let user = PromptTemplate::parse(ANALYSIS_USER_PROMPT)
        .map_err(|error| RunError::Graph(error.to_string()))?;
    let agent = RequirementAnalysisAgent::new(Arc::clone(&shell), system, user)
        .map_err(|error| RunError::Graph(error.to_string()))?;
    // `work` only declares `started`/`completed`, so a failed self-check has to
    // leave a trace: `run_graph_with` writes the task comment and sends the
    // platform `failed` operation, which is what makes the round retryable.
    crate::quality_stage::run_graph_with(
        crate::quality_stage::GraphRun {
            graph: agent.graph,
            agent_id: "requirement-analysis",
            llm_nodes: &[ANALYSIS_NODE],
            input_vars: &["analysis_input"],
            unrunnable_label: "本轮需求分析无法完成",
            failed_label: "需求自检未通过",
        },
        model,
        tools,
        request,
    )
    .await
}

const ANALYSIS_USER_PROMPT: &str = include_str!("../prompts/requirement-analysis/analysis.user.md");

struct RequirementAnalysisNode {
    system: PromptTemplate,
    user: PromptTemplate,
}

impl LlmNode for RequirementAnalysisNode {
    fn system(&self) -> &PromptTemplate {
        &self.system
    }

    fn user(&self) -> &PromptTemplate {
        &self.user
    }

    fn to(&self, _output: &Value, _ctx: &Context) -> Result<TransitionIndex, NodeError> {
        Ok(TransitionIndex(0))
    }

    fn transition_count(&self) -> usize {
        1
    }
}

/// Send the current stage's completion operation after a successful upload.
pub struct TaskCompleteNode;

#[async_trait]
impl Node for TaskCompleteNode {
    async fn run(&self, _input: Value, ctx: &mut Context) -> Result<Value, NodeError> {
        let task_id = ctx.var::<String>("task_id")?;
        let registry = ctx.tool_registry()?.clone();
        let output = match registry
            .call(
                "task_get",
                json!({ "task_id": task_id }),
                ctx.tool_context(),
            )
            .await
        {
            Ok(output) if !output.is_error => output,
            Ok(output) => {
                return Ok(json!({"ok": false, "error": output.content}));
            }
            Err(error) => {
                return Ok(json!({"ok": false, "error": error.message}));
            }
        };
        let task: Value = match serde_json::from_str(&output.content) {
            Ok(task) => task,
            Err(error) => {
                return Ok(json!({
                    "ok": false,
                    "error": format!("task_get returned invalid JSON: {error}"),
                }));
            }
        };
        let (stage, operation) = match completion_operation(&task) {
            Ok(value) => value,
            Err(error) => return Ok(json!({"ok": false, "error": error})),
        };
        let output = match registry
            .call(
                "task_operation",
                json!({ "task_id": task_id, "operation": operation }),
                ctx.tool_context(),
            )
            .await
        {
            Ok(output) if !output.is_error => output,
            Ok(output) => {
                return Ok(json!({
                    "ok": false,
                    "stage": stage,
                    "operation": operation,
                    "error": output.content,
                }));
            }
            Err(error) => {
                return Ok(json!({
                    "ok": false,
                    "stage": stage,
                    "operation": operation,
                    "error": error.message,
                }));
            }
        };
        Ok(json!({
            "ok": true,
            "stage": stage,
            "operation": operation,
            "response": output.content,
        }))
    }

    fn to(&self, output: &Value, _ctx: &Context) -> Result<TransitionIndex, NodeError> {
        Ok(TransitionIndex(
            if output.get("ok").and_then(Value::as_bool) == Some(true) {
                0
            } else {
                1
            },
        ))
    }

    fn transition_count(&self) -> usize {
        2
    }
}

fn completion_operation(task: &Value) -> Result<(String, String), String> {
    let stage = task
        .get("stage")
        .and_then(Value::as_str)
        .filter(|stage| !stage.is_empty())
        .ok_or_else(|| "task has no current stage".to_owned())?;
    let prefix = format!("{stage}:");
    let operations = task
        .get("allowed_operations")
        .and_then(Value::as_array)
        .ok_or_else(|| "task has no allowed operations".to_owned())?;
    let names = operations
        .iter()
        .filter_map(|operation| operation.get("name").and_then(Value::as_str))
        .filter(|name| name.starts_with(&prefix))
        .collect::<Vec<_>>();
    let complete = format!("{stage}:complete");
    let completed = format!("{stage}:completed");
    let operation = names
        .iter()
        .copied()
        .find(|name| *name == complete.as_str())
        .or_else(|| {
            names
                .iter()
                .copied()
                .find(|name| *name == completed.as_str())
        })
        .ok_or_else(|| format!("stage {stage} has no complete operation"))?;
    Ok((stage.to_owned(), operation.to_owned()))
}

/// Verify the requirements branch after an analysis or rework stage.
///
/// The checks run through the `shell` tool like every other deterministic node: holding an
/// `Arc<dyn Shell>` here gave this one stage its own quoting, its own 300 s timeout and its own
/// rule for what a shell-level failure means, instead of the shared `tool_shell` helpers.
pub struct RequirementAnalysisVerifyNode;

impl RequirementAnalysisVerifyNode {
    pub fn new() -> Self {
        Self
    }
}

impl Default for RequirementAnalysisVerifyNode {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Node for RequirementAnalysisVerifyNode {
    async fn run(&self, _input: Value, ctx: &mut Context) -> Result<Value, NodeError> {
        let workspace = workspace(ctx)?;
        let mut problems = Vec::new();
        let check = arche(ctx, &workspace, "check requirement", &mut problems).await;
        let comments = arche(
            ctx,
            &workspace,
            "comment list requirement --subtree --open",
            &mut problems,
        )
        .await;

        let passed = problems.is_empty();
        Ok(json!({
            "passed": passed,
            "problems": problems,
            "check": command_output(&check),
            "comments": command_output(&comments),
        }))
    }

    fn to(&self, output: &Value, _ctx: &Context) -> Result<TransitionIndex, NodeError> {
        Ok(TransitionIndex(
            if output.get("passed").and_then(Value::as_bool) == Some(true) {
                0
            } else {
                1
            },
        ))
    }

    fn transition_count(&self) -> usize {
        2
    }
}

/// Run one `arche` command in the workspace and record every failure of it in `problems`.
///
/// A shell-level failure (an unavailable capsule, a lost shell) arrives without an exit code or
/// a stream of its own; it belongs in the report next to the command failures rather than ending
/// the whole graph, which is what the shared helper reports it as.
async fn arche(
    ctx: &mut Context,
    workspace: &str,
    args: &str,
    problems: &mut Vec<String>,
) -> ShellResult {
    let command = format!("cd {} && arche {args}", quote(workspace));
    let output = match call_shell(ctx, &command).await {
        Ok(output) => output,
        Err(error) => ShellResult {
            exit_code: None,
            stdout: String::new(),
            stderr: error,
        },
    };
    if output.exit_code != Some(0)
        || !output.stdout.trim().is_empty()
        || !output.stderr.trim().is_empty()
    {
        problems.push(command_error(&format!("arche {args}"), &output));
    }
    output
}

fn workspace(ctx: &Context) -> Result<String, NodeError> {
    ctx.var::<String>("arche_workspace")
        .or_else(|_| ctx.var::<String>("workspace"))
        .map_err(Into::into)
}

fn command_output(output: &ShellResult) -> Value {
    json!({
        "exit_code": output.exit_code,
        "stdout": output.stdout,
        "stderr": output.stderr,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ShellOutput, ShellTool, ToolError};
    use async_trait::async_trait;
    use graph_agent::ToolRegistry;
    use std::sync::Mutex;

    struct FakeShell {
        commands: Mutex<Vec<String>>,
        respond: Box<dyn Fn(&str) -> ShellOutput + Send + Sync>,
    }

    impl FakeShell {
        fn new(respond: impl Fn(&str) -> ShellOutput + Send + Sync + 'static) -> Arc<Self> {
            Arc::new(Self {
                commands: Mutex::new(Vec::new()),
                respond: Box::new(respond),
            })
        }

        fn commands(&self) -> Vec<String> {
            self.commands.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl Shell for FakeShell {
        async fn exec(&self, command: &str) -> Result<ShellOutput, ToolError> {
            self.commands.lock().unwrap().push(command.to_owned());
            Ok((self.respond)(command))
        }

        async fn upload(
            &self,
            _local: &std::path::Path,
            _container_path: &str,
        ) -> Result<(), ToolError> {
            Err(ToolError::Failed("not supported".to_owned()))
        }
    }

    fn output(code: i32, stdout: &str, stderr: &str) -> ShellOutput {
        ShellOutput {
            exit_code: Some(code),
            stdout: stdout.to_owned(),
            stderr: stderr.to_owned(),
        }
    }

    fn context() -> Context {
        let mut ctx = Context::new();
        ctx.set_var("arche_workspace", "/home/project".to_owned())
            .unwrap();
        ctx
    }

    fn context_with(shell: Arc<FakeShell>) -> Context {
        let mut ctx = context();
        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(ShellTool::new(shell))).unwrap();
        ctx.set_tool_registry(Arc::new(registry));
        ctx
    }

    #[test]
    fn selects_the_stage_completion_operation() {
        let task = json!({
            "stage": "work",
            "allowed_operations": [
                {"name": "work:completed"},
                {"name": "work:failed"}
            ]
        });
        assert_eq!(
            completion_operation(&task).unwrap(),
            ("work".to_owned(), "work:completed".to_owned())
        );

        let task = json!({
            "stage": "work",
            "allowed_operations": [
                {"name": "work:completed"},
                {"name": "work:complete"}
            ]
        });
        assert_eq!(
            completion_operation(&task).unwrap(),
            ("work".to_owned(), "work:complete".to_owned())
        );

        let task = json!({"stage": "work", "allowed_operations": []});
        assert!(completion_operation(&task).is_err());
    }

    #[test]
    fn builds_the_expected_graph() {
        let shell = FakeShell::new(|_| output(0, "", ""));
        let agent = RequirementAnalysisAgent::new(
            shell,
            PromptTemplate::literal("system"),
            PromptTemplate::literal("user"),
        )
        .unwrap();

        assert_eq!(agent.graph().id(), "requirement-analysis");
        assert_eq!(agent.graph().entry().as_str(), PREPARE_NODE);
        assert_eq!(
            agent
                .graph()
                .exits()
                .map(|exit| exit.as_str())
                .collect::<Vec<_>>(),
            vec![DONE_EXIT, FAILED_EXIT]
        );
    }

    #[tokio::test]
    async fn passes_when_checks_and_comments_are_empty() {
        let shell = FakeShell::new(|_| output(0, "", ""));
        let node = RequirementAnalysisVerifyNode::new();
        let mut ctx = context_with(shell.clone());

        let result = node.run(Value::Null, &mut ctx).await.unwrap();

        assert_eq!(result["passed"], true);
        assert_eq!(node.to(&result, &ctx).unwrap(), TransitionIndex(0));
        assert_eq!(
            shell.commands(),
            vec![
                "cd '/home/project' && arche check requirement",
                "cd '/home/project' && arche comment list requirement --subtree --open",
            ]
        );
    }

    #[tokio::test]
    async fn fails_when_check_reports_a_problem() {
        let shell = FakeShell::new(|command| {
            if command.contains("arche check") {
                output(0, "requirement/user/u: missing requirements", "")
            } else {
                output(0, "", "")
            }
        });
        let node = RequirementAnalysisVerifyNode::new();
        let mut ctx = context_with(shell);

        let result = node.run(Value::Null, &mut ctx).await.unwrap();

        assert_eq!(result["passed"], false);
        assert_eq!(node.to(&result, &ctx).unwrap(), TransitionIndex(1));
        let problems = result["problems"].as_array().unwrap();
        assert_eq!(problems.len(), 1);
        assert!(
            problems[0]
                .as_str()
                .unwrap()
                .contains("missing requirements")
        );
    }

    #[tokio::test]
    async fn fails_when_open_comments_exist() {
        let shell = FakeShell::new(|command| {
            if command.contains("arche comment list") {
                output(0, "7\topen\trequirement/story/s\tnot clear", "")
            } else {
                output(0, "", "")
            }
        });
        let node = RequirementAnalysisVerifyNode::new();
        let mut ctx = context_with(shell);

        let result = node.run(Value::Null, &mut ctx).await.unwrap();

        assert_eq!(result["passed"], false);
        assert_eq!(node.to(&result, &ctx).unwrap(), TransitionIndex(1));
        let problems = result["problems"].as_array().unwrap();
        assert_eq!(problems.len(), 1);
        assert!(problems[0].as_str().unwrap().contains("not clear"));
    }

    #[tokio::test]
    async fn fails_when_a_command_exits_non_zero_without_output() {
        let shell = FakeShell::new(|command| {
            if command.contains("arche check") {
                output(1, "", "")
            } else {
                output(0, "", "")
            }
        });
        let node = RequirementAnalysisVerifyNode::new();
        let mut ctx = context_with(shell);

        let result = node.run(Value::Null, &mut ctx).await.unwrap();

        assert_eq!(result["passed"], false);
        let problems = result["problems"].as_array().unwrap();
        assert!(problems[0].as_str().unwrap().contains("exit 1"));
    }

    #[tokio::test]
    async fn falls_back_to_the_workspace_variable() {
        let shell = FakeShell::new(|_| output(0, "", ""));
        let node = RequirementAnalysisVerifyNode::new();
        let mut ctx = Context::new();
        ctx.set_var("workspace", "/home/project".to_owned())
            .unwrap();
        let mut registry = ToolRegistry::new();
        registry
            .register(Arc::new(ShellTool::new(shell.clone())))
            .unwrap();
        ctx.set_tool_registry(Arc::new(registry));

        let result = node.run(Value::Null, &mut ctx).await.unwrap();

        assert_eq!(result["passed"], true);
        assert!(
            shell
                .commands()
                .iter()
                .all(|command| command.starts_with("cd '/home/project' && arche "))
        );
    }
}
