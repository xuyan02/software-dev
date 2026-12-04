//! Requirement language/style review agent.
//!
//! The LLM checks terminology, references, ambiguity and readability, then
//! writes comments. It never edits objects or submits. Upload pushes comments;
//! the decision node sends `approved` when the branch has no open comments and
//! `rejected` otherwise.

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
const REVIEW_NODE: &str = "requirement_style_review";
const UPLOAD_NODE: &str = "arche_upload";
const DECIDE_NODE: &str = "style_review_decision";
const DONE_EXIT: &str = "done";
const FAILED_EXIT: &str = "failed";

pub struct StyleReviewAgent {
    graph: Graph,
}

impl StyleReviewAgent {
    pub fn new(
        shell: Arc<dyn Shell>,
        system: PromptTemplate,
        user: PromptTemplate,
    ) -> Result<Self, GraphError> {
        let graph = Graph::builder("requirement-style-review")
            .entry(PREPARE_NODE)
            .exit(DONE_EXIT)
            .exit(FAILED_EXIT)
            .node(
                PREPARE_NODE,
                ArchePrepareNode::new(Arc::clone(&shell), "requirements/", false),
            )
            .llm_node(REVIEW_NODE, StyleReviewNode { system, user })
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
        RunError::Graph("requirement style review requires an agent shell".to_owned())
    })?;
    let system = PromptTemplate::parse(crate::prompts::requirement_review_system(
        STYLE_REVIEW_SYSTEM_PROMPT,
    ))
    .map_err(|error| RunError::Graph(error.to_string()))?;
    let user = PromptTemplate::parse(STYLE_REVIEW_USER_PROMPT)
        .map_err(|error| RunError::Graph(error.to_string()))?;
    let agent = StyleReviewAgent::new(Arc::clone(&shell), system, user)
        .map_err(|error| RunError::Graph(error.to_string()))?;
    // How a graph run is assembled (filtered tools, context variables, usage
    // logging, failure reporting) belongs to `quality_stage::run_graph_with`;
    // this module only says which node and input variable it uses.
    crate::quality_stage::run_graph_with(
        crate::quality_stage::GraphRun {
            graph: agent.graph,
            agent_id: "requirement-style-review",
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

const STYLE_REVIEW_SYSTEM_PROMPT: &str =
    include_str!("../prompts/requirement-style-review/system.md");
const STYLE_REVIEW_USER_PROMPT: &str =
    include_str!("../prompts/requirement-style-review/review.user.md");

struct StyleReviewNode {
    system: PromptTemplate,
    user: PromptTemplate,
}

impl LlmNode for StyleReviewNode {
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
    use crate::{ShellOutput, ToolError};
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
    fn builds_the_expected_graph() {
        let agent = StyleReviewAgent::new(
            Arc::new(FakeShell),
            PromptTemplate::literal("system"),
            PromptTemplate::literal("user"),
        )
        .unwrap();

        assert_eq!(agent.graph().id(), "requirement-style-review");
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

    /// See `requirement_content_review`: the shared protocol is composed once
    /// here too, and the failure exit is not repeated in the stage file.
    #[test]
    fn the_style_review_gets_the_shared_protocol() {
        let prompt = crate::prompts::requirement_review_system(STYLE_REVIEW_SYSTEM_PROMPT);
        assert!(prompt.contains("本轮无法审查"));
        assert!(prompt.contains("只返回这个 JSON 对象"));
        assert!(!STYLE_REVIEW_SYSTEM_PROMPT.contains("本轮无法审查"));
        graph_agent::PromptTemplate::parse(prompt).expect("valid prompt");
    }
}
