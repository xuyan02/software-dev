//! The persistence port and the commands the use cases take.
//!
//! The port groups four kinds of review data - request metadata, review threads,
//! check evidence and the diff snapshot - because one use case (`detail`) reads
//! all four and the adapters implement them together. Splitting the port per
//! consumer would mean four traits implemented by the same two adapters with no
//! caller that depends on less than the whole, so the split here is by use case
//! (this file: what is stored and what a caller may ask for) and by behaviour
//! (`service.rs`: what is allowed and when).

use crate::RepoError;
use async_trait::async_trait;
use foundry_domain::{
    GitMergeRequestCheckDAO, GitMergeRequestDAO, GitMergeRequestDiffDAO,
    GitMergeRequestRevisionDAO, GitReviewAnchor, GitReviewCommentDAO, GitReviewThreadDAO,
};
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

    /// The open merge request of one task, if it has one.
    ///
    /// "Open" is part of the query, not something the caller filters afterwards: the partial
    /// unique index `git_merge_requests (project_id, task_id) where task_id is not null and
    /// status = 'open'` is the one enforcement of "a task has at most one open merge
    /// request", and a query that named any status could neither use it nor state the
    /// invariant it relies on. A task may have older merged requests; they are not this
    /// answer.
    async fn find_open_for_task(
        &self,
        project_id: Uuid,
        task_id: Uuid,
    ) -> Result<Option<GitMergeRequestDAO>, RepoError>;

    async fn list(&self, project_id: Uuid) -> Result<Vec<GitMergeRequestDAO>, RepoError>;

    /// Write the metadata and the commits of an open merge request.
    ///
    /// `create` answers "this task already has an open merge request" by refreshing it,
    /// and the caller sends the whole request every time (title, description, both branch
    /// names, both commits). Writing only the commits kept the old title and branch names
    /// while the head moved: delivery pushes the new head and then uses the *stored*
    /// `target_branch` as the pull request base, so a corrected target branch was ignored
    /// and the stored branch no longer contained the stored head.
    ///
    /// Moving the head clears the approval of the previous head in the same statement: the
    /// approval names the commit it reviewed, and a new head has not been reviewed.
    async fn update_open_request(
        &self,
        request: &GitMergeRequestDAO,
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

    /// Move the request to `merged`, naming the commit it landed as and the account that
    /// executed the merge. The merger is recorded because it is the only actor of the
    /// subsystem with no other trace: the approver is in `approved_by`, and a merge without
    /// `merged_by` cannot answer who moved the branch.
    async fn save_merge_commit(
        &self,
        project_id: Uuid,
        id: Uuid,
        merge_commit: &str,
        merged_by: Uuid,
        now: OffsetDateTime,
    ) -> Result<bool, RepoError>;

    /// Record the upstream review URL Git delivery created for this request.
    async fn save_delivery_url(
        &self,
        project_id: Uuid,
        id: Uuid,
        url: &str,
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

    /// The checks recorded for one commit, newest last.
    ///
    /// The gate and the detail page only ever ask about `head_commit`, so the commit is part
    /// of the query. Reading every check of the request and filtering in memory made both
    /// cost grow with the whole history of the request - each run of each kind, with its
    /// whole `log` - while the answer only needs the runs of the current head.
    async fn checks_at_commit(
        &self,
        project_id: Uuid,
        merge_request_id: Uuid,
        commit: &str,
    ) -> Result<Vec<GitMergeRequestCheckDAO>, RepoError>;

    /// Replace the stored diff of the request.
    ///
    /// The table holds the diff of the current head, which is the only one any reader asks
    /// for (`latest_diff`). Appending a whole patch per head left a row per review round in
    /// the database with no reader and no retention path.
    async fn save_diff(&self, diff: &GitMergeRequestDiffDAO) -> Result<(), RepoError>;

    async fn latest_diff(
        &self,
        project_id: Uuid,
        merge_request_id: Uuid,
    ) -> Result<Option<GitMergeRequestDiffDAO>, RepoError>;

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

    /// Drop the merge request's revision history after it is merged.
    async fn clear_revision_history(&self, project_id: Uuid, id: Uuid) -> Result<(), RepoError>;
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
        actor_id: Uuid,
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
