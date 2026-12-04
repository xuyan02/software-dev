//! Deterministic merge-request creation for the requirements workflow.
//!
//! The body is the shared [`crate::design_merge_request::run`]; the requirements stage only
//! differs in its description.

use crate::{AgentRunRequest, RunError, RunResult, ToolRegistry};

pub async fn run(tools: &ToolRegistry, request: AgentRunRequest) -> Result<RunResult, RunError> {
    crate::design_merge_request::run(
        tools,
        request,
        &crate::requirement_quality::SPEC,
        "需求分析已通过定义审查、内容审查和文风审查，等待审批合入。",
    )
    .await
}
