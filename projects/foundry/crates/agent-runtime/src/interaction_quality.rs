//! Interaction quality workflow.

use crate::quality_stage::{
    CheckSpec, StageSpec, run_design as design_stage, run_finalize as finalize_stage,
    run_review as review_stage,
};
use crate::{AgentRunRequest, RunError, RunResult};
use graph_agent::{ModelGateway, ToolRegistry};
use std::sync::Arc;

pub const SPEC: StageSpec = StageSpec {
    workflow: "interaction_design",
    quality_stage: "interaction",
    branch_prefix: "interaction/",
    title_prefix: "交互",
    checks: &[CheckSpec {
        command: "arche check interaction",
        empty_output: true,
    }],
    comment_target: Some("interaction"),
    pool: "interaction",
    next_pool: Some("visual"),
    label: "交互设计",
    next_label: "视觉设计",
    next_description: "交互设计已经提交，请开始视觉设计。",
};

const DESIGN_PROMPT: &str = include_str!("../prompts/interaction-quality/design.user.md");
const REVIEW_PROMPT: &str = include_str!("../prompts/interaction-quality/review.user.md");

pub type InteractionDesignAgent = crate::quality_stage::StageDesignAgent;
pub type InteractionReviewAgent = crate::quality_stage::StageReviewAgent;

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
