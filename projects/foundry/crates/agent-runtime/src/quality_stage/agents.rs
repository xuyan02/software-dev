//! The design and review graphs. Both are assembled from the same nodes and differ only in
//! the prompt family and the exit the gate sits on.

use super::nodes::{StagePrepareNode, StageVerifyNode};
use super::spec::{
    COMPLETE_NODE, DESIGN_NODE, DONE_EXIT, GATE_NODE, PREPARE_NODE, REVIEW_NODE, SNAPSHOT_NODE,
    StageSpec, UPLOAD_NODE, VERIFY_NODE, comment_command, review_stage,
};
use crate::TaskCompleteNode;
use crate::arche_upload::ArcheUploadNode;
use crate::graph_run::FAILED_EXIT;
use crate::quality_review::{CommentSnapshotNode, QualityGateNode};
use graph_agent::{Graph, GraphError, LlmNode, NodeError, PromptTemplate, TransitionIndex};
use serde_json::Value;

pub struct StageDesignAgent {
    pub(super) graph: Graph,
}

impl StageDesignAgent {
    pub fn new(
        spec: &StageSpec,
        system: PromptTemplate,
        user: PromptTemplate,
    ) -> Result<Self, GraphError> {
        let graph = Graph::builder(format!("{}-work", spec.workflow))
            .entry(PREPARE_NODE)
            .exit(DONE_EXIT)
            .exit(FAILED_EXIT)
            .node(
                PREPARE_NODE,
                StagePrepareNode {
                    spec: spec.clone(),
                    create_branch: true,
                },
            )
            .llm_node(DESIGN_NODE, PromptNode { system, user })
            .node(VERIFY_NODE, StageVerifyNode { spec: spec.clone() })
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

pub struct StageReviewAgent {
    pub(super) graph: Graph,
}

impl StageReviewAgent {
    pub fn new(
        spec: &StageSpec,
        level: u8,
        system: PromptTemplate,
        user: PromptTemplate,
    ) -> Result<Self, GraphError> {
        let stage = review_stage(level);
        let comment_command = comment_command(spec);
        let graph = Graph::builder(format!("{}-{}", spec.workflow, stage))
            .entry(PREPARE_NODE)
            .exit(DONE_EXIT)
            .exit(FAILED_EXIT)
            .node(
                PREPARE_NODE,
                StagePrepareNode {
                    spec: spec.clone(),
                    create_branch: false,
                },
            )
            .node(
                SNAPSHOT_NODE,
                CommentSnapshotNode::new(comment_command.clone()),
            )
            .llm_node(REVIEW_NODE, PromptNode { system, user })
            .node(UPLOAD_NODE, ArcheUploadNode::new()?)
            .node(
                GATE_NODE,
                QualityGateNode::new(stage, spec.quality_stage, level, comment_command),
            )
            .edge(PREPARE_NODE, 0, SNAPSHOT_NODE)
            .edge(PREPARE_NODE, 1, FAILED_EXIT)
            .edge(SNAPSHOT_NODE, 0, REVIEW_NODE)
            .edge(SNAPSHOT_NODE, 1, FAILED_EXIT)
            .edge(REVIEW_NODE, 0, UPLOAD_NODE)
            .edge(UPLOAD_NODE, 0, GATE_NODE)
            .edge(UPLOAD_NODE, 1, FAILED_EXIT)
            .edge(GATE_NODE, 0, DONE_EXIT)
            .edge(GATE_NODE, 1, FAILED_EXIT)
            .build()?;
        Ok(Self { graph })
    }

    pub fn graph(&self) -> &Graph {
        &self.graph
    }
}

/// One LLM node rendered from a system/user prompt pair.
///
/// Every prompt-driven stage node in this module is this node with different templates and
/// one transition, so the wrapper exists once.
pub(crate) struct PromptNode {
    system: PromptTemplate,
    user: PromptTemplate,
}

impl LlmNode for PromptNode {
    fn system(&self) -> &PromptTemplate {
        &self.system
    }
    fn user(&self) -> &PromptTemplate {
        &self.user
    }
    fn to(
        &self,
        _output: &Value,
        _ctx: &graph_agent::Context,
    ) -> Result<TransitionIndex, NodeError> {
        Ok(TransitionIndex(0))
    }
    fn transition_count(&self) -> usize {
        1
    }
}
