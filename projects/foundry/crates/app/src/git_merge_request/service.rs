//! The Git merge-request use cases.
//!
//! Everything a caller may change about a review request goes through here: creating and
//! refreshing it, approving, merging or delivering it, and the review threads, checks and
//! diff that are its evidence. The rules that guard those writes live next to the writes
//! (see `ensure_mergeable` for the merge gate) rather than in the HTTP handlers, so every
//! entry point - the HTTP API, the agent tool, the web form - is gated the same way.

use super::ports::{
    AddGitMergeRequestCheck, CreateGitMergeRequest, CreateGitReviewThread, GitDelivery,
    GitMergeRequestRepository,
};
use crate::ServiceError;
use foundry_domain::{
    GitMergeRequestCheckDAO, GitMergeRequestDAO, GitMergeRequestDetail, GitMergeRequestDiffDAO,
    GitMergeRequestStatus, GitReviewCommentDAO, GitReviewThread, GitReviewThreadDAO,
    GitReviewThreadStatus,
};
use std::collections::HashMap;
use std::sync::Arc;
use time::OffsetDateTime;
use uuid::Uuid;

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
        // The request is built and validated before either branch runs. The "this task
        // already has an open merge request" branch used to write `command.base_commit` and
        // `command.head_commit` into the stored row without the validation the insert branch
        // applies, so an empty value (a failed `git rev-parse` spliced into the template, a
        // field the model left out) turned a reviewed request into `base_commit = head_commit
        // = ""`: review threads could no longer be anchored (`create_thread` copies
        // `head_commit` as `anchor_commit`, and the domain rejects an empty anchor) and the
        // approval the old head carried was dropped.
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
            merged_by: None,
            merged_at: None,
            delivery_url: None,
        };
        merge_request.validate().map_err(ServiceError::Validation)?;
        if let Some(task_id) = merge_request.task_id
            && let Some(existing) = self
                .repository
                .find_open_for_task(project_id, task_id)
                .await?
        {
            // The open merge request of this task is the one this delivery belongs to, so
            // it takes this request's metadata and head and the approval it no longer
            // covers is cleared, in the same statement, in both adapters. Keeping the old
            // title/branches here made the record disagree with the head it names.
            let head_commit = merge_request.head_commit.clone();
            let refreshed = GitMergeRequestDAO {
                id: existing.id,
                created_by: existing.created_by,
                created_at: existing.created_at,
                ..merge_request
            };
            if !self.repository.update_open_request(&refreshed, now).await? {
                return Err(ServiceError::not_found("git merge request", existing.id));
            }
            self.repository
                .outdate_threads(project_id, existing.id, &head_commit)
                .await?;
            return self.get(project_id, existing.id).await;
        }
        self.repository.insert(&merge_request).await?;
        Ok(merge_request)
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

    /// The open merge request of a task. This is what a reviewer asks for first: it names the
    /// request a review round is about without reading the project's whole history.
    pub async fn find_open_for_task(
        &self,
        project_id: Uuid,
        task_id: Uuid,
    ) -> Result<Option<GitMergeRequestDAO>, ServiceError> {
        Ok(self
            .repository
            .find_open_for_task(project_id, task_id)
            .await?)
    }

    pub async fn list(&self, project_id: Uuid) -> Result<Vec<GitMergeRequestDAO>, ServiceError> {
        Ok(self.repository.list(project_id).await?)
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
        self.ensure_open(&merge_request)?;
        let base_commit = base_commit.trim().to_string();
        let head_commit = head_commit.trim().to_string();
        if base_commit.is_empty() || head_commit.is_empty() {
            return Err(ServiceError::Validation(
                "base and head commits are required".to_string(),
            ));
        }
        let updated = GitMergeRequestDAO {
            base_commit,
            head_commit: head_commit.clone(),
            ..merge_request
        };
        if !self
            .repository
            .update_open_request(&updated, OffsetDateTime::now_utc())
            .await?
        {
            return Err(ServiceError::not_found("git merge request", id));
        }
        self.repository
            .outdate_threads(project_id, id, &head_commit)
            .await?;
        if updated.head_commit != updated.base_commit {
            self.repository
                .append_revision(
                    project_id,
                    id,
                    &updated.base_commit,
                    &updated.head_commit,
                    "",
                    OffsetDateTime::now_utc(),
                )
                .await?;
        }
        self.get(project_id, id).await
    }

    /// Approve the current head. Approval is refused while any blocking thread is open or a
    /// check recorded for this head has not passed.
    pub async fn approve(
        &self,
        project_id: Uuid,
        id: Uuid,
        approved_by: Uuid,
    ) -> Result<GitMergeRequestDAO, ServiceError> {
        let merge_request = self.get(project_id, id).await?;
        self.ensure_open(&merge_request)?;
        self.ensure_review_evidence(project_id, &merge_request)
            .await?;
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
        merged_by: Uuid,
        merge_commit: String,
    ) -> Result<GitMergeRequestDAO, ServiceError> {
        let merge_request = self.get(project_id, id).await?;
        self.ensure_mergeable(project_id, &merge_request).await?;
        let merge_commit = merge_commit.trim().to_string();
        if merge_commit.is_empty() {
            return Err(ServiceError::Validation(
                "merge commit is required".to_string(),
            ));
        }
        self.save_merge(project_id, id, &merge_commit, merged_by)
            .await
    }

    /// Deliver an approved MR to its upstream repository and record the merge.
    pub async fn deliver_merge(
        &self,
        project_id: Uuid,
        id: Uuid,
        merged_by: Uuid,
        repository: &str,
    ) -> Result<GitMergeRequestDAO, ServiceError> {
        let merge_request = self.get(project_id, id).await?;
        self.ensure_mergeable(project_id, &merge_request).await?;
        let delivery = self.delivery.as_ref().ok_or_else(|| {
            ServiceError::Validation("Git delivery is not configured".to_string())
        })?;
        let outcome = delivery
            .deliver(repository, &merge_request, merged_by)
            .await
            .map_err(ServiceError::Validation)?;
        // The delivery reference is written before the status moves. `save_merge_commit` is
        // what makes the request `merged`, and a `save_delivery_url` that failed afterwards
        // could never be retried: the request is no longer open, and the URL only exists in
        // this `DeliveryOutcome` (the caller answered `500`, but the merge had happened and
        // the GitHub PR / GitLab MR number was lost). Writing it first keeps a failure
        // recoverable: the request stays open and `deliver_merge` can be called again.
        if let Some(url) = outcome.url.as_deref() {
            self.repository
                .save_delivery_url(project_id, id, url)
                .await?;
        }
        self.save_merge(project_id, id, &outcome.merge_commit, merged_by)
            .await
    }

    async fn save_merge(
        &self,
        project_id: Uuid,
        id: Uuid,
        merge_commit: &str,
        merged_by: Uuid,
    ) -> Result<GitMergeRequestDAO, ServiceError> {
        if !self
            .repository
            .save_merge_commit(
                project_id,
                id,
                merge_commit,
                merged_by,
                OffsetDateTime::now_utc(),
            )
            .await?
        {
            return Err(ServiceError::Validation(
                "merge request was already merged".to_string(),
            ));
        }
        // The revision history exists for review; once merged it has no reader
        // and no retention path.
        if let Err(error) = self.repository.clear_revision_history(project_id, id).await {
            tracing::warn!(merge_request_id = %id, %error, "cannot clear revision history after merge");
        }
        self.get(project_id, id).await
    }

    /// The one merge gate.
    ///
    /// `merge` and `deliver_merge` both answer "may this request land?", and they used to
    /// answer it differently: `deliver_merge` counted blocking threads and failing checks,
    /// `merge` only looked at `approved_by`. Approval is not the end of the evidence - a
    /// reviewer can open a blocking thread and anyone can record a failing check while the
    /// request is still open (`create_thread` and `add_check` only require an open request),
    /// so the merge-commit path could land a branch with evidence against it. One function
    /// answers for both paths now.
    async fn ensure_mergeable(
        &self,
        project_id: Uuid,
        merge_request: &GitMergeRequestDAO,
    ) -> Result<(), ServiceError> {
        self.ensure_open(merge_request)?;
        if merge_request.approved_by.is_none() {
            return Err(ServiceError::Validation(
                "merge request must be approved before merging".to_string(),
            ));
        }
        self.ensure_review_evidence(project_id, merge_request).await
    }

    fn ensure_open(&self, merge_request: &GitMergeRequestDAO) -> Result<(), ServiceError> {
        if merge_request.status != GitMergeRequestStatus::Open {
            return Err(ServiceError::Validation(
                "merge request is not open".to_string(),
            ));
        }
        Ok(())
    }

    /// No blocking thread is open and every kind of check at the current head passed.
    async fn ensure_review_evidence(
        &self,
        project_id: Uuid,
        merge_request: &GitMergeRequestDAO,
    ) -> Result<(), ServiceError> {
        let blocking_threads = self
            .repository
            .threads(project_id, merge_request.id)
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
            .failing_checks_at_head(project_id, merge_request)
            .await?;
        if failed_checks > 0 {
            return Err(ServiceError::Validation(format!(
                "{failed_checks} checks have not passed"
            )));
        }
        Ok(())
    }

    pub async fn detail(
        &self,
        project_id: Uuid,
        id: Uuid,
    ) -> Result<GitMergeRequestDetail, ServiceError> {
        let merge_request = self.get(project_id, id).await?;
        let threads = self.threads(project_id, id).await?;
        // The evidence of the current head, not of every head the request ever had: the page
        // shows what a reviewer is being asked to approve, and the old runs are neither
        // consumed nor bounded.
        let checks = self
            .repository
            .checks_at_commit(project_id, id, &merge_request.head_commit)
            .await?;
        let diff = self.repository.latest_diff(project_id, id).await?;
        Ok(GitMergeRequestDetail {
            merge_request: merge_request.into_view(),
            threads,
            checks,
            diff,
        })
    }

    /// Check evidence that counts against the current head: the newest check of each kind
    /// recorded for `merge_request.head_commit`. Counting every check ever recorded made a
    /// single failure permanent - a fix pushes a new commit and records a passing check of the
    /// same kind, but the old failure stayed in the list, so `approve` kept answering "1
    /// checks have not passed" and the branch could never be merged.
    /// `GitMergeRequestCheckDAO.commit` exists precisely so this gate can tell which head a
    /// check belongs to.
    async fn failing_checks_at_head(
        &self,
        project_id: Uuid,
        merge_request: &GitMergeRequestDAO,
    ) -> Result<usize, ServiceError> {
        let checks = self
            .repository
            .checks_at_commit(project_id, merge_request.id, &merge_request.head_commit)
            .await?;
        let mut latest: HashMap<String, GitMergeRequestCheckDAO> = HashMap::new();
        for check in checks {
            match latest.get(&check.kind) {
                Some(current) if current.created_at >= check.created_at => {}
                _ => {
                    latest.insert(check.kind.clone(), check);
                }
            }
        }
        Ok(latest
            .values()
            .filter(|check| check.exit_code != Some(0))
            .count())
    }

    pub async fn add_check(
        &self,
        project_id: Uuid,
        id: Uuid,
        command: AddGitMergeRequestCheck,
    ) -> Result<GitMergeRequestCheckDAO, ServiceError> {
        let merge_request = self.get(project_id, id).await?;
        self.ensure_open(&merge_request)?;
        let check = GitMergeRequestCheckDAO {
            id: Uuid::now_v7(),
            project_id,
            merge_request_id: id,
            kind: command.kind.trim().to_string(),
            command: command.command.trim().to_string(),
            exit_code: command.exit_code,
            summary: command.summary.trim().to_string(),
            log: command.log,
            commit: command.commit.trim().to_string(),
            created_at: OffsetDateTime::now_utc(),
        };
        // The check is evidence about a commit; the domain bounds each field (the log is a
        // whole CI output) so one run cannot store an unbounded blob against the request.
        check.validate().map_err(ServiceError::Validation)?;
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
        self.ensure_open(&merge_request)?;
        let diff = GitMergeRequestDiffDAO {
            id: Uuid::now_v7(),
            project_id,
            merge_request_id: id,
            base_commit: base_commit.trim().to_string(),
            head_commit: head_commit.trim().to_string(),
            patch,
            created_at: OffsetDateTime::now_utc(),
        };
        diff.validate().map_err(ServiceError::Validation)?;
        // Replaces the diff of the previous head: the table holds the review object, and
        // every reader (`latest_diff`, `detail`) asks for the current one.
        self.repository.save_diff(&diff).await?;
        self.repository
            .set_revision_patch(project_id, id, &diff.head_commit, &diff.patch)
            .await?;
        Ok(diff)
    }

    /// Every recorded head of this merge request, oldest first.
    pub async fn revisions(
        &self,
        project_id: Uuid,
        id: Uuid,
    ) -> Result<Vec<foundry_domain::GitMergeRequestRevisionDAO>, ServiceError> {
        self.get(project_id, id).await?;
        Ok(self.repository.list_revisions(project_id, id).await?)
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
        self.ensure_open(&merge_request)?;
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
            body: command.body.trim().to_string(),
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
        // A resolution is evidence text like a comment body, and the domain bounds it; this
        // write builds no DAO, so the bound is checked here.
        if resolution.len() > foundry_domain::MAX_REVIEW_RESOLUTION {
            return Err(ServiceError::Validation(format!(
                "resolution is {} bytes, the limit is {}",
                resolution.len(),
                foundry_domain::MAX_REVIEW_RESOLUTION
            )));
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
