//! Arche merge requests.
//!
//! The merge request is a thin record over branch refs. Its review is an
//! ordinary Task: creating a request creates a `arche_merge` Task and
//! binds one human reviewer. Approval, rejection, close and merge are all Task
//! operations; the request itself stores only branch and merge metadata.

mod gateway;
mod repository;
mod service;

pub use gateway::{ArcheGateway, ArcheGatewayError, UnavailableArcheGateway};
pub use repository::{MergeRequestHead, MergeRequestRepository};
pub use service::MergeRequestService;

/// The workflow every merge-request review task runs.
pub const MERGE_REQUEST_WORKFLOW: &str = "arche_merge";

#[derive(Debug, Clone)]
pub struct CreateArcheMergeRequest {
    pub title: String,
    pub description: String,
    pub source_branch: String,
    pub target_branch: String,
}

#[cfg(test)]
mod tests {
    use foundry_domain::ProjectRole;
    use uuid::Uuid;

    #[test]
    fn prefers_a_reviewer_other_than_the_creator() {
        let roles = [
            (ProjectRole::Owner, Uuid::now_v7()),
            (ProjectRole::Maintainer, Uuid::now_v7()),
        ];
        let creator = roles[0].1;
        let selected = roles
            .iter()
            .find(|(_, id)| *id != creator)
            .map(|(_, id)| *id)
            .expect("another reviewer");
        assert_ne!(selected, creator);
    }
}
