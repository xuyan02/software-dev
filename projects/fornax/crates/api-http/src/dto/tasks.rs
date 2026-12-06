//! Task queries and task commands.

use fornax_app::TaskFilter;
use fornax_domain::{RoleKey, StageKey, TaskDispatchState, TaskState};
use serde::Deserialize;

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
/// build a view per row in `TaskService::list`).
///
/// This is deliberately larger than `PAGE_MAX_LIMIT`: the console task tree asks for a whole
/// project's task list in one request, whereas comment/history pages are paged at 200.
pub const TASK_LIST_MAX_LIMIT: i64 = 1000;

/// The most rows one `PageQuery` page may ask for.
///
/// Smaller than `TASK_LIST_MAX_LIMIT` on purpose: task lists are rendered as a tree in one go,
/// while comment and history pages are paged.
pub const PAGE_MAX_LIMIT: i64 = 200;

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
            self.limit.unwrap_or(default).clamp(1, PAGE_MAX_LIMIT),
            self.offset.unwrap_or(0).max(0),
        )
    }
}

/// Console form for a stage-qualified task operation (`operation` may be `plan:done`).
#[derive(Debug, Deserialize)]
pub struct TaskOperationForm {
    pub operation: String,
    #[serde(default)]
    pub idempotency_key: Option<String>,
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

/// Bind an account to a task role; the task comes from the path.
#[derive(Debug, Deserialize)]
pub struct BindTaskActorRequest {
    pub role: String,
    pub account_id: uuid::Uuid,
}
