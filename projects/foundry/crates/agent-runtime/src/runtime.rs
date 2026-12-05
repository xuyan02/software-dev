//! One agent's graph runtime.
//!
//! graph-lang's runtime uses `Rc` and `?Send`. An agentd task is `Send`, so the
//! graph is built and run on a blocking thread while the model and the Foundry
//! tools stay in the `Send` owner.

use crate::{ContextBundle, RunError};
use async_trait::async_trait;
use graph_lang as gl;
use serde::Serialize;
use serde_json::Value;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

/// The graph file for a role, relative to the agent graph directory.
pub fn graph_file_for_role(role: &str) -> Option<&'static str> {
    Some(match role {
        "triage:classifier" => "triage/classifier.graph",
        "development_iteration:planner" => "development_iteration/planner.graph",
        "development_iteration:checker" => "development_iteration/checker.graph",
        "code_develop:task_merge_request_creator" => {
            "code_develop/task_merge_request_creator.graph"
        }
        "code_develop:task_developer" => "code_develop/task_developer.graph",
        "code_develop:reviewer_l1" => "code_develop/reviewer_l1.graph",
        "code_develop:reviewer_l2" => "code_develop/reviewer_l2.graph",
        "code_develop:reviewer_l3" => "code_develop/reviewer_l3.graph",
        "code_develop:reviewer_l4" => "code_develop/reviewer_l4.graph",
        "code_develop:task_merger" => "code_develop/task_merger.graph",
        "code_develop:resolver" => "code_develop/resolver.graph",
        "code_review_l1_full:reviewer" => "code_review_l1_full/reviewer.graph",
        "code_review_l2_full:reviewer" => "code_review_l2_full/reviewer.graph",
        "code_review_l3_full:reviewer" => "code_review_l3_full/reviewer.graph",
        "code_review_l4_full:reviewer" => "code_review_l4_full/reviewer.graph",
        _ => return None,
    })
}

#[derive(Debug, Clone)]
pub struct AgentRunRequest {
    pub agent_id: String,
    pub task_id: String,
    pub project_id: Option<String>,
    pub system_prompt: String,
    pub user_message: String,
    pub context: ContextBundle,
    pub task_input: Value,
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

enum RuntimeMode {
    Graph,
    /// The development-iteration inspector: poll the development pool and the
    /// main branch for open comments, sleep ten minutes, repeat.
    Inspector,
}

pub struct AgentRuntime {
    name: String,
    graph: PathBuf,
    model: Arc<dyn gl::llm::ModelGateway + Send + Sync>,
    tools: Arc<crate::ToolRegistry>,
    mode: RuntimeMode,
    client: Option<Arc<crate::FoundryClient>>,
}

impl AgentRuntime {
    pub fn new(
        name: impl Into<String>,
        graph: PathBuf,
        model: Arc<dyn gl::llm::ModelGateway + Send + Sync>,
        tools: Arc<crate::ToolRegistry>,
    ) -> Self {
        Self {
            name: name.into(),
            graph,
            model,
            tools,
            mode: RuntimeMode::Graph,
            client: None,
        }
    }

    pub fn new_inspector(
        name: impl Into<String>,
        graph: PathBuf,
        model: Arc<dyn gl::llm::ModelGateway + Send + Sync>,
        tools: Arc<crate::ToolRegistry>,
        client: Arc<crate::FoundryClient>,
    ) -> Self {
        Self {
            name: name.into(),
            graph,
            model,
            tools,
            mode: RuntimeMode::Inspector,
            client: Some(client),
        }
    }

    pub async fn run(&self, request: AgentRunRequest) -> Result<RunResult, RunError> {
        if matches!(self.mode, RuntimeMode::Inspector) {
            return self.inspect(request).await;
        }
        let name = self.name.clone();
        let graph = self.graph.clone();
        let model = Arc::clone(&self.model);
        let tools = Arc::clone(&self.tools);
        let handle = tokio::runtime::Handle::current();

        tokio::task::spawn_blocking(move || {
            let graph_tools = crate::graph_runtime::tools_for_graph(&tools);
            handle.block_on(crate::graph_runtime::run_graph(
                &name,
                &graph,
                Rc::new(SharedModel(model)),
                graph_tools,
                &request,
            ))
        })
        .await
        .map_err(|error| RunError::Graph(format!("agent graph task failed: {error}")))?
    }

    async fn inspect(&self, request: AgentRunRequest) -> Result<RunResult, RunError> {
        let client = self
            .client
            .as_ref()
            .ok_or_else(|| RunError::Graph("inspector has no Foundry client".to_owned()))?;
        loop {
            let issues = client
                .list_pooled_issues("development")
                .await
                .map_err(|error| RunError::Graph(error.to_string()))?;
            let project = client
                .get_project()
                .await
                .map_err(|error| RunError::Graph(error.to_string()))?;
            let project = project.get("project").unwrap_or(&project);
            let branch = project
                .get("git_branch")
                .and_then(serde_json::Value::as_str)
                .filter(|branch| !branch.is_empty())
                .ok_or_else(|| RunError::Graph("project has no git_branch".to_owned()))?;
            let comments = client
                .project_code_comments(branch, Some("open"))
                .await
                .map_err(|error| RunError::Graph(error.to_string()))?;

            let has_issues = issues.as_array().is_some_and(|issues| !issues.is_empty());
            let has_comments = comments
                .as_array()
                .is_some_and(|comments| !comments.is_empty());

            if has_issues || has_comments {
                return Ok(RunResult {
                    final_message: Some("work available".to_owned()),
                });
            }

            tokio::time::sleep(Duration::from_secs(600)).await;
        }
    }
}

struct SharedModel(Arc<dyn gl::llm::ModelGateway + Send + Sync>);

#[async_trait(?Send)]
impl gl::llm::ModelGateway for SharedModel {
    async fn complete(
        &self,
        request: gl::llm::LlmRequest,
    ) -> Result<gl::llm::LlmResponse, gl::llm::ModelError> {
        self.0.complete(request).await
    }

    fn context_window(&self) -> Option<usize> {
        self.0.context_window()
    }
}
