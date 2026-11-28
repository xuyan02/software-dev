//! Requirement content review agent.
//!
//! Structure and field validity are covered by `arche check requirement`. The
//! LLM reviews the requirement space for completeness, clarity and correctness:
//! missing requirements, ambiguous descriptions, contradictions and factual
//! errors. It never edits requirement objects or submits. Upload commits/pushes
//! comments and RequirementReviewDecisionNode sends approved or rejected..

use crate::{
    AgentRunRequest, ArchePrepareNode, ArcheUploadNode, RequirementReviewDecisionNode, RunError,
    RunResult, Shell,
};
use graph_agent::{
    Agent, Context, Graph, GraphError, LlmConfig, LlmNode, LlmParams, LlmRuntime, ModelGateway,
    ModelProfileRef, NodeError, PromptTemplate, SkillError, SkillRegistry, ToolRegistry,
    TransitionIndex,
};
use serde_json::Value;
use std::sync::Arc;

const PREPARE_NODE: &str = "arche_prepare";
const REVIEW_NODE: &str = "requirement_content_review";
const UPLOAD_NODE: &str = "arche_upload";
const DECIDE_NODE: &str = "content_review_decision";
const DONE_EXIT: &str = "done";
const FAILED_EXIT: &str = "failed";

pub struct RequirementContentReviewAgent {
    graph: Graph,
}

impl RequirementContentReviewAgent {
    pub fn new(
        shell: Arc<dyn Shell>,
        system: PromptTemplate,
        user: PromptTemplate,
    ) -> Result<Self, GraphError> {
        let graph = Graph::builder("requirement-content-review")
            .entry(PREPARE_NODE)
            .exit(DONE_EXIT)
            .exit(FAILED_EXIT)
            .node(
                PREPARE_NODE,
                // Reviewers work on an existing requirements branch.
                ArchePrepareNode::new(Arc::clone(&shell), "requirements/", false),
            )
            .llm_node(REVIEW_NODE, RequirementContentReviewNode { system, user })
            .node(UPLOAD_NODE, ArcheUploadNode::new(Arc::clone(&shell))?)
            .node(
                DECIDE_NODE,
                RequirementReviewDecisionNode::new(Arc::clone(&shell)),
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

pub async fn run(
    model: Arc<dyn ModelGateway>,
    tools: Arc<ToolRegistry>,
    shell: Option<Arc<dyn Shell>>,
    request: AgentRunRequest,
) -> Result<RunResult, RunError> {
    let shell = shell.ok_or_else(|| {
        RunError::Graph("requirement content review requires an agent shell".to_owned())
    })?;
    let system = PromptTemplate::parse(CONTENT_REVIEW_SYSTEM_PROMPT)
        .map_err(|error| RunError::Graph(error.to_string()))?;
    let user = PromptTemplate::parse(CONTENT_REVIEW_USER_PROMPT)
        .map_err(|error| RunError::Graph(error.to_string()))?;
    let agent = RequirementContentReviewAgent::new(Arc::clone(&shell), system, user)
        .map_err(|error| RunError::Graph(error.to_string()))?;

    let rendered_context = request.context.render();
    let review_input = if rendered_context.is_empty() {
        request.user_message.clone()
    } else {
        format!("{rendered_context}\n\n{}", request.user_message)
    };

    // The LLM may inspect the task and add comments, but must not complete the
    // stage itself. RequirementReviewDecisionNode owns that operation..
    let mut tool_names = tools.names();
    tool_names
        .retain(|name| !matches!(name.as_str(), "task_operation" | "task_allowed_operations"));

    let llm = Arc::new(LlmRuntime::new(model, tools, Arc::new(NoSkills)));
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
        .set_var("review_input", review_input)
        .map_err(|error| RunError::Graph(error.to_string()))?;
    if let Some(project_id) = &request.project_id {
        context
            .set_var("project_id", project_id.clone())
            .map_err(|error| RunError::Graph(error.to_string()))?;
    }
    context.set_llm_config(
        REVIEW_NODE,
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

    let agent = Agent::new("requirement-content-review", agent.graph, llm);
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

const CONTENT_REVIEW_SYSTEM_PROMPT: &str =
    include_str!("../prompts/requirement-content-review/system.md");
const CONTENT_REVIEW_USER_PROMPT: &str =
    include_str!("../prompts/requirement-content-review/review.user.md");

struct RequirementContentReviewNode {
    system: PromptTemplate,
    user: PromptTemplate,
}

impl LlmNode for RequirementContentReviewNode {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ToolError;
    use async_trait::async_trait;

    struct FakeShell;

    #[async_trait]
    impl Shell for FakeShell {
        async fn exec(&self, _command: &str) -> Result<crate::ShellOutput, ToolError> {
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
    fn builds_the_expected_graph() {
        let agent = RequirementContentReviewAgent::new(
            Arc::new(FakeShell),
            PromptTemplate::literal("system"),
            PromptTemplate::literal("user"),
        )
        .unwrap();

        assert_eq!(agent.graph().id(), "requirement-content-review");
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
}
