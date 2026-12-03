//! Visual design merge-request creation.
//!
//! The body is the shared [`crate::design_merge_request::run`] with the visual branch prefix and
//! title: this module used to carry a line-for-line copy, so fixes on the shared path (such as
//! checking the `created` operation before creating the merge request) never reached it.

use crate::{AgentRunRequest, RunError, RunResult, ToolRegistry};

pub async fn run(tools: &ToolRegistry, request: AgentRunRequest) -> Result<RunResult, RunError> {
    crate::design_merge_request::run(tools, request, "visual", "视觉").await
}
