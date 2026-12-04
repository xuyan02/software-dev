//! Visual design quality workflow.

use crate::quality_stage::{
    CheckSpec, StageSpec, run_design as design_stage, run_finalize as finalize_stage,
    run_review as review_stage,
};
use crate::{AgentRunRequest, RunError, RunResult};
use graph_agent::{ModelGateway, ToolRegistry};
use std::sync::Arc;

pub const SPEC: StageSpec = StageSpec {
    workflow: "visual_design",
    quality_stage: "visual",
    branch_prefix: "visual/",
    title_prefix: "视觉",
    checks: &[CheckSpec {
        command: "arche check interaction --require-ui-mockups",
        empty_output: true,
    }],
    comment_target: Some("interaction"),
    pool: "visual",
    next_pool: Some("architecture_design"),
    label: "视觉设计",
    next_label: "架构设计",
    next_description: "视觉设计已经提交，请开始架构设计。",
};

const DESIGN_PROMPT: &str = include_str!("../prompts/visual-quality/design.user.md");
const REVIEW_PROMPT: &str = include_str!("../prompts/visual-quality/review.user.md");

pub type VisualDesignAgent = crate::quality_stage::StageDesignAgent;
pub type VisualReviewAgent = crate::quality_stage::StageReviewAgent;

pub async fn run_design(
    model: Arc<dyn ModelGateway>,
    tools: Arc<ToolRegistry>,
    request: AgentRunRequest,
) -> Result<RunResult, RunError> {
    let system = request.system_prompt.clone();
    design_stage(&SPEC, model, tools, request, &system, DESIGN_PROMPT).await
}

pub async fn run_review(
    level: u8,
    model: Arc<dyn ModelGateway>,
    tools: Arc<ToolRegistry>,
    request: AgentRunRequest,
) -> Result<RunResult, RunError> {
    let system = request.system_prompt.clone();
    review_stage(&SPEC, level, model, tools, request, &system, REVIEW_PROMPT).await
}

pub async fn run_finalize(
    tools: Arc<ToolRegistry>,
    request: AgentRunRequest,
) -> Result<RunResult, RunError> {
    finalize_stage(&SPEC, tools, request).await
}
