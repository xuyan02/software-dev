//! Architecture quality workflow.

use crate::quality_stage::{
    CheckSpec, StageSpec, run_design as design_stage, run_finalize as finalize_stage,
    run_review as review_stage,
};
use crate::{AgentRunRequest, RunError, RunResult};
use graph_agent::{ModelGateway, ToolRegistry};
use std::sync::Arc;

pub const SPEC: StageSpec = StageSpec {
    workflow: "architecture_design",
    quality_stage: "architecture",
    branch_prefix: "architecture/",
    title_prefix: "架构",
    checks: &[
        CheckSpec {
            command: "arche structure check",
            empty_output: false,
        },
        CheckSpec {
            command: "arche check",
            empty_output: true,
        },
    ],
    comment_target: None,
    pool: "architecture_design",
    next_pool: Some("detailed_design"),
    label: "架构设计",
    next_label: "详细设计",
    next_description: "架构设计已经提交，请开始详细设计。",
};

const DESIGN_PROMPT: &str = include_str!("../prompts/architecture-quality/design.user.md");
const REVIEW_PROMPT: &str = include_str!("../prompts/architecture-quality/review.user.md");

pub type ArchitectureDesignAgent = crate::quality_stage::StageDesignAgent;
pub type ArchitectureReviewAgent = crate::quality_stage::StageReviewAgent;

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
