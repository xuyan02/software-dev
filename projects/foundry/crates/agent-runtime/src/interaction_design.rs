//! Interaction-design agent graphs.
//!
//! The designer prepares the `interaction/<task-id>` branch, writes the
//! interaction space, verifies `arche check interaction`, uploads and completes
//! the work stage. Reviewers prepare the same branch without creating it, write
//! comments, upload, and let `InteractionReviewDecisionNode` decide
//! `approved`/`rejected`.

use crate::{
    AgentRunRequest, ArchePrepareNode, ArcheUploadNode, InteractionReviewDecisionNode, RunError,
    RunResult, Shell, ShellOutput, TaskCompleteNode,
};
use async_trait::async_trait;
use graph_agent::{
    Agent, Context, Graph, GraphError, LlmConfig, LlmNode, LlmParams, LlmRuntime, ModelGateway,
    ModelProfileRef, Node, NodeError, PromptTemplate, SkillError, SkillRegistry, ToolRegistry,
    TransitionIndex,
};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

const PREPARE_NODE: &str = "arche_prepare";
const DESIGN_NODE: &str = "interaction_design";
const VERIFY_NODE: &str = "interaction_design_verify";
const REVIEW_NODE: &str = "interaction_review";
const UPLOAD_NODE: &str = "arche_upload";
const DECIDE_NODE: &str = "interaction_review_decision";
const COMPLETE_NODE: &str = "task_complete";
const DONE_EXIT: &str = "done";
const FAILED_EXIT: &str = "failed";

pub struct InteractionDesignAgent {
    graph: Graph,
}

impl InteractionDesignAgent {
    pub fn new(
        shell: Arc<dyn Shell>,
        system: PromptTemplate,
        user: PromptTemplate,
    ) -> Result<Self, GraphError> {
        let graph = Graph::builder("interaction-design")
            .entry(PREPARE_NODE)
            .exit(DONE_EXIT)
            .exit(FAILED_EXIT)
            .node(
                PREPARE_NODE,
                ArchePrepareNode::new(Arc::clone(&shell), "interaction/", true),
            )
            .llm_node(DESIGN_NODE, InteractionDesignNode { system, user })
            .node(
                VERIFY_NODE,
                InteractionDesignVerifyNode::new(Arc::clone(&shell)),
            )
            .node(UPLOAD_NODE, ArcheUploadNode::new()?)
            .node(COMPLETE_NODE, TaskCompleteNode)
            .edge(PREPARE_NODE, 0, DESIGN_NODE)
            .edge(PREPARE_NODE, 1, FAILED_EXIT)
            .edge(DESIGN_NODE, 0, VERIFY_NODE)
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

pub struct InteractionReviewAgent {
    graph: Graph,
}

impl InteractionReviewAgent {
    pub fn new(
        shell: Arc<dyn Shell>,
        kind: InteractionReviewKind,
        system: PromptTemplate,
        user: PromptTemplate,
    ) -> Result<Self, GraphError> {
        let graph = Graph::builder(&format!("interaction-{}-review", kind.as_str()))
            .entry(PREPARE_NODE)
            .exit(DONE_EXIT)
            .exit(FAILED_EXIT)
            .node(
                PREPARE_NODE,
                ArchePrepareNode::new(Arc::clone(&shell), "interaction/", false),
            )
            .llm_node(REVIEW_NODE, InteractionReviewNode { system, user })
            .node(UPLOAD_NODE, ArcheUploadNode::new()?)
            .node(
                DECIDE_NODE,
                InteractionReviewDecisionNode::new(Arc::clone(&shell)),
            )
            .edge(PREPARE_NODE, 0, REVIEW_NODE)
            .edge(PREPARE_NODE, 1, FAILED_EXIT)
            .edge(REVIEW_NODE, 0, UPLOAD_NODE)
            .edge(UPLOAD_NODE, 0, DECIDE_NODE)
            .edge(UPLOAD_NODE, 1, FAILED_EXIT)
            .edge(DECIDE_NODE, 0, DONE_EXIT)
            .edge(DECIDE_NODE, 1, FAILED_EXIT)
            .build()?;
        Ok(Self { graph })
    }

    pub fn graph(&self) -> &Graph {
        &self.graph
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InteractionReviewKind {
    Definition,
    Content,
    Style,
}

impl InteractionReviewKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Definition => "definition",
            Self::Content => "content",
            Self::Style => "style",
        }
    }

    fn system_prompt(self) -> &'static str {
        match self {
            Self::Definition => DEFINITION_REVIEW_SYSTEM_PROMPT,
            Self::Content => CONTENT_REVIEW_SYSTEM_PROMPT,
            Self::Style => STYLE_REVIEW_SYSTEM_PROMPT,
        }
    }

    fn user_prompt(self) -> &'static str {
        match self {
            Self::Definition => DEFINITION_REVIEW_USER_PROMPT,
            Self::Content => CONTENT_REVIEW_USER_PROMPT,
            Self::Style => STYLE_REVIEW_USER_PROMPT,
        }
    }
}

pub async fn run_design(
    model: Arc<dyn ModelGateway>,
    tools: Arc<ToolRegistry>,
    shell: Option<Arc<dyn Shell>>,
    request: AgentRunRequest,
) -> Result<RunResult, RunError> {
    let shell = shell
        .ok_or_else(|| RunError::Graph("interaction design requires an agent shell".to_owned()))?;
    let system = PromptTemplate::parse(&request.system_prompt)
        .map_err(|error| RunError::Graph(error.to_string()))?;
    let user = PromptTemplate::parse(DESIGN_USER_PROMPT)
        .map_err(|error| RunError::Graph(error.to_string()))?;
    let agent = InteractionDesignAgent::new(Arc::clone(&shell), system, user)
        .map_err(|error| RunError::Graph(error.to_string()))?;
    run_graph(
        agent.graph,
        "interaction-design",
        model,
        tools,
        request,
        DESIGN_NODE,
        "design_input",
    )
    .await
}

pub async fn run_review(
    kind: InteractionReviewKind,
    model: Arc<dyn ModelGateway>,
    tools: Arc<ToolRegistry>,
    shell: Option<Arc<dyn Shell>>,
    request: AgentRunRequest,
) -> Result<RunResult, RunError> {
    let shell = shell.ok_or_else(|| {
        RunError::Graph(format!(
            "interaction {} review requires an agent shell",
            kind.as_str()
        ))
    })?;
    let system = PromptTemplate::parse(kind.system_prompt())
        .map_err(|error| RunError::Graph(error.to_string()))?;
    let user = PromptTemplate::parse(kind.user_prompt())
        .map_err(|error| RunError::Graph(error.to_string()))?;
    let agent = InteractionReviewAgent::new(Arc::clone(&shell), kind, system, user)
        .map_err(|error| RunError::Graph(error.to_string()))?;
    run_graph(
        agent.graph,
        &format!("interaction-{}-review", kind.as_str()),
        model,
        tools,
        request,
        REVIEW_NODE,
        "review_input",
    )
    .await
}

async fn run_graph(
    graph: Graph,
    agent_id: &str,
    model: Arc<dyn ModelGateway>,
    tools: Arc<ToolRegistry>,
    request: AgentRunRequest,
    llm_node: &str,
    input_var: &str,
) -> Result<RunResult, RunError> {
    let rendered_context = request.context.render();
    let input = if rendered_context.is_empty() {
        request.user_message.clone()
    } else {
        format!("{rendered_context}\n\n{}", request.user_message)
    };
    let mut tool_names = tools.names();
    tool_names
        .retain(|name| !matches!(name.as_str(), "task_operation" | "task_allowed_operations"));
    let llm = Arc::new(LlmRuntime::new(model, tools, Arc::new(NoSkills)));
    let mut context = Context::new();
    for (name, value) in [
        ("task_id", request.task_id.clone()),
        ("task_input", request.task_input.to_string()),
        ("stage", request.stage.clone().unwrap_or_default()),
        (input_var, input),
    ] {
        context
            .set_var(name, value)
            .map_err(|error| RunError::Graph(error.to_string()))?;
    }
    if let Some(project_id) = &request.project_id {
        context
            .set_var("project_id", project_id.clone())
            .map_err(|error| RunError::Graph(error.to_string()))?;
    }
    context.set_llm_config(
        llm_node,
        LlmConfig {
            model: ModelProfileRef::new(""),
            shared_system: PromptTemplate::literal(""),
            tools: tool_names,
            params: LlmParams::default(),
        },
    );
    context.set_tool_context(graph_agent::ToolContext {
        run_id: request.task_id.clone(),
        agent_id: Some(request.agent_id.clone()),
        task_id: Some(request.task_id.clone()),
        project_id: request.project_id.clone(),
    });
    let agent = Agent::new(agent_id, graph, llm);
    let output = agent
        .run(context, Value::Null)
        .await
        .map_err(|error| RunError::Graph(error.to_string()))?;
    let text = output.output.to_string();
    if output.exit.as_str() == FAILED_EXIT {
        return Err(RunError::Graph(text));
    }
    Ok(RunResult {
        final_message: Some(text),
    })
}

const DESIGN_USER_PROMPT: &str = include_str!("../prompts/interaction-design/design.user.md");
const DEFINITION_REVIEW_SYSTEM_PROMPT: &str =
    include_str!("../prompts/interaction-definition-review/system.md");
const DEFINITION_REVIEW_USER_PROMPT: &str =
    include_str!("../prompts/interaction-definition-review/review.user.md");
const CONTENT_REVIEW_SYSTEM_PROMPT: &str =
    include_str!("../prompts/interaction-content-review/system.md");
const CONTENT_REVIEW_USER_PROMPT: &str =
    include_str!("../prompts/interaction-content-review/review.user.md");
const STYLE_REVIEW_SYSTEM_PROMPT: &str =
    include_str!("../prompts/interaction-style-review/system.md");
const STYLE_REVIEW_USER_PROMPT: &str =
    include_str!("../prompts/interaction-style-review/review.user.md");

struct InteractionDesignNode {
    system: PromptTemplate,
    user: PromptTemplate,
}

impl LlmNode for InteractionDesignNode {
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

struct InteractionReviewNode {
    system: PromptTemplate,
    user: PromptTemplate,
}

impl LlmNode for InteractionReviewNode {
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

struct NoSkills;

impl SkillRegistry for NoSkills {
    fn prompt(&self, _id: &str) -> Result<Option<String>, SkillError> {
        Ok(None)
    }
}

pub struct InteractionDesignVerifyNode {
    shell: Arc<dyn Shell>,
    check_command: &'static str,
}

impl InteractionDesignVerifyNode {
    pub fn new(shell: Arc<dyn Shell>) -> Self {
        Self {
            shell,
            check_command: "check interaction",
        }
    }

    pub fn requiring_ui_mockups(shell: Arc<dyn Shell>) -> Self {
        Self {
            shell,
            check_command: "check interaction --require-ui-mockups",
        }
    }
}

#[async_trait]
impl Node for InteractionDesignVerifyNode {
    async fn run(&self, _input: Value, ctx: &mut Context) -> Result<Value, NodeError> {
        let workspace = workspace(ctx)?;
        let check = arche(&self.shell, &workspace, self.check_command.to_owned()).await?;
        let comments = arche(
            &self.shell,
            &workspace,
            "comment list interaction --subtree --open".to_owned(),
        )
        .await?;
        let mut problems = Vec::new();
        collect_problem(
            &mut problems,
            &format!("arche {}", self.check_command),
            &check,
        );
        collect_problem(
            &mut problems,
            "arche comment list interaction --subtree --open",
            &comments,
        );
        Ok(json!({
            "passed": problems.is_empty(),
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
    let command = format!("cd {} && arche {}", q(workspace), args);
    match tokio::time::timeout(Duration::from_secs(300), shell.exec(&command)).await {
        Ok(Ok(output)) => Ok(output),
        Ok(Err(error)) => Err(NodeError::failed(error.to_string())),
        Err(_) => Err(NodeError::failed(format!(
            "shell command timed out: {command}"
        ))),
    }
}

fn q(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ToolError;
    use async_trait::async_trait;

    struct FakeShell;

    #[async_trait]
    impl Shell for FakeShell {
        async fn exec(&self, _command: &str) -> Result<ShellOutput, ToolError> {
            Err(ToolError::Failed("not used".to_owned()))
        }

        async fn upload(
            &self,
            _local: &std::path::Path,
            _container_path: &str,
        ) -> Result<(), ToolError> {
            Err(ToolError::Failed("not supported".to_owned()))
        }
    }

    #[test]
    fn builds_design_and_review_graphs() {
        let design = InteractionDesignAgent::new(
            Arc::new(FakeShell),
            PromptTemplate::literal("system"),
            PromptTemplate::literal("user"),
        )
        .unwrap();
        assert_eq!(design.graph().id(), "interaction-design");
        assert_eq!(design.graph().entry().as_str(), PREPARE_NODE);
        assert_eq!(
            design
                .graph()
                .exits()
                .map(|exit| exit.as_str())
                .collect::<Vec<_>>(),
            vec![DONE_EXIT, FAILED_EXIT]
        );

        for kind in [
            InteractionReviewKind::Definition,
            InteractionReviewKind::Content,
            InteractionReviewKind::Style,
        ] {
            let review = InteractionReviewAgent::new(
                Arc::new(FakeShell),
                kind,
                PromptTemplate::literal("system"),
                PromptTemplate::literal("user"),
            )
            .unwrap();
            assert_eq!(
                review.graph().id(),
                format!("interaction-{}-review", kind.as_str())
            );
        }
    }
}
