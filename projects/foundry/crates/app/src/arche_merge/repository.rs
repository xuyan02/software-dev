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

    async fn list(&self, project_id: Uuid) -> Result<Vec<ArcheMergeRequestDAO>, RepoError>;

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
