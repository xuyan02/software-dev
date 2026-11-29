//! Foundry's agent turn, executed as a graph-agent LLM node.
//!
//! Foundry supplies the system/user prompt and Foundry tools. graph-agent owns
//! the model protocol, provider calls, tool loop and message history.

use crate::{
    ContextBundle, DeterministicMode, RunError, Shell, ToolRegistry, architecture_merge_request,
    architecture_quality, code_develop, code_quality, codesummary, design_baseline,
    detail_merge_request, detail_quality, deterministic, integration_test, interaction_design,
    interaction_merge_request, interaction_quality, requirement_content_review,
    requirement_definition_review, requirement_merge_request, requirement_quality,
    requirement_style_review, requirements_analysis, visual_design_merge_request, visual_quality,
};
use graph_agent::{
    Agent, Context, Graph, LlmConfig, LlmNode, LlmParams, LlmRuntime, ModelGateway,
    ModelProfileRef, NodeError, PromptTemplate, SkillError, SkillRegistry,
    ToolContext as GraphToolContext, TransitionIndex,
};
use serde::Serialize;
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Debug, Clone)]
pub struct AgentRunRequest {
    pub agent_id: String,
    pub task_id: String,
    pub project_id: Option<String>,
    pub system_prompt: String,
    pub user_message: String,
    pub context: ContextBundle,
    pub task_input: Value,
    /// Workflow stage of the task being executed. Deterministic runtimes use it
    /// to select stage-specific behavior; the model never chooses the stage.
    pub stage: Option<String>,
}

impl AgentRunRequest {
    pub fn new(
        agent_id: impl Into<String>,
        task_id: impl Into<String>,
        system_prompt: impl Into<String>,
        user_message: impl Into<String>,
    ) -> Self {
        Self {
            agent_id: agent_id.into(),
            task_id: task_id.into(),
            project_id: None,
            system_prompt: system_prompt.into(),
            user_message: user_message.into(),
            context: ContextBundle::default(),
            task_input: Value::Null,
            stage: None,
        }
    }

    pub fn with_project_id(mut self, project_id: impl Into<String>) -> Self {
        self.project_id = Some(project_id.into());
        self
    }

    pub fn with_stage(mut self, stage: Option<String>) -> Self {
        self.stage = stage;
        self
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct RunResult {
    pub final_message: Option<String>,
}

pub struct AgentRuntime {
    model: Arc<dyn ModelGateway>,
    tools: Arc<ToolRegistry>,
    shell: Option<Arc<dyn Shell>>,
    mode: RuntimeMode,
}

enum RuntimeMode {
    Generic,
    CodeDevelop,
    CodeQualityReview(u8),
    CodeQualityFinalize,
    IntegrationTestFinalize,
    CodeSummary,
    RequirementAnalysis,
    RequirementDefinitionReview,
    RequirementContentReview,
    RequirementStyleReview,
    RequirementQualityDesign,
    RequirementQualityReview(u8),
    RequirementQualityFinalize,
    RequirementsMergeRequest,
    InteractionDesign,
    InteractionQualityDesign,
    InteractionQualityReview(u8),
    InteractionQualityFinalize,
    InteractionDefinitionReview,
    InteractionContentReview,
    InteractionStyleReview,
    InteractionMergeRequest,
    VisualQualityDesign,
    VisualQualityReview(u8),
    VisualQualityFinalize,
    VisualDesignMergeRequest,
    ArchitectureQualityDesign,
    ArchitectureQualityReview(u8),
    ArchitectureQualityFinalize,
    ArchitectureMergeRequest,
    DetailQualityDesign,
    DetailQualityReview(u8),
    DetailQualityFinalize,
    DetailMergeRequest,
    Deterministic(DeterministicMode),
    Hybrid(DeterministicMode),
    DesignBaseline { state_dir: PathBuf },
}

impl AgentRuntime {
    pub fn new(model: Arc<dyn ModelGateway>, tools: Arc<ToolRegistry>) -> Self {
        Self {
            model,
            tools,
            shell: None,
            mode: RuntimeMode::Generic,
        }
    }

    pub fn new_code_develop(model: Arc<dyn ModelGateway>, tools: Arc<ToolRegistry>) -> Self {
        Self {
            model,
            tools,
            shell: None,
            mode: RuntimeMode::CodeDevelop,
        }
    }

    pub fn new_code_quality_review(
        model: Arc<dyn ModelGateway>,
        tools: Arc<ToolRegistry>,
        level: u8,
    ) -> Self {
        Self {
            model,
            tools,
            shell: None,
            mode: RuntimeMode::CodeQualityReview(level),
        }
    }

    pub fn new_code_quality_finalize(
        model: Arc<dyn ModelGateway>,
        tools: Arc<ToolRegistry>,
    ) -> Self {
        Self {
            model,
            tools,
            shell: None,
            mode: RuntimeMode::CodeQualityFinalize,
        }
    }

    pub fn new_integration_test_finalize(
        model: Arc<dyn ModelGateway>,
        tools: Arc<ToolRegistry>,
    ) -> Self {
        Self {
            model,
            tools,
            shell: None,
            mode: RuntimeMode::IntegrationTestFinalize,
        }
    }

    pub fn new_codesummary(
        model: Arc<dyn ModelGateway>,
        tools: Arc<ToolRegistry>,
        shell: Arc<dyn Shell>,
    ) -> Self {
        Self {
            model,
            tools,
            shell: Some(shell),
            mode: RuntimeMode::CodeSummary,
        }
    }

    pub fn new_requirement_analysis(
        model: Arc<dyn ModelGateway>,
        tools: Arc<ToolRegistry>,
        shell: Arc<dyn Shell>,
    ) -> Self {
        Self {
            model,
            tools,
            shell: Some(shell),
            mode: RuntimeMode::RequirementAnalysis,
        }
    }

    pub fn new_requirement_definition_review(
        model: Arc<dyn ModelGateway>,
        tools: Arc<ToolRegistry>,
        shell: Arc<dyn Shell>,
    ) -> Self {
        Self {
            model,
            tools,
            shell: Some(shell),
            mode: RuntimeMode::RequirementDefinitionReview,
        }
    }

    pub fn new_requirement_content_review(
        model: Arc<dyn ModelGateway>,
        tools: Arc<ToolRegistry>,
        shell: Arc<dyn Shell>,
    ) -> Self {
        Self {
            model,
            tools,
            shell: Some(shell),
            mode: RuntimeMode::RequirementContentReview,
        }
    }

    pub fn new_requirement_style_review(
        model: Arc<dyn ModelGateway>,
        tools: Arc<ToolRegistry>,
        shell: Arc<dyn Shell>,
    ) -> Self {
        Self {
            model,
            tools,
            shell: Some(shell),
            mode: RuntimeMode::RequirementStyleReview,
        }
    }

    pub fn new_requirements_merge_request(
        model: Arc<dyn ModelGateway>,
        tools: Arc<ToolRegistry>,
    ) -> Self {
        Self {
            model,
            tools,
            shell: None,
            mode: RuntimeMode::RequirementsMergeRequest,
        }
    }

    pub fn new_interaction_design(
        model: Arc<dyn ModelGateway>,
        tools: Arc<ToolRegistry>,
        shell: Arc<dyn Shell>,
    ) -> Self {
        Self {
            model,
            tools,
            shell: Some(shell),
            mode: RuntimeMode::InteractionDesign,
        }
    }

    pub fn new_interaction_quality_design(
        model: Arc<dyn ModelGateway>,
        tools: Arc<ToolRegistry>,
    ) -> Self {
        Self {
            model,
            tools,
            shell: None,
            mode: RuntimeMode::InteractionQualityDesign,
        }
    }

    pub fn new_interaction_quality_review(
        model: Arc<dyn ModelGateway>,
        tools: Arc<ToolRegistry>,
        level: u8,
    ) -> Self {
        Self {
            model,
            tools,
            shell: None,
            mode: RuntimeMode::InteractionQualityReview(level),
        }
    }

    pub fn new_interaction_quality_finalize(
        model: Arc<dyn ModelGateway>,
        tools: Arc<ToolRegistry>,
    ) -> Self {
        Self {
            model,
            tools,
            shell: None,
            mode: RuntimeMode::InteractionQualityFinalize,
        }
    }

    pub fn new_interaction_definition_review(
        model: Arc<dyn ModelGateway>,
        tools: Arc<ToolRegistry>,
        shell: Arc<dyn Shell>,
    ) -> Self {
        Self {
            model,
            tools,
            shell: Some(shell),
            mode: RuntimeMode::InteractionDefinitionReview,
        }
    }

    pub fn new_interaction_content_review(
        model: Arc<dyn ModelGateway>,
        tools: Arc<ToolRegistry>,
        shell: Arc<dyn Shell>,
    ) -> Self {
        Self {
            model,
            tools,
            shell: Some(shell),
            mode: RuntimeMode::InteractionContentReview,
        }
    }

    pub fn new_interaction_style_review(
        model: Arc<dyn ModelGateway>,
        tools: Arc<ToolRegistry>,
        shell: Arc<dyn Shell>,
    ) -> Self {
        Self {
            model,
            tools,
            shell: Some(shell),
            mode: RuntimeMode::InteractionStyleReview,
        }
    }

    pub fn new_interaction_merge_request(
        model: Arc<dyn ModelGateway>,
        tools: Arc<ToolRegistry>,
    ) -> Self {
        Self {
            model,
            tools,
            shell: None,
            mode: RuntimeMode::InteractionMergeRequest,
        }
    }

    pub fn new_requirement_quality_design(
        model: Arc<dyn ModelGateway>,
        tools: Arc<ToolRegistry>,
    ) -> Self {
        Self {
            model,
            tools,
            shell: None,
            mode: RuntimeMode::RequirementQualityDesign,
        }
    }

    pub fn new_requirement_quality_review(
        model: Arc<dyn ModelGateway>,
        tools: Arc<ToolRegistry>,
        level: u8,
    ) -> Self {
        Self {
            model,
            tools,
            shell: None,
            mode: RuntimeMode::RequirementQualityReview(level),
        }
    }

    pub fn new_requirement_quality_finalize(
        model: Arc<dyn ModelGateway>,
        tools: Arc<ToolRegistry>,
    ) -> Self {
        Self {
            model,
            tools,
            shell: None,
            mode: RuntimeMode::RequirementQualityFinalize,
        }
    }

    pub fn new_visual_quality_design(
        model: Arc<dyn ModelGateway>,
        tools: Arc<ToolRegistry>,
    ) -> Self {
        Self {
            model,
            tools,
            shell: None,
            mode: RuntimeMode::VisualQualityDesign,
        }
    }

    pub fn new_visual_quality_review(
        model: Arc<dyn ModelGateway>,
        tools: Arc<ToolRegistry>,
        level: u8,
    ) -> Self {
        Self {
            model,
            tools,
            shell: None,
            mode: RuntimeMode::VisualQualityReview(level),
        }
    }

    pub fn new_visual_quality_finalize(
        model: Arc<dyn ModelGateway>,
        tools: Arc<ToolRegistry>,
    ) -> Self {
        Self {
            model,
            tools,
            shell: None,
            mode: RuntimeMode::VisualQualityFinalize,
        }
    }

    pub fn new_architecture_quality_design(
        model: Arc<dyn ModelGateway>,
        tools: Arc<ToolRegistry>,
    ) -> Self {
        Self {
            model,
            tools,
            shell: None,
            mode: RuntimeMode::ArchitectureQualityDesign,
        }
    }

    pub fn new_architecture_quality_review(
        model: Arc<dyn ModelGateway>,
        tools: Arc<ToolRegistry>,
        level: u8,
    ) -> Self {
        Self {
            model,
            tools,
            shell: None,
            mode: RuntimeMode::ArchitectureQualityReview(level),
        }
    }

    pub fn new_architecture_quality_finalize(
        model: Arc<dyn ModelGateway>,
        tools: Arc<ToolRegistry>,
    ) -> Self {
        Self {
            model,
            tools,
            shell: None,
            mode: RuntimeMode::ArchitectureQualityFinalize,
        }
    }

    pub fn new_architecture_merge_request(
        model: Arc<dyn ModelGateway>,
        tools: Arc<ToolRegistry>,
    ) -> Self {
        Self {
            model,
            tools,
            shell: None,
            mode: RuntimeMode::ArchitectureMergeRequest,
        }
    }

    pub fn new_detail_quality_design(
        model: Arc<dyn ModelGateway>,
        tools: Arc<ToolRegistry>,
    ) -> Self {
        Self {
            model,
            tools,
            shell: None,
            mode: RuntimeMode::DetailQualityDesign,
        }
    }

    pub fn new_detail_quality_review(
        model: Arc<dyn ModelGateway>,
        tools: Arc<ToolRegistry>,
        level: u8,
    ) -> Self {
        Self {
            model,
            tools,
            shell: None,
            mode: RuntimeMode::DetailQualityReview(level),
        }
    }

    pub fn new_detail_quality_finalize(
        model: Arc<dyn ModelGateway>,
        tools: Arc<ToolRegistry>,
    ) -> Self {
        Self {
            model,
            tools,
            shell: None,
            mode: RuntimeMode::DetailQualityFinalize,
        }
    }

    pub fn new_detail_merge_request(
        model: Arc<dyn ModelGateway>,
        tools: Arc<ToolRegistry>,
    ) -> Self {
        Self {
            model,
            tools,
            shell: None,
            mode: RuntimeMode::DetailMergeRequest,
        }
    }

    pub fn new_visual_design_merge_request(
        model: Arc<dyn ModelGateway>,
        tools: Arc<ToolRegistry>,
    ) -> Self {
        Self {
            model,
            tools,
            shell: None,
            mode: RuntimeMode::VisualDesignMergeRequest,
        }
    }

    pub fn new_deterministic(
        model: Arc<dyn ModelGateway>,
        mode: DeterministicMode,
        tools: Arc<ToolRegistry>,
        shell: Option<Arc<dyn Shell>>,
    ) -> Self {
        Self {
            model,
            tools,
            shell,
            mode: RuntimeMode::Deterministic(mode),
        }
    }

    pub fn new_hybrid(
        model: Arc<dyn ModelGateway>,
        mode: DeterministicMode,
        tools: Arc<ToolRegistry>,
        shell: Option<Arc<dyn Shell>>,
    ) -> Self {
        Self {
            model,
            tools,
            shell,
            mode: RuntimeMode::Hybrid(mode),
        }
    }

    pub fn new_design_baseline(
        model: Arc<dyn ModelGateway>,
        tools: Arc<ToolRegistry>,
        shell: Arc<dyn Shell>,
        state_dir: PathBuf,
    ) -> Self {
        Self {
            model,
            tools,
            shell: Some(shell),
            mode: RuntimeMode::DesignBaseline { state_dir },
        }
    }

    pub async fn run(&self, request: AgentRunRequest) -> Result<RunResult, RunError> {
        match &self.mode {
            RuntimeMode::CodeDevelop => {
                code_develop::run(Arc::clone(&self.model), Arc::clone(&self.tools), request).await
            }
            RuntimeMode::CodeQualityReview(level) => {
                let system = request.system_prompt.clone();
                code_quality::run_review(
                    *level,
                    Arc::clone(&self.model),
                    Arc::clone(&self.tools),
                    request,
                    &system,
                    include_str!("../prompts/code-quality/review.user.md"),
                )
                .await
            }
            RuntimeMode::CodeQualityFinalize => {
                code_quality::run_finalize(Arc::clone(&self.tools), request).await
            }
            RuntimeMode::IntegrationTestFinalize => {
                integration_test::run_finalize(&self.tools, request).await
            }
            RuntimeMode::Generic => self.run_generic(request).await,
            RuntimeMode::CodeSummary => self.run_codesummary(request).await,
            RuntimeMode::RequirementAnalysis => {
                requirements_analysis::run(
                    Arc::clone(&self.model),
                    Arc::clone(&self.tools),
                    self.shell.clone(),
                    request,
                )
                .await
            }
            RuntimeMode::RequirementDefinitionReview => {
                requirement_definition_review::run(
                    Arc::clone(&self.model),
                    Arc::clone(&self.tools),
                    self.shell.clone(),
                    request,
                )
                .await
            }
            RuntimeMode::RequirementContentReview => {
                requirement_content_review::run(
                    Arc::clone(&self.model),
                    Arc::clone(&self.tools),
                    self.shell.clone(),
                    request,
                )
                .await
            }
            RuntimeMode::RequirementStyleReview => {
                requirement_style_review::run(
                    Arc::clone(&self.model),
                    Arc::clone(&self.tools),
                    self.shell.clone(),
                    request,
                )
                .await
            }
            RuntimeMode::RequirementQualityDesign => {
                requirement_quality::run_design(
                    Arc::clone(&self.model),
                    Arc::clone(&self.tools),
                    request,
                )
                .await
            }
            RuntimeMode::RequirementQualityReview(level) => {
                requirement_quality::run_review(
                    *level,
                    Arc::clone(&self.model),
                    Arc::clone(&self.tools),
                    request,
                )
                .await
            }
            RuntimeMode::RequirementQualityFinalize => {
                requirement_quality::run_finalize(Arc::clone(&self.tools), request).await
            }
            RuntimeMode::RequirementsMergeRequest => {
                requirement_merge_request::run(&self.tools, request).await
            }
            RuntimeMode::InteractionDesign => {
                interaction_design::run_design(
                    Arc::clone(&self.model),
                    Arc::clone(&self.tools),
                    self.shell.clone(),
                    request,
                )
                .await
            }
            RuntimeMode::InteractionQualityDesign => {
                interaction_quality::run_design(
                    Arc::clone(&self.model),
                    Arc::clone(&self.tools),
                    request,
                )
                .await
            }
            RuntimeMode::InteractionQualityReview(level) => {
                interaction_quality::run_review(
                    *level,
                    Arc::clone(&self.model),
                    Arc::clone(&self.tools),
                    request,
                )
                .await
            }
            RuntimeMode::InteractionQualityFinalize => {
                interaction_quality::run_finalize(Arc::clone(&self.tools), request).await
            }
            RuntimeMode::InteractionDefinitionReview => {
                interaction_design::run_review(
                    interaction_design::InteractionReviewKind::Definition,
                    Arc::clone(&self.model),
                    Arc::clone(&self.tools),
                    self.shell.clone(),
                    request,
                )
                .await
            }
            RuntimeMode::InteractionContentReview => {
                interaction_design::run_review(
                    interaction_design::InteractionReviewKind::Content,
                    Arc::clone(&self.model),
                    Arc::clone(&self.tools),
                    self.shell.clone(),
                    request,
                )
                .await
            }
            RuntimeMode::InteractionStyleReview => {
                interaction_design::run_review(
                    interaction_design::InteractionReviewKind::Style,
                    Arc::clone(&self.model),
                    Arc::clone(&self.tools),
                    self.shell.clone(),
                    request,
                )
                .await
            }
            RuntimeMode::InteractionMergeRequest => {
                interaction_merge_request::run(&self.tools, request).await
            }
            RuntimeMode::VisualQualityDesign => {
                visual_quality::run_design(
                    Arc::clone(&self.model),
                    Arc::clone(&self.tools),
                    request,
                )
                .await
            }
            RuntimeMode::VisualQualityReview(level) => {
                visual_quality::run_review(
                    *level,
                    Arc::clone(&self.model),
                    Arc::clone(&self.tools),
                    request,
                )
                .await
            }
            RuntimeMode::VisualQualityFinalize => {
                visual_quality::run_finalize(Arc::clone(&self.tools), request).await
            }
            RuntimeMode::ArchitectureQualityDesign => {
                architecture_quality::run_design(
                    Arc::clone(&self.model),
                    Arc::clone(&self.tools),
                    request,
                )
                .await
            }
            RuntimeMode::ArchitectureQualityReview(level) => {
                architecture_quality::run_review(
                    *level,
                    Arc::clone(&self.model),
                    Arc::clone(&self.tools),
                    request,
                )
                .await
            }
            RuntimeMode::ArchitectureQualityFinalize => {
                architecture_quality::run_finalize(Arc::clone(&self.tools), request).await
            }
            RuntimeMode::ArchitectureMergeRequest => {
                architecture_merge_request::run(&self.tools, request).await
            }
            RuntimeMode::DetailQualityDesign => {
                detail_quality::run_design(
                    Arc::clone(&self.model),
                    Arc::clone(&self.tools),
                    request,
                )
                .await
            }
            RuntimeMode::DetailQualityReview(level) => {
                detail_quality::run_review(
                    *level,
                    Arc::clone(&self.model),
                    Arc::clone(&self.tools),
                    request,
                )
                .await
            }
            RuntimeMode::DetailQualityFinalize => {
                detail_quality::run_finalize(Arc::clone(&self.tools), request).await
            }
            RuntimeMode::DetailMergeRequest => {
                detail_merge_request::run(&self.tools, request).await
            }
            RuntimeMode::VisualDesignMergeRequest => {
                visual_design_merge_request::run(&self.tools, request).await
            }
            RuntimeMode::Deterministic(mode) => {
                deterministic::run(*mode, &self.tools, self.shell.as_ref(), request).await
            }
            RuntimeMode::Hybrid(mode) => {
                if deterministic::handles_stage(*mode, request.stage.as_deref()) {
                    deterministic::run(*mode, &self.tools, self.shell.as_ref(), request).await
                } else {
                    self.run_generic(request).await
                }
            }
            RuntimeMode::DesignBaseline { state_dir } => {
                design_baseline::run(
                    Arc::clone(&self.model),
                    Arc::clone(&self.tools),
                    self.shell.clone(),
                    request,
                    state_dir.clone(),
                )
                .await
            }
        }
    }

    async fn run_codesummary(&self, request: AgentRunRequest) -> Result<RunResult, RunError> {
        codesummary::run(
            Arc::clone(&self.model),
            Arc::clone(&self.tools),
            self.shell.clone(),
            request,
        )
        .await
    }

    async fn run_generic(&self, request: AgentRunRequest) -> Result<RunResult, RunError> {
        let rendered_context = request.context.render();
        let user = if rendered_context.is_empty() {
            request.user_message
        } else {
            format!("{rendered_context}\n\n{}", request.user_message)
        };
        let node = FoundryLlmNode {
            system: PromptTemplate::literal(request.system_prompt),
            user: PromptTemplate::parse(include_str!("../prompts/generic/llm.user.md"))
                .expect("valid generic user template"),
        };
        let graph = Graph::builder("foundry-agent")
            .entry("agent")
            .exit("done")
            .llm_node("agent", node)
            .edge("agent", 0, "done")
            .build()
            .map_err(|error| RunError::Graph(error.to_string()))?;
        let llm = Arc::new(LlmRuntime::new(
            Arc::clone(&self.model),
            Arc::clone(&self.tools),
            Arc::new(NoSkills),
        ));
        let agent = Agent::new("foundry-agent", graph, llm);

        let mut context = Context::new();
        context
            .set_var("task_id", request.task_id.clone())
            .map_err(|error| RunError::Graph(error.to_string()))?;
        if let Some(project_id) = &request.project_id {
            context
                .set_var("project_id", project_id.clone())
                .map_err(|error| RunError::Graph(error.to_string()))?;
        }
        context.set_llm_config(
            "agent",
            LlmConfig {
                model: ModelProfileRef::new(""),
                shared_system: PromptTemplate::literal(""),
                tools: self.tools.names(),
                params: LlmParams::default(),
            },
        );
        context.set_tool_context(GraphToolContext {
            run_id: request.task_id.clone(),
            agent_id: Some(request.agent_id),
            task_id: Some(request.task_id),
            project_id: request.project_id,
        });
        let output = agent
            .run(context, Value::String(user))
            .await
            .map_err(|error| RunError::Graph(error.to_string()))?;
        let final_message = output
            .output
            .get("message")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| output.output.as_str().map(str::to_owned))
            .unwrap_or_else(|| output.output.to_string());
        Ok(RunResult {
            final_message: Some(final_message),
        })
    }

    /// Compatibility helper for callers that used the old loop API.
    pub async fn run_to_completion(&self, request: AgentRunRequest) -> Result<RunResult, RunError> {
        self.run(request).await
    }
}

struct FoundryLlmNode {
    system: PromptTemplate,
    user: PromptTemplate,
}

impl LlmNode for FoundryLlmNode {
    fn system(&self) -> &PromptTemplate {
        &self.system
    }

    fn user(&self) -> &PromptTemplate {
        &self.user
    }

    fn to(&self, _output: &Value, _context: &Context) -> Result<TransitionIndex, NodeError> {
        Ok(TransitionIndex(0))
    }

    fn transition_count(&self) -> usize {
        1
    }
}

struct NoSkills;

impl SkillRegistry for NoSkills {
    fn prompt(&self, _id: &str) -> Result<Option<String>, SkillError> {
        Ok(None)
    }
}
