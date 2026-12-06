//! Task queries and task commands.

use foundry_app::TaskFilter;
use foundry_domain::{RoleKey, StageKey, TaskDispatchState, TaskState};
use serde::Deserialize;

// ---------------------------------------------------------------------------
// Tasks
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize, Default)]
pub struct TaskListQuery {
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub dispatch_state: Option<String>,
    #[serde(default)]
    pub stage: Option<String>,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub active_actor: Option<uuid::Uuid>,
    #[serde(default)]
    pub parent_id: Option<uuid::Uuid>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub limit: Option<i64>,
}

/// The most rows one task list request may ask for.
///
/// `limit` used to be passed to `sql ... limit $10` as it arrived: `-1` was a backend
/// error answered as a 500, and a large value made one request read the whole table (and
/// build a view per row in `TaskService::list`). Every other page in this API clamps
/// (`PageQuery::page`); this is the same bound for the task list.
pub const TASK_LIST_MAX_LIMIT: i64 = 1000;

impl TaskListQuery {
    pub fn into_filter(self) -> Result<TaskFilter, String> {
        let parse = |value: Option<&str>| -> Result<Option<TaskState>, String> {
            value.map(str::parse).transpose()
        };
        let (state, unfinished) = match self.state.as_deref() {
            Some("unfinished") => (None, true),
            None | Some("") | Some("all") => (None, false),
            value => (parse(value)?, false),
        };
        let dispatch_state = self
            .dispatch_state
            .as_deref()
            .map(str::parse::<TaskDispatchState>)
            .transpose()?;
        Ok(TaskFilter {
            state,
            unfinished,
            dispatch_state,
            stage: self.stage.map(StageKey::new),
            role: self.role.map(RoleKey::new),
            active_actor: self.active_actor,
            parent_id: self.parent_id,
            workflow: None,
            text: self.text,
            limit: self.limit.map(|limit| limit.clamp(1, TASK_LIST_MAX_LIMIT)),
        })
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct PageQuery {
    #[serde(default)]
    pub limit: Option<i64>,
    #[serde(default)]
    pub offset: Option<i64>,
}

impl PageQuery {
    pub fn page(&self, default: i64) -> (i64, i64) {
        (
            self.limit.unwrap_or(default).clamp(1, 200),
            self.offset.unwrap_or(0).max(0),
        )
    }
}

#[derive(Debug, Deserialize)]
pub struct TaskOperationRequest {
    pub operation: String,
    pub idempotency_key: String,
}

#[derive(Debug, Deserialize)]
pub struct TaskCommentRequest {
    pub body: String,
}
