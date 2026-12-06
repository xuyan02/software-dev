//! Arche merge requests and the forms that drive them.

use serde::Deserialize;

/// The create body, used by the JSON API and by the console form alike.
///
/// The two used to be separate types with identical fields, serde attributes and
/// `into_command`, so every new field had to be added twice and one side could be missed
/// without the compiler noticing.
#[derive(Debug, Deserialize)]
pub struct CreateMergeRequestRequest {
    pub title: String,
    #[serde(default)]
    pub description: String,
    pub source_branch: String,
    pub target_branch: String,
}

impl CreateMergeRequestRequest {
    pub fn into_command(self) -> fornax_app::CreateArcheMergeRequest {
        fornax_app::CreateArcheMergeRequest {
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
pub struct MergeRequestCommentForm {
    pub body: String,
}
