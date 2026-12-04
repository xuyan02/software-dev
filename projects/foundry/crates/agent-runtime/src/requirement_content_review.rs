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
    Context, Graph, GraphError, LlmNode, ModelGateway, NodeError, PromptTemplate, ToolRegistry,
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
            .node(UPLOAD_NODE, ArcheUploadNode::new()?)
            .node(DECIDE_NODE, RequirementReviewDecisionNode::new())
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
    let system = PromptTemplate::parse(crate::prompts::requirement_review_system(
        CONTENT_REVIEW_SYSTEM_PROMPT,
    ))
    .map_err(|error| RunError::Graph(error.to_string()))?;
    let user = PromptTemplate::parse(CONTENT_REVIEW_USER_PROMPT)
        .map_err(|error| RunError::Graph(error.to_string()))?;
    let agent = RequirementContentReviewAgent::new(Arc::clone(&shell), system, user)
        .map_err(|error| RunError::Graph(error.to_string()))?;
    // How a graph run is assembled (filtered tools, context variables, usage
    // logging, failure reporting) belongs to `quality_stage::run_graph_with`;
    // this module only says which node and input variable it uses.
    crate::quality_stage::run_graph_with(
        crate::quality_stage::GraphRun {
            graph: agent.graph,
            agent_id: "requirement-content-review",
            llm_nodes: &[REVIEW_NODE],
            input_vars: &["review_input"],
            unrunnable_label: "本次评审无法完成",
            failed_label: "本次评审未通过",
        },
        model,
        tools,
        request,
    )
    .await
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

    /// The two requirement review stages run over the same objects on the same
    /// branch and both write open comments, so overlapping criteria meant one
    /// defect was commented on twice and fixed twice. Each prompt now names what
    /// the other stage owns; a stage that starts judging the other's criteria
    /// again would have to delete that paragraph first.
    #[test]
    fn the_content_review_leaves_field_definitions_to_the_definition_review() {
        assert!(CONTENT_REVIEW_SYSTEM_PROMPT.contains("requirement-definition-review"));
        assert!(CONTENT_REVIEW_SYSTEM_PROMPT.contains("字段级判据不在"));
        assert!(CONTENT_REVIEW_SYSTEM_PROMPT.contains("requirement-style-review"));
    }

    /// The protocol both of the other requirement reviews share (workspace
    /// discipline, the two-step failure exit that keeps "did not read it" out of
    /// the pass path, reading the whole space, the output contract) is written
    /// once and composed here; the stage file only carries the content criteria.
    #[test]
    fn the_content_review_gets_the_shared_protocol() {
        let prompt = crate::prompts::requirement_review_system(CONTENT_REVIEW_SYSTEM_PROMPT);
        assert!(prompt.contains("本轮无法审查"));
        assert!(prompt.contains("只返回这个 JSON 对象"));
        assert!(!CONTENT_REVIEW_SYSTEM_PROMPT.contains("本轮无法审查"));
        graph_agent::PromptTemplate::parse(prompt).expect("valid prompt");
    }
}
