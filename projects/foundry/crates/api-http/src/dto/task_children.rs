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
