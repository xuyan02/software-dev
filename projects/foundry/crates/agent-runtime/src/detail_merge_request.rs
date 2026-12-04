//! Detailed design merge-request creation.

use crate::{AgentRunRequest, RunError, RunResult, ToolRegistry};

pub async fn run(tools: &ToolRegistry, request: AgentRunRequest) -> Result<RunResult, RunError> {
    crate::design_merge_request::run(
        tools,
        request,
        &crate::detail_quality::SPEC,
        "本轮设计已完成质量审查，等待审批合入。",
    )
    .await
}
