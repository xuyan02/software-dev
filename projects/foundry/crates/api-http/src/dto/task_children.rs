//! Spawning children and repository branches.

use serde::Deserialize;
// ---------------------------------------------------------------------------
// Task children
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct SpawnChildTaskRequest {
    pub workflow: String,
    pub title: String,
    pub description: String,
    #[serde(default)]
    pub input: serde_json::Value,
    /// Indices of earlier tasks in this batch that must complete first.
    #[serde(default)]
    pub depends_on: Vec<usize>,
}

#[derive(Debug, Deserialize, Default)]
pub struct SpawnChildTasksRequest {
    #[serde(default)]
    pub tasks: Vec<SpawnChildTaskRequest>,
    #[serde(default)]
    pub sequential: bool,
}

#[derive(Debug, Deserialize)]
pub struct DeleteArcheBranchRequest {
    pub branch: String,
}

#[derive(Debug, Deserialize)]
pub struct FollowUpTaskRequest {
    pub issue_id: uuid::Uuid,
    pub workflow: String,
    pub title: String,
    pub description: String,
    #[serde(default)]
    pub input: serde_json::Value,
}

// ---------------------------------------------------------------------------
// Task links
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct AddTaskLinkRequest {
    pub kind: String,
    #[serde(default)]
    pub target_id: Option<uuid::Uuid>,
    #[serde(default)]
    pub url: Option<String>,
    pub title: String,
    pub relation: String,
    /// Make this Issue link the current handling task.
    #[serde(default)]
    pub active: bool,
    #[serde(default)]
    pub metadata: serde_json::Value,
}
