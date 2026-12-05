//! One agent's graph runtime.
//!
//! graph-lang's runtime uses `Rc` and `?Send`. The graph is awaited directly,
//! so it must run on a single-threaded executor (`LocalSet`), which is how
//! agentd runs its workers; it never blocks or moves to another thread.

use crate::{ContextBundle, RunError};
use async_trait::async_trait;
use graph_lang as gl;
use serde::Serialize;
use serde_json::Value;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

/// The graph file for a role, relative to the agent graph directory.
pub fn graph_file_for_role(role: &str) -> Option<&'static str> {
    Some(match role {
        "triage:classifier" => "triage/classifier.graph",
        "development_iteration:inspector" => "development_iteration/inspector.graph",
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

pub struct AgentRuntime {
    name: String,
    graph: PathBuf,
    model: Arc<dyn gl::llm::ModelGateway + Send + Sync>,
    tools: Arc<crate::ToolRegistry>,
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
        }
    }

    pub async fn run(&self, request: AgentRunRequest) -> Result<RunResult, RunError> {
        // The graph future is `!Send` (it holds `Rc` and a Lua state). Awaiting
        // it directly keeps it on the caller's task: agentd runs its workers on
        // one current-thread runtime with `LocalSet`, so this never blocks a
        // thread and never migrates to another one.
        let graph_tools = crate::graph_runtime::tools_for_graph(&self.tools);
        crate::graph_runtime::run_graph(
            &self.name,
            &self.graph,
            Rc::new(SharedModel(Arc::clone(&self.model))),
            graph_tools,
            &request,
        )
        .await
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
