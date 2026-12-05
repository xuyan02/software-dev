//! Arche merge requests and the forms that drive them.

use serde::Deserialize;
// ---------------------------------------------------------------------------
// Arche merge requests
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct CreateMergeRequestRequest {
    pub title: String,
    #[serde(default)]
    pub description: String,
    pub source_branch: String,
    pub target_branch: String,
}

impl CreateMergeRequestRequest {
    pub fn into_command(self) -> foundry_app::CreateArcheMergeRequest {
        foundry_app::CreateArcheMergeRequest {
            title: self.title,
            description: self.description,
            source_branch: self.source_branch,
            target_branch: self.target_branch,
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct CreateMergeRequestForm {
    pub title: String,
    #[serde(default)]
    pub description: String,
    pub source_branch: String,
    pub target_branch: String,
}

impl CreateMergeRequestForm {
    pub fn into_command(self) -> foundry_app::CreateArcheMergeRequest {
        foundry_app::CreateArcheMergeRequest {
            title: self.title,
            description: self.description,
            source_branch: self.source_branch,
            target_branch: self.target_branch,
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct MergeRequestOperationForm {
    pub operation: String,
    #[serde(default)]
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct TaskOperationForm {
    pub operation: String,
    #[serde(default)]
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct MergeRequestCommentForm {
    pub body: String,
}

#[derive(Debug, Deserialize)]
pub struct BindTaskActorRequest {
    pub role: String,
    pub account_id: uuid::Uuid,
}
