//! Architecture merge-request creation.
//!
//! The branch prefix and title come from [`crate::architecture_quality::SPEC`], so the stage's
//! definition is the only place that names them.

use crate::{AgentRunRequest, RunError, RunResult, ToolRegistry};

pub async fn run(tools: &ToolRegistry, request: AgentRunRequest) -> Result<RunResult, RunError> {
    crate::design_merge_request::run(
        tools,
        request,
        &crate::architecture_quality::SPEC,
        "本轮设计已完成质量审查，等待审批合入。",
    )
    .await
}
