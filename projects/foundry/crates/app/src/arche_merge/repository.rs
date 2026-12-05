//! Where merge requests and their review tasks are stored.

use crate::RepoError;
use async_trait::async_trait;
use foundry_domain::{ArcheMergeRequestDAO, DomainEvent, TaskActorDAO, TaskDAO};
use time::OffsetDateTime;
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct MergeRequestHead {
    pub source_branch: String,
    pub target_branch: String,
    pub source_commit: String,
    pub target_commit: String,
}

#[async_trait]
pub trait MergeRequestRepository: Send + Sync {
    async fn insert_with_task(
        &self,
        merge_request: &ArcheMergeRequestDAO,
        task: &TaskDAO,
        actors: &[TaskActorDAO],
        events: &[DomainEvent],
    ) -> Result<(), RepoError>;

    async fn insert(&self, merge_request: &ArcheMergeRequestDAO) -> Result<(), RepoError>;

    async fn find_for_task(
        &self,
        project_id: Uuid,
        task_id: Uuid,
    ) -> Result<Option<ArcheMergeRequestDAO>, RepoError>;

    async fn update_commits(
        &self,
        project_id: Uuid,
        id: Uuid,
        head: &MergeRequestHead,
        now: OffsetDateTime,
    ) -> Result<bool, RepoError>;

    async fn get(
        &self,
        project_id: Uuid,
        id: Uuid,
    ) -> Result<Option<ArcheMergeRequestDAO>, RepoError>;

    /// The newest `limit` requests of one project.
    ///
    /// The console page, the JSON listing and the create-time reuse scan all read this, and a
    /// project's requests only accumulate, so the bound belongs to the query: reading every
    /// row made each of those requests cost the project's whole history.
    async fn list(
        &self,
        project_id: Uuid,
        limit: usize,
    ) -> Result<Vec<ArcheMergeRequestDAO>, RepoError>;

    /// Requests for one pair of branches that have not been merged yet, newest first.
    ///
    /// `create` reuses a request that is still open for the same two branches instead of
    /// opening a second one. It used to find that request by reading the project's whole
    /// request list and asking `is_open` for each candidate, so every create cost the
    /// project's history; the branch pair and "not merged" are conditions of the query.
    /// `limit` bounds the candidates whose review task still has to be read.
    async fn open_for_branches(
        &self,
        project_id: Uuid,
        source_branch: &str,
        target_branch: &str,
        limit: usize,
    ) -> Result<Vec<ArcheMergeRequestDAO>, RepoError>;

    async fn save_merge_commit(
        &self,
        project_id: Uuid,
        id: Uuid,
        merge_commit: &str,
        now: OffsetDateTime,
    ) -> Result<bool, RepoError>;

    async fn save_approval(
        &self,
        project_id: Uuid,
        id: Uuid,
        content_digest: &str,
        source_commit: &str,
        approved_by: Uuid,
        now: OffsetDateTime,
    ) -> Result<bool, RepoError>;
}
