//! Requirement quality workflow.

use crate::quality_stage::{
    CheckSpec, StageSpec, run_design as design_stage, run_finalize as finalize_stage,
    run_review as review_stage,
};
use crate::{AgentRunRequest, RunError, RunResult};
use graph_agent::{ModelGateway, ToolRegistry};
use std::sync::Arc;

pub const SPEC: StageSpec = StageSpec {
    workflow: "requirement",
    quality_stage: "requirement",
    branch_prefix: "requirements/",
    title_prefix: "需求",
    checks: &[
        CheckSpec {
            command: "arche check requirement",
            empty_output: true,
        },
        CheckSpec {
            command: "arche comment list requirement --subtree --open",
            empty_output: true,
        },
    ],
    comment_target: Some("requirement"),
    pool: "requirements",
    next_pool: Some("interaction"),
    label: "需求设计",
    next_label: "交互设计",
    next_description: "需求设计已经提交，请开始交互设计。",
};

const DESIGN_PROMPT: &str = include_str!("../prompts/requirement-quality/design.user.md");
const REVIEW_PROMPT: &str = include_str!("../prompts/requirement-quality/review.user.md");

pub type RequirementDesignAgent = crate::quality_stage::StageDesignAgent;
pub type RequirementReviewAgent = crate::quality_stage::StageReviewAgent;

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
