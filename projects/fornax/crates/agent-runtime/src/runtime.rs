//! One agent's graph runtime.
//!
//! graph-lang's runtime uses `Rc` and `?Send`. `AgentRuntime::run` awaits the
//! graph directly instead of spawning it, so the graph stays on the caller's
//! task: it must run on a single-threaded executor (`LocalSet`), which is how
//! agentd runs its workers, and it never blocks a thread or migrates to
//! another one. Callers that need a `Send` future must run it on their own
//! dedicated thread; this crate never moves the graph for them.

use crate::{ContextBundle, RunError};
use async_trait::async_trait;
use graph_lang as gl;
use serde::Serialize;
use serde_json::Value;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

/// The graph file for a role, relative to the agent graph directory.
///
/// A role key is `{workflow}:{role}`, so the answer is
/// `{workflow}/{role}.graph`: the agent graph directory (set by
/// `FORNAX_AGENT_DIR`) is the root, and `agents/` is not part of the answer.
/// The workflow's role declaration is the only place a role is named; there is
/// no separate role-to-graph table.
pub fn graph_file_for_role(role: &str) -> Option<String> {
    let (workflow, role_name) = role.split_once(':')?;
    if workflow.is_empty() || role_name.is_empty() {
        return None;
    }
    Some(format!("{workflow}/{role_name}.graph"))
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
    redact_log: crate::graph_runtime::LogRedactor,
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
            redact_log: crate::graph_runtime::default_log_redactor(),
        }
    }

    /// Replace how the tool bridge redacts the text it logs about a call.
    ///
    /// The bridge logs every call's arguments before any tool sees them, so the
    /// process that owns the secrets has to supply this rule: agentd passes its
    /// `redact_log_line`, which is also what `shell` and `service_start` use.
    /// The default only truncates.
    pub fn with_log_redactor(mut self, redact_log: crate::graph_runtime::LogRedactor) -> Self {
        self.redact_log = redact_log;
        self
    }

    pub async fn run(&self, request: AgentRunRequest) -> Result<RunResult, RunError> {
        // The graph future is `!Send` (it holds `Rc` and a Lua state). Awaiting
        // it directly keeps it on the caller's task: agentd runs its workers on
        // one current-thread runtime with `LocalSet`, so this never blocks a
        // thread and never migrates to another one. This is the crate's
        // execution contract; `README.md` points here instead of restating it.
        let graph_tools =
            crate::graph_runtime::tools_for_graph_with(&self.tools, Arc::clone(&self.redact_log));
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
