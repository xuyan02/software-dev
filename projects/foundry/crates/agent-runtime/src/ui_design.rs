//! UI-design agent graphs.
//!
//! The designer prepares the `ui/<task-id>` branch, draws one or more mockups
//! for each interaction element, verifies the interaction space, uploads and
//! completes the work stage. The UI reviewer reads every mockup image, writes
//! comments, uploads them, and lets the shared interaction decision node choose
//! `approved`/`rejected`.

use crate::{
    AgentRunRequest, ArchePrepareNode, ArcheUploadNode, InteractionDesignVerifyNode,
    InteractionReviewDecisionNode, RunError, RunResult, Shell, TaskCompleteNode,
};
use graph_agent::{
    Agent, Context, Graph, GraphError, LlmConfig, LlmNode, LlmParams, LlmRuntime, ModelGateway,
    ModelProfileRef, NodeError, PromptTemplate, SkillError, SkillRegistry, ToolRegistry,
    TransitionIndex,
};
use serde_json::Value;
use std::sync::Arc;

const PREPARE_NODE: &str = "arche_prepare";
const DESIGN_NODE: &str = "ui_design";
const REVIEW_NODE: &str = "ui_review";
const VERIFY_NODE: &str = "interaction_design_verify";
const UPLOAD_NODE: &str = "arche_upload";
const DECIDE_NODE: &str = "ui_review_decision";
const COMPLETE_NODE: &str = "task_complete";
const DONE_EXIT: &str = "done";
const FAILED_EXIT: &str = "failed";

pub struct UiDesignAgent {
    graph: Graph,
}

impl UiDesignAgent {
    pub fn new(
        shell: Arc<dyn Shell>,
        system: PromptTemplate,
        user: PromptTemplate,
    ) -> Result<Self, GraphError> {
        let graph = Graph::builder("ui-design")
            .entry(PREPARE_NODE)
            .exit(DONE_EXIT)
            .exit(FAILED_EXIT)
            .node(
                PREPARE_NODE,
                ArchePrepareNode::new(Arc::clone(&shell), "ui/", true),
            )
            .llm_node(DESIGN_NODE, UiDesignNode { system, user })
            .node(
                VERIFY_NODE,
                InteractionDesignVerifyNode::requiring_ui_mockups(Arc::clone(&shell)),
            )
            .node(UPLOAD_NODE, ArcheUploadNode::new(shell)?)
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

pub struct UiReviewAgent {
    graph: Graph,
}

impl UiReviewAgent {
    pub fn new(
        shell: Arc<dyn Shell>,
        system: PromptTemplate,
        user: PromptTemplate,
    ) -> Result<Self, GraphError> {
        let graph = Graph::builder("ui-review")
            .entry(PREPARE_NODE)
            .exit(DONE_EXIT)
            .exit(FAILED_EXIT)
            .node(
                PREPARE_NODE,
                ArchePrepareNode::new(Arc::clone(&shell), "ui/", false),
            )
            .llm_node(REVIEW_NODE, UiReviewNode { system, user })
            .node(UPLOAD_NODE, ArcheUploadNode::new(Arc::clone(&shell))?)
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

pub async fn run_design(
    model: Arc<dyn ModelGateway>,
    tools: Arc<ToolRegistry>,
    shell: Option<Arc<dyn Shell>>,
    request: AgentRunRequest,
) -> Result<RunResult, RunError> {
    let shell = shell
        .ok_or_else(|| RunError::Graph("UI design requires an agent shell".to_owned()))?;
    let system = PromptTemplate::parse(&request.system_prompt)
        .map_err(|error| RunError::Graph(error.to_string()))?;
    let user = PromptTemplate::parse(DESIGN_USER_PROMPT)
        .map_err(|error| RunError::Graph(error.to_string()))?;
    let agent = UiDesignAgent::new(Arc::clone(&shell), system, user)
        .map_err(|error| RunError::Graph(error.to_string()))?;
    run_graph(
        agent.graph,
        "ui-design",
        model,
        tools,
        request,
        DESIGN_NODE,
        "design_input",
    )
    .await
}

pub async fn run_review(
    model: Arc<dyn ModelGateway>,
    tools: Arc<ToolRegistry>,
    shell: Option<Arc<dyn Shell>>,
    request: AgentRunRequest,
) -> Result<RunResult, RunError> {
    let shell = shell
        .ok_or_else(|| RunError::Graph("UI review requires an agent shell".to_owned()))?;
    let system = PromptTemplate::parse(&request.system_prompt)
        .map_err(|error| RunError::Graph(error.to_string()))?;
    let user = PromptTemplate::parse(REVIEW_USER_PROMPT)
        .map_err(|error| RunError::Graph(error.to_string()))?;
    let agent = UiReviewAgent::new(Arc::clone(&shell), system, user)
        .map_err(|error| RunError::Graph(error.to_string()))?;
    run_graph(
        agent.graph,
        "ui-review",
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
    tool_names.retain(|name| !matches!(name.as_str(), "task_operation" | "task_allowed_operations"));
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

const DESIGN_USER_PROMPT: &str = include_str!("../prompts/ui-design/design.user.md");
const REVIEW_USER_PROMPT: &str = include_str!("../prompts/ui-design/review.user.md");

struct UiDesignNode {
    system: PromptTemplate,
    user: PromptTemplate,
}

impl LlmNode for UiDesignNode {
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

struct UiReviewNode {
    system: PromptTemplate,
    user: PromptTemplate,
}

impl LlmNode for UiReviewNode {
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
