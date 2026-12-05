//! Shared deterministic machinery for one graded quality stage.
//!
//! Each stage still owns its workflow, agents, prompts and review standards.
//! This module only implements the mechanical steps that are identical across
//! stages:
//!
//! ```text
//! prepare -> LLM design -> verify -> upload -> complete
//! prepare -> LLM review -> upload -> gate
//! finalize -> quality level -> downstream issues -> MR
//! ```
//!
//! Nodes never hold a shell. Every command goes through the `shell` tool.

use crate::graph_run::{GraphRun, run_graph_with};
use crate::{AgentRunRequest, RunError, RunResult};
use graph_agent::{Graph, ModelGateway, PromptTemplate, ToolRegistry};
use std::sync::Arc;

mod agents;
mod finalize;
mod nodes;
mod spec;

pub use agents::{StageDesignAgent, StageReviewAgent};
pub use finalize::run_finalize;
pub(crate) use spec::{CODE_SUMMARY_CHECKS, CheckSpec, StageSpec, review_stage};

use spec::{DESIGN_NODE, DESIGN_RULES, REVIEW_NODE, REVIEW_RULES, stage_rules};

pub async fn run_design(
    spec: &StageSpec,
    model: Arc<dyn ModelGateway>,
    tools: Arc<ToolRegistry>,
    request: AgentRunRequest,
    system_prompt: &str,
    user_prompt: &str,
) -> Result<RunResult, RunError> {
    let system =
        PromptTemplate::parse(system_prompt).map_err(|error| RunError::Graph(error.to_string()))?;
    let user = PromptTemplate::parse(format!(
        "{}\n\n{user_prompt}",
        stage_rules(DESIGN_RULES, spec)
    ))
    .map_err(|error| RunError::Graph(error.to_string()))?;
    let agent = StageDesignAgent::new(spec, system, user)
        .map_err(|error| RunError::Graph(error.to_string()))?;
    run_graph(
        agent.graph,
        &format!("{}-work", spec.workflow),
        model,
        tools,
        request,
    )
    .await
}

pub async fn run_review(
    spec: &StageSpec,
    level: u8,
    model: Arc<dyn ModelGateway>,
    tools: Arc<ToolRegistry>,
    request: AgentRunRequest,
    system_prompt: &str,
    user_prompt: &str,
) -> Result<RunResult, RunError> {
    let system =
        PromptTemplate::parse(system_prompt).map_err(|error| RunError::Graph(error.to_string()))?;
    let user = PromptTemplate::parse(format!(
        "{}\n\n{user_prompt}",
        stage_rules(REVIEW_RULES, spec)
    ))
    .map_err(|error| RunError::Graph(error.to_string()))?;
    let agent = StageReviewAgent::new(spec, level, system, user)
        .map_err(|error| RunError::Graph(error.to_string()))?;
    run_graph(
        agent.graph,
        &format!("{}-{}", spec.workflow, review_stage(level)),
        model,
        tools,
        request,
    )
    .await
}

async fn run_graph(
    graph: Graph,
    agent_id: &str,
    model: Arc<dyn ModelGateway>,
    tools: Arc<ToolRegistry>,
    request: AgentRunRequest,
) -> Result<RunResult, RunError> {
    run_graph_with(
        GraphRun {
            graph,
            agent_id,
            llm_nodes: &[DESIGN_NODE, REVIEW_NODE],
            input_vars: &["design_input", "review_input"],
            unrunnable_label: "本轮无法完成",
            failed_label: "本轮无法完成",
        },
        model,
        tools,
        request,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::{DESIGN_RULES, REVIEW_RULES, StageSpec, review_stage, stage_rules};
    use crate::{
        architecture_quality, detail_quality, interaction_quality, requirement_quality,
        visual_quality,
    };
    use graph_agent::PromptTemplate;

    fn specs() -> Vec<(&'static str, &'static StageSpec)> {
        vec![
            ("architecture", &architecture_quality::SPEC),
            ("detail", &detail_quality::SPEC),
            ("interaction", &interaction_quality::SPEC),
            ("visual", &visual_quality::SPEC),
            ("requirement", &requirement_quality::SPEC),
        ]
    }

    #[test]
    fn reviewer_indices_map_to_workflow_stages() {
        assert_eq!(review_stage(1), "review_l2");
        assert_eq!(review_stage(4), "review_l5");
    }

    /// The rules every stage shares are written once; a stage only supplies its
    /// own checks, comment scope and label. A placeholder that is not filled in
    /// would reach the model as a literal `{{...}}`, and a stage that lost one
    /// of its checks would silently stop being told to run it.
    #[test]
    fn the_shared_rules_are_filled_in_from_the_stage_spec() {
        for (name, spec) in specs() {
            let design = stage_rules(DESIGN_RULES, spec);
            for placeholder in [
                "{{stage_label}}",
                "{{comment_command}}",
                "{{check_commands}}",
            ] {
                assert!(
                    !design.contains(placeholder),
                    "{name} design rules left {placeholder}"
                );
            }
            // Context variables stay as template variables for the run.
            assert!(design.contains("{{workspace}}"));
            assert!(design.contains("{{task_branch}}"));
            for check in spec.checks {
                assert!(
                    design.contains(check.command),
                    "{name} design rules lost `{}`",
                    check.command
                );
            }
            PromptTemplate::parse(format!("{design}\n\n{{{{design_input}}}}")).expect(name);

            let review = stage_rules(REVIEW_RULES, spec);
            assert!(
                review.contains(spec.label),
                "{name} review rules lost its label"
            );
            assert!(
                review.contains(&format!(
                    "comment list {}",
                    spec.comment_target.unwrap_or("")
                )),
                "{name} review rules lost the comment command"
            );
            PromptTemplate::parse(format!("{review}\n\n{{{{review_input}}}}")).expect(name);
        }
    }
}
