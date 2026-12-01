//! Git merge-request use cases and persistence port.
//!
//! This module is intentionally separate from `arche_merge`. Git MRs
//! store source-repository branches and commits, anchored review threads and
//! check evidence. Arche arche MRs keep their own tables and comments.

use crate::{RepoError, ServiceError};
use async_trait::async_trait;
use foundry_domain::{
    GitMergeRequestCheckDAO, GitMergeRequestDAO, GitMergeRequestDetail, GitMergeRequestDiffDAO,
    GitMergeRequestRevisionDAO, GitMergeRequestStatus, GitReviewAnchor, GitReviewCommentDAO,
    GitReviewThread, GitReviewThreadDAO, GitReviewThreadStatus,
};
use std::collections::HashMap;
use std::sync::Arc;
use time::OffsetDateTime;
use uuid::Uuid;

#[async_trait]
pub trait GitMergeRequestRepository: Send + Sync {
    async fn insert(&self, merge_request: &GitMergeRequestDAO) -> Result<(), RepoError>;

    async fn get(
        &self,
        project_id: Uuid,
        id: Uuid,
    ) -> Result<Option<GitMergeRequestDAO>, RepoError>;

    async fn find_for_task(
        &self,
        project_id: Uuid,
        task_id: Uuid,
    ) -> Result<Option<GitMergeRequestDAO>, RepoError>;

    async fn list(&self, project_id: Uuid) -> Result<Vec<GitMergeRequestDAO>, RepoError>;

    /// Delete the merge request and its threads/checks/diff.
    async fn delete(&self, project_id: Uuid, id: Uuid) -> Result<bool, RepoError>;

    /// Append the next revision for a merge request.
    async fn append_revision(
        &self,
        project_id: Uuid,
        id: Uuid,
        base_commit: &str,
        head_commit: &str,
        patch: &str,
        now: OffsetDateTime,
    ) -> Result<GitMergeRequestRevisionDAO, RepoError>;

    async fn list_revisions(
        &self,
        project_id: Uuid,
        id: Uuid,
    ) -> Result<Vec<GitMergeRequestRevisionDAO>, RepoError>;

    async fn revision(
        &self,
        project_id: Uuid,
        id: Uuid,
        revision: u32,
    ) -> Result<Option<GitMergeRequestRevisionDAO>, RepoError>;

    /// Fill the patch of the revision whose head matches, if one exists.
    async fn set_revision_patch(
        &self,
        project_id: Uuid,
        id: Uuid,
        head_commit: &str,
        patch: &str,
    ) -> Result<bool, RepoError>;

    async fn update_head(
        &self,
        project_id: Uuid,
        id: Uuid,
        base_commit: &str,
        head_commit: &str,
        now: OffsetDateTime,
    ) -> Result<bool, RepoError>;

    /// Mark file/line threads anchored to older commits as outdated. General
    /// conversation threads stay open across head changes.
    async fn outdate_threads(
        &self,
        project_id: Uuid,
        id: Uuid,
        head_commit: &str,
    ) -> Result<u64, RepoError>;

    async fn save_approval(
        &self,
        project_id: Uuid,
        id: Uuid,
        approved_by: Uuid,
        now: OffsetDateTime,
    ) -> Result<bool, RepoError>;

    async fn save_merge_commit(
        &self,
        project_id: Uuid,
        id: Uuid,
        merge_commit: &str,
        now: OffsetDateTime,
    ) -> Result<bool, RepoError>;

    async fn insert_thread(
        &self,
        thread: &GitReviewThreadDAO,
        comment: &GitReviewCommentDAO,
    ) -> Result<(), RepoError>;

    async fn add_comment(&self, comment: &GitReviewCommentDAO) -> Result<bool, RepoError>;

    async fn threads(
        &self,
        project_id: Uuid,
        merge_request_id: Uuid,
    ) -> Result<Vec<GitReviewThreadDAO>, RepoError>;

    async fn comments(
        &self,
        project_id: Uuid,
        merge_request_id: Uuid,
    ) -> Result<Vec<GitReviewCommentDAO>, RepoError>;

    async fn thread(
        &self,
        project_id: Uuid,
        merge_request_id: Uuid,
        thread_id: Uuid,
    ) -> Result<Option<GitReviewThreadDAO>, RepoError>;

    async fn resolve_thread(
        &self,
        project_id: Uuid,
        merge_request_id: Uuid,
        thread_id: Uuid,
        resolved_by: Uuid,
        resolution: &str,
        now: OffsetDateTime,
    ) -> Result<bool, RepoError>;

    async fn insert_check(&self, check: &GitMergeRequestCheckDAO) -> Result<(), RepoError>;

    async fn checks(
        &self,
        project_id: Uuid,
        merge_request_id: Uuid,
    ) -> Result<Vec<GitMergeRequestCheckDAO>, RepoError>;

    async fn save_diff(&self, diff: &GitMergeRequestDiffDAO) -> Result<(), RepoError>;

    async fn latest_diff(
        &self,
        project_id: Uuid,
        merge_request_id: Uuid,
    ) -> Result<Option<GitMergeRequestDiffDAO>, RepoError>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliveryOutcome {
    pub merge_commit: String,
    pub url: Option<String>,
}

/// Delivers an approved Git MR to GitHub/GitLab or a plain Git remote.
#[async_trait]
pub trait GitDelivery: Send + Sync {
    async fn deliver(
        &self,
        repository: &str,
        merge_request: &GitMergeRequestDAO,
    ) -> Result<DeliveryOutcome, String>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateGitMergeRequest {
    pub task_id: Option<Uuid>,
    pub title: String,
    pub description: String,
    pub source_branch: String,
    pub target_branch: String,
    pub base_commit: String,
    pub head_commit: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddGitMergeRequestCheck {
    pub kind: String,
    pub command: String,
    pub exit_code: Option<i32>,
    pub summary: String,
    pub log: String,
    pub commit: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateGitReviewThread {
    pub author_kind: String,
    pub anchor: GitReviewAnchor,
    pub body: String,
    pub blocking: bool,
}

pub struct GitMergeRequestService {
    repository: Arc<dyn GitMergeRequestRepository>,
    delivery: Option<Arc<dyn GitDelivery>>,
}

impl GitMergeRequestService {
    pub fn new(repository: Arc<dyn GitMergeRequestRepository>) -> Self {
        Self {
            repository,
            delivery: None,
        }
    }

    pub fn with_delivery(
        repository: Arc<dyn GitMergeRequestRepository>,
        delivery: Arc<dyn GitDelivery>,
    ) -> Self {
        Self {
            repository,
            delivery: Some(delivery),
        }
    }

    pub async fn create(
        &self,
        project_id: Uuid,
        created_by: Uuid,
        command: CreateGitMergeRequest,
    ) -> Result<GitMergeRequestDAO, ServiceError> {
        let now = OffsetDateTime::now_utc();
        if let Some(task_id) = command.task_id {
            if let Some(existing) = self.repository.find_for_task(project_id, task_id).await? {
                if existing.status == GitMergeRequestStatus::Open {
                    if !self
                        .repository
                        .update_head(
                            project_id,
                            existing.id,
                            command.base_commit.trim(),
                            command.head_commit.trim(),
                            now,
                        )
                        .await?
                    {
                        return Err(ServiceError::not_found("git merge request", existing.id));
                    }
                    self.repository
                        .outdate_threads(project_id, existing.id, command.head_commit.trim())
                        .await?;
                    if existing.head_commit != command.head_commit.trim() {
                        let _ = self
                            .repository
                            .append_revision(
                                project_id,
                                existing.id,
                                command.base_commit.trim(),
                                command.head_commit.trim(),
                                "",
                                now,
                            )
                            .await;
                    }
                    return self.get(project_id, existing.id).await;
                }
            }
        }
        let merge_request = GitMergeRequestDAO {
            id: Uuid::now_v7(),
            project_id,
            task_id: command.task_id,
            title: command.title.trim().to_string(),
            description: command.description.trim().to_string(),
            source_branch: command.source_branch.trim().to_string(),
            target_branch: command.target_branch.trim().to_string(),
            base_commit: command.base_commit.trim().to_string(),
            head_commit: command.head_commit.trim().to_string(),
            status: GitMergeRequestStatus::Open,
            created_by,
            created_at: now,
            updated_at: now,
            approved_by: None,
            approved_at: None,
            merge_commit: None,
        };
        merge_request.validate().map_err(ServiceError::Validation)?;
        self.repository.insert(&merge_request).await?;
        let _ = self
            .repository
            .append_revision(
                project_id,
                merge_request.id,
                &merge_request.base_commit,
                &merge_request.head_commit,
                "",
                now,
            )
            .await;
        Ok(merge_request)
    }

    pub async fn revisions(
        &self,
        project_id: Uuid,
        id: Uuid,
    ) -> Result<Vec<GitMergeRequestRevisionDAO>, ServiceError> {
        Ok(self.repository.list_revisions(project_id, id).await?)
    }

    pub async fn revision(
        &self,
        project_id: Uuid,
        id: Uuid,
        revision: u32,
    ) -> Result<Option<GitMergeRequestRevisionDAO>, ServiceError> {
        Ok(self.repository.revision(project_id, id, revision).await?)
    }

    pub async fn get(
        &self,
        project_id: Uuid,
        id: Uuid,
    ) -> Result<GitMergeRequestDAO, ServiceError> {
        self.repository
            .get(project_id, id)
            .await?
            .ok_or_else(|| ServiceError::not_found("git merge request", id))
    }

    pub async fn find_for_task(
        &self,
        project_id: Uuid,
        task_id: Uuid,
    ) -> Result<Option<GitMergeRequestDAO>, ServiceError> {
        Ok(self.repository.find_for_task(project_id, task_id).await?)
    }

    pub async fn list(&self, project_id: Uuid) -> Result<Vec<GitMergeRequestDAO>, ServiceError> {
        Ok(self.repository.list(project_id).await?)
    }

    /// Delete a merge request and everything attached to it.
    pub async fn delete(&self, project_id: Uuid, id: Uuid) -> Result<(), ServiceError> {
        if !self.repository.delete(project_id, id).await? {
            return Err(ServiceError::not_found("git merge request", id));
        }
        Ok(())
    }

    /// Refresh the base/head commits after a rebase or new push. File/line
    /// threads anchored to the previous head become outdated; repository-level
    /// conversation stays open.
    pub async fn update_head(
        &self,
        project_id: Uuid,
        id: Uuid,
        base_commit: String,
        head_commit: String,
    ) -> Result<GitMergeRequestDAO, ServiceError> {
        let merge_request = self.get(project_id, id).await?;
        if merge_request.status != GitMergeRequestStatus::Open {
            return Err(ServiceError::Validation(
                "merge request is not open".to_string(),
            ));
        }
        let base_commit = base_commit.trim().to_string();
        let head_commit = head_commit.trim().to_string();
        if base_commit.is_empty() || head_commit.is_empty() {
            return Err(ServiceError::Validation(
                "base and head commits are required".to_string(),
            ));
        }
        if !self
            .repository
            .update_head(
                project_id,
                id,
                &base_commit,
                &head_commit,
                OffsetDateTime::now_utc(),
            )
            .await?
        {
            return Err(ServiceError::not_found("git merge request", id));
        }
        self.repository
            .outdate_threads(project_id, id, &head_commit)
            .await?;
        if merge_request.head_commit != head_commit {
            let _ = self
                .repository
                .append_revision(
                    project_id,
                    id,
                    &base_commit,
                    &head_commit,
                    "",
                    OffsetDateTime::now_utc(),
                )
                .await;
        }
        self.get(project_id, id).await
    }

    pub async fn approve(
        &self,
        project_id: Uuid,
        id: Uuid,
        approved_by: Uuid,
    ) -> Result<GitMergeRequestDAO, ServiceError> {
        let merge_request = self.get(project_id, id).await?;
        if merge_request.status != GitMergeRequestStatus::Open {
            return Err(ServiceError::Validation(
                "merge request is not open".to_string(),
            ));
        }
        let blocking_threads = self
            .repository
            .threads(project_id, id)
            .await?
            .into_iter()
            .filter(|thread| thread.status == GitReviewThreadStatus::Open && thread.blocking)
            .count();
        if blocking_threads > 0 {
            return Err(ServiceError::Validation(format!(
                "{blocking_threads} blocking review threads are still open"
            )));
        }
        let failed_checks = self
            .repository
            .checks(project_id, id)
            .await?
            .into_iter()
            .filter(|check| check.exit_code != Some(0))
            .count();
        if failed_checks > 0 {
            return Err(ServiceError::Validation(format!(
                "{failed_checks} checks have not passed"
            )));
        }
        if !self
            .repository
            .save_approval(project_id, id, approved_by, OffsetDateTime::now_utc())
            .await?
        {
            return Err(ServiceError::not_found("git merge request", id));
        }
        self.get(project_id, id).await
    }

    /// Record a deterministic Git merge. The actual `git merge` side effect is
    /// performed by the caller (code merger or Git gateway); this method
    /// updates the review artifact after the branch move succeeded.
    pub async fn merge(
        &self,
        project_id: Uuid,
        id: Uuid,
        _approved_by: Uuid,
        merge_commit: String,
    ) -> Result<GitMergeRequestDAO, ServiceError> {
        let merge_request = self.get(project_id, id).await?;
        if merge_request.status != GitMergeRequestStatus::Open {
            return Err(ServiceError::Validation(
                "merge request is not open".to_string(),
            ));
        }
        let merge_commit = merge_commit.trim().to_string();
        if merge_commit.is_empty() {
            return Err(ServiceError::Validation(
                "merge commit is required".to_string(),
            ));
        }
        if merge_request.approved_by.is_none() {
            return Err(ServiceError::Validation(
                "merge request must be approved before merging".to_string(),
            ));
        }
        let now = OffsetDateTime::now_utc();
        if !self
            .repository
            .save_merge_commit(project_id, id, &merge_commit, now)
            .await?
        {
            return Err(ServiceError::Validation(
                "merge request was already merged or closed".to_string(),
            ));
        }
        self.get(project_id, id).await
    }

    /// Deliver an approved MR to its upstream repository and record the merge.
    pub async fn deliver_merge(
        &self,
        project_id: Uuid,
        id: Uuid,
        repository: &str,
    ) -> Result<GitMergeRequestDAO, ServiceError> {
        let merge_request = self.get(project_id, id).await?;
        if merge_request.status != GitMergeRequestStatus::Open {
            return Err(ServiceError::Validation(
                "merge request is not open".to_string(),
            ));
        }
        if merge_request.approved_by.is_none() {
            return Err(ServiceError::Validation(
                "merge request must be approved before delivery".to_string(),
            ));
        }
        let blocking_threads = self
            .repository
            .threads(project_id, id)
            .await?
            .into_iter()
            .filter(|thread| thread.status == GitReviewThreadStatus::Open && thread.blocking)
            .count();
        if blocking_threads > 0 {
            return Err(ServiceError::Validation(format!(
                "{blocking_threads} blocking review threads are still open"
            )));
        }
        let failed_checks = self
            .repository
            .checks(project_id, id)
            .await?
            .into_iter()
            .filter(|check| check.exit_code != Some(0))
            .count();
        if failed_checks > 0 {
            return Err(ServiceError::Validation(format!(
                "{failed_checks} checks have not passed"
            )));
        }
        let delivery = self.delivery.as_ref().ok_or_else(|| {
            ServiceError::Validation("Git delivery is not configured".to_string())
        })?;
        let outcome = delivery
            .deliver(repository, &merge_request)
            .await
            .map_err(ServiceError::Validation)?;
        if !self
            .repository
            .save_merge_commit(
                project_id,
                id,
                &outcome.merge_commit,
                OffsetDateTime::now_utc(),
            )
            .await?
        {
            return Err(ServiceError::Validation(
                "merge request was already merged or closed".to_string(),
            ));
        }
        let _ = outcome.url;
        self.get(project_id, id).await
    }

    pub async fn detail(
        &self,
        project_id: Uuid,
        id: Uuid,
    ) -> Result<GitMergeRequestDetail, ServiceError> {
        let merge_request = self.get(project_id, id).await?;
        let threads = self.threads(project_id, id).await?;
        let checks = self.repository.checks(project_id, id).await?;
        let diff = self.repository.latest_diff(project_id, id).await?;
        Ok(GitMergeRequestDetail {
            merge_request: merge_request.view(),
            threads,
            checks,
            diff,
        })
    }

    pub async fn add_check(
        &self,
        project_id: Uuid,
        id: Uuid,
        command: AddGitMergeRequestCheck,
    ) -> Result<GitMergeRequestCheckDAO, ServiceError> {
        let merge_request = self.get(project_id, id).await?;
        if merge_request.status != GitMergeRequestStatus::Open {
            return Err(ServiceError::Validation(
                "merge request is not open".to_string(),
            ));
        }
        let kind = command.kind.trim().to_string();
        let run = command.command.trim().to_string();
        let commit = command.commit.trim().to_string();
        if kind.is_empty() || run.is_empty() || commit.is_empty() {
            return Err(ServiceError::Validation(
                "check kind, command and commit are required".to_string(),
            ));
        }
        let check = GitMergeRequestCheckDAO {
            id: Uuid::now_v7(),
            project_id,
            merge_request_id: id,
            kind,
            command: run,
            exit_code: command.exit_code,
            summary: command.summary.trim().to_string(),
            log: command.log,
            commit,
            created_at: OffsetDateTime::now_utc(),
        };
        self.repository.insert_check(&check).await?;
        Ok(check)
    }

    pub async fn set_diff(
        &self,
        project_id: Uuid,
        id: Uuid,
        base_commit: String,
        head_commit: String,
        patch: String,
    ) -> Result<GitMergeRequestDiffDAO, ServiceError> {
        let merge_request = self.get(project_id, id).await?;
        if merge_request.status != GitMergeRequestStatus::Open {
            return Err(ServiceError::Validation(
                "merge request is not open".to_string(),
            ));
        }
        if patch.trim().is_empty() {
            return Err(ServiceError::Validation(
                "diff patch is required".to_string(),
            ));
        }
        let base_commit = base_commit.trim().to_string();
        let head_commit = head_commit.trim().to_string();
        if base_commit.is_empty() || head_commit.is_empty() {
            return Err(ServiceError::Validation(
                "base and head commits are required".to_string(),
            ));
        }
        let diff = GitMergeRequestDiffDAO {
            id: Uuid::now_v7(),
            project_id,
            merge_request_id: id,
            base_commit,
            head_commit,
            patch,
            created_at: OffsetDateTime::now_utc(),
        };
        self.repository.save_diff(&diff).await?;
        if !self
            .repository
            .set_revision_patch(project_id, id, &diff.head_commit, &diff.patch)
            .await?
        {
            let _ = self
                .repository
                .append_revision(
                    project_id,
                    id,
                    &diff.base_commit,
                    &diff.head_commit,
                    &diff.patch,
                    diff.created_at,
                )
                .await;
        }
        Ok(diff)
    }

    pub async fn threads(
        &self,
        project_id: Uuid,
        id: Uuid,
    ) -> Result<Vec<GitReviewThread>, ServiceError> {
        self.get(project_id, id).await?;
        let threads = self.repository.threads(project_id, id).await?;
        let comments = self.repository.comments(project_id, id).await?;
        let mut by_thread: HashMap<Uuid, Vec<GitReviewCommentDAO>> = HashMap::new();
        for comment in comments {
            by_thread
                .entry(comment.thread_id)
                .or_default()
                .push(comment);
        }
        Ok(threads
            .into_iter()
            .map(|thread| GitReviewThread {
                comments: by_thread.remove(&thread.id).unwrap_or_default(),
                thread,
            })
            .collect())
    }

    pub async fn create_thread(
        &self,
        project_id: Uuid,
        id: Uuid,
        author_id: Uuid,
        command: CreateGitReviewThread,
    ) -> Result<GitReviewThread, ServiceError> {
        let merge_request = self.get(project_id, id).await?;
        if merge_request.status != GitMergeRequestStatus::Open {
            return Err(ServiceError::Validation(
                "merge request is not open".to_string(),
            ));
        }
        let body = command.body.trim().to_string();
        if body.is_empty() {
            return Err(ServiceError::Validation(
                "review comment body is required".to_string(),
            ));
        }
        let now = OffsetDateTime::now_utc();
        let thread = GitReviewThreadDAO {
            id: Uuid::now_v7(),
            project_id,
            merge_request_id: id,
            anchor_commit: merge_request.head_commit.clone(),
            anchor: command.anchor,
            status: GitReviewThreadStatus::Open,
            author_kind: command.author_kind,
            author_id,
            blocking: command.blocking,
            created_at: now,
            resolved_by: None,
            resolved_at: None,
            resolution: None,
        };
        thread.validate().map_err(ServiceError::Validation)?;
        let comment = GitReviewCommentDAO {
            id: Uuid::now_v7(),
            project_id,
            merge_request_id: id,
            thread_id: thread.id,
            author_kind: thread.author_kind.clone(),
            author_id,
            body,
            created_at: now,
        };
        comment.validate().map_err(ServiceError::Validation)?;
        self.repository.insert_thread(&thread, &comment).await?;
        Ok(GitReviewThread {
            thread,
            comments: vec![comment],
        })
    }

    pub async fn reply(
        &self,
        project_id: Uuid,
        id: Uuid,
        thread_id: Uuid,
        author_id: Uuid,
        author_kind: String,
        body: String,
    ) -> Result<GitReviewCommentDAO, ServiceError> {
        self.get(project_id, id).await?;
        let thread = self
            .repository
            .thread(project_id, id, thread_id)
            .await?
            .ok_or_else(|| ServiceError::not_found("review thread", thread_id))?;
        if thread.status != GitReviewThreadStatus::Open {
            return Err(ServiceError::Validation(
                "review thread is not open".to_string(),
            ));
        }
        let comment = GitReviewCommentDAO {
            id: Uuid::now_v7(),
            project_id,
            merge_request_id: id,
            thread_id,
            author_kind,
            author_id,
            body: body.trim().to_string(),
            created_at: OffsetDateTime::now_utc(),
        };
        comment.validate().map_err(ServiceError::Validation)?;
        if !self.repository.add_comment(&comment).await? {
            return Err(ServiceError::not_found("review thread", thread_id));
        }
        Ok(comment)
    }

    pub async fn resolve_thread(
        &self,
        project_id: Uuid,
        id: Uuid,
        thread_id: Uuid,
        resolved_by: Uuid,
        resolution: String,
    ) -> Result<GitReviewThreadDAO, ServiceError> {
        self.get(project_id, id).await?;
        let resolution = resolution.trim().to_string();
        if resolution.is_empty() {
            return Err(ServiceError::Validation(
                "resolution is required".to_string(),
            ));
        }
        if !self
            .repository
            .resolve_thread(
                project_id,
                id,
                thread_id,
                resolved_by,
                &resolution,
                OffsetDateTime::now_utc(),
            )
            .await?
        {
            return Err(ServiceError::not_found("review thread", thread_id));
        }
        self.repository
            .thread(project_id, id, thread_id)
            .await?
            .ok_or_else(|| ServiceError::not_found("review thread", thread_id))
    }
}
