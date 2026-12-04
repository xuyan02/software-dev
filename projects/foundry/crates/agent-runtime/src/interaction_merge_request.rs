//! Deterministic merge-request creation for the interaction workflow.
//!
//! The body is the shared [`crate::design_merge_request::run`]: this module used to carry a
//! line-for-line copy that created the merge request before checking `{stage}:created`, so the
//! ordering fix on the shared path never reached the interaction stage.

use crate::{AgentRunRequest, RunError, RunResult, ToolRegistry};

pub async fn run(tools: &ToolRegistry, request: AgentRunRequest) -> Result<RunResult, RunError> {
    crate::design_merge_request::run(
        tools,
        request,
        &crate::interaction_quality::SPEC,
        "交互设计已完成本轮质量审查，等待审批合入。",
    )
    .await
}
