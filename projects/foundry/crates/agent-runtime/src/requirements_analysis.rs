//! Requirement-analysis agent and its deterministic verification.
//!
//! The graph prepares the requirement branch, runs one analysis LLM node,
//! verifies the requirement space, and uploads the result. Verification accepts
//! the space only when `arche check` reports no problems and the requirement
//! subtree has no open review comments.

use crate::tool_shell::quote;
use crate::{
    AgentRunRequest, ArchePrepareNode, ArcheUploadNode, RunError, RunResult, Shell, ShellOutput,
};
use async_trait::async_trait;
use graph_agent::{
    Agent, Context, Graph, GraphError, LlmConfig, LlmNode, LlmParams, LlmRuntime, ModelGateway,
    ModelProfileRef, Node, NodeError, PromptTemplate, ToolRegistry, TransitionIndex,
};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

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
            .node(
                VERIFY_NODE,
                RequirementAnalysisVerifyNode::new(Arc::clone(&shell)),
            )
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

    let rendered_context = request.context.render();
    let analysis_input = if rendered_context.is_empty() {
        request.user_message.clone()
    } else {
        format!("{rendered_context}\n\n{}", request.user_message)
    };

    // The `work` stage only declares `started`/`completed`, so a failed
    // self-check would leave the task parked in `work` with nothing to see.
    // Keep a handle on the tools to report the failure through the platform's
    // `failed` operation, which makes the task retryable.
    let failure_tools = Arc::clone(&tools);
    let tool_context = graph_agent::ToolContext {
        run_id: request.task_id.clone(),
        agent_id: Some(request.agent_id.clone()),
        task_id: Some(request.task_id.clone()),
        project_id: request.project_id.clone(),
    };

    // The LLM must not complete the stage itself; TaskCompleteNode owns that.
    let mut tool_names = tools.names();
    tool_names
        .retain(|name| !matches!(name.as_str(), "task_operation" | "task_allowed_operations"));
    let llm = Arc::new(LlmRuntime::new(
        model,
        tools,
        Arc::new(crate::skills::NoSkills),
    ));
    let mut context = Context::new();
    context
        .set_var("task_id", request.task_id.clone())
        .map_err(|error| RunError::Graph(error.to_string()))?;
    context
        .set_var("task_input", request.task_input.clone())
        .map_err(|error| RunError::Graph(error.to_string()))?;
    context
        .set_var("stage", request.stage.clone().unwrap_or_default())
        .map_err(|error| RunError::Graph(error.to_string()))?;
    context
        .set_var("analysis_input", analysis_input)
        .map_err(|error| RunError::Graph(error.to_string()))?;
    if let Some(project_id) = &request.project_id {
        context
            .set_var("project_id", project_id.clone())
            .map_err(|error| RunError::Graph(error.to_string()))?;
    }
    context.set_llm_config(
        ANALYSIS_NODE,
        LlmConfig {
            model: ModelProfileRef::new(""),
            shared_system: PromptTemplate::literal(""),
            tools: tool_names,
            params: LlmParams::default(),
        },
    );
    context.set_tool_context(tool_context.clone());

    let agent = Agent::new("requirement-analysis", agent.graph, llm);
    let output = match agent.run(context, Value::Null).await {
        Ok(output) => output,
        Err(error) => {
            // A graph error is a machine/assembly failure (shell, clone, timeout),
            // not a content self-check failure: label it as such on the task.
            report_failure(
                &failure_tools,
                &tool_context,
                "本轮需求分析无法完成",
                &error.to_string(),
            )
            .await;
            return Err(RunError::Graph(error.to_string()));
        }
    };
    let text = output.output.to_string();
    if output.exit.as_str() == FAILED_EXIT {
        report_failure(&failure_tools, &tool_context, "需求自检未通过", &text).await;
        return Err(RunError::Graph(text));
    }
    Ok(RunResult {
        final_message: Some(text),
    })
}

/// Record the failed self-check on the task and move it into the platform's
/// `Failed` state, so the round is visible and can be retried.
async fn report_failure(
    tools: &Arc<ToolRegistry>,
    context: &graph_agent::ToolContext,
    summary: &str,
    reason: &str,
) {
    let task_id = context.task_id.clone().unwrap_or_default();
    if let Err(error) = tools
        .call(
            "task_comment",
            json!({
                "task_id": task_id,
                "body": format!("{summary}：{reason}"),
            }),
            context,
        )
        .await
    {
        tracing::warn!(
            task_id = %task_id,
            error = %error,
            "requirement analysis could not record the failure comment"
        );
    }
    if let Err(error) = tools
        .call(
            "task_operation",
            json!({ "task_id": task_id, "operation": "failed" }),
            context,
        )
        .await
    {
        tracing::warn!(
            task_id = %task_id,
            error = %error,
            "requirement analysis could not send the failed operation"
        );
    }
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
pub struct RequirementAnalysisVerifyNode {
    shell: Arc<dyn Shell>,
}

impl RequirementAnalysisVerifyNode {
    pub fn new(shell: Arc<dyn Shell>) -> Self {
        Self { shell }
    }
}

#[async_trait]
impl Node for RequirementAnalysisVerifyNode {
    async fn run(&self, _input: Value, ctx: &mut Context) -> Result<Value, NodeError> {
        let workspace = workspace(ctx)?;
        let check = arche(&self.shell, &workspace, "check requirement".to_owned()).await?;
        let comments = arche(
            &self.shell,
            &workspace,
            "comment list requirement --subtree --open".to_owned(),
        )
        .await?;

        let mut problems = Vec::new();
        collect_problem(&mut problems, "arche check requirement", &check);
        collect_problem(
            &mut problems,
            "arche comment list requirement --subtree --open",
            &comments,
        );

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

fn workspace(ctx: &Context) -> Result<String, NodeError> {
    ctx.var::<String>("arche_workspace")
        .or_else(|_| ctx.var::<String>("workspace"))
        .map_err(Into::into)
}

fn collect_problem(problems: &mut Vec<String>, command: &str, output: &ShellOutput) {
    let stdout = output.stdout.trim();
    let stderr = output.stderr.trim();
    if output.exit_code == Some(0) && stdout.is_empty() && stderr.is_empty() {
        return;
    }

    let mut message = format!("{command} failed");
    if let Some(code) = output.exit_code {
        message.push_str(&format!(" (exit {code})"));
    }
    if !stdout.is_empty() {
        message.push_str(&format!("\n{stdout}"));
    }
    if !stderr.is_empty() {
        message.push_str(&format!("\n{stderr}"));
    }
    problems.push(message);
}

fn command_output(output: &ShellOutput) -> Value {
    json!({
        "exit_code": output.exit_code,
        "stdout": output.stdout,
        "stderr": output.stderr,
    })
}

async fn arche(
    shell: &Arc<dyn Shell>,
    workspace: &str,
    args: String,
) -> Result<ShellOutput, NodeError> {
    let command = format!("cd {} && arche {}", quote(workspace), args);
    match tokio::time::timeout(Duration::from_secs(300), shell.exec(&command)).await {
        Ok(Ok(output)) => Ok(output),
        Ok(Err(error)) => Err(NodeError::failed(error.to_string())),
        Err(_) => Err(NodeError::failed(format!(
            "shell command timed out: {command}"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ToolError;
    use async_trait::async_trait;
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
        let node = RequirementAnalysisVerifyNode::new(shell.clone());
        let mut ctx = context();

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
        let node = RequirementAnalysisVerifyNode::new(shell);
        let mut ctx = context();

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
        let node = RequirementAnalysisVerifyNode::new(shell);
        let mut ctx = context();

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
        let node = RequirementAnalysisVerifyNode::new(shell);
        let mut ctx = context();

        let result = node.run(Value::Null, &mut ctx).await.unwrap();

        assert_eq!(result["passed"], false);
        let problems = result["problems"].as_array().unwrap();
        assert!(problems[0].as_str().unwrap().contains("exit 1"));
    }

    #[tokio::test]
    async fn falls_back_to_the_workspace_variable() {
        let shell = FakeShell::new(|_| output(0, "", ""));
        let node = RequirementAnalysisVerifyNode::new(shell.clone());
        let mut ctx = Context::new();
        ctx.set_var("workspace", "/home/project".to_owned())
            .unwrap();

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
