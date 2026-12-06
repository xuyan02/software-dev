//! Active and historical associations between a Task and the work it handles.
//!
//! An Issue or a code comment does not belong to a Task: the relation rows are
//! the only ownership. A row with `released_at: None` is the task currently
//! handling the object; releasing stamps the time and keeps the row as
//! history so the object can be picked up by another task.

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueTaskRelation {
    pub id: Uuid,
    pub issue_id: Uuid,
    pub task_id: Uuid,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub released_at: Option<OffsetDateTime>,
}

impl IssueTaskRelation {
    pub fn is_active(&self) -> bool {
        self.released_at.is_none()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodeCommentTaskRelation {
    pub id: Uuid,
    pub comment_id: Uuid,
    pub task_id: Uuid,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub released_at: Option<OffsetDateTime>,
}

impl CodeCommentTaskRelation {
    pub fn is_active(&self) -> bool {
        self.released_at.is_none()
    }
}
