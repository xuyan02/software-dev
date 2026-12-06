//! In-memory persistence for Git merge requests.
//!
//! Lock order: `projects` -> `tasks` -> `git_merge_requests` -> `git_review_threads` ->
//! `git_review_comments`, with the checks and the diff of a request taken after the request
//! they belong to (`git_merge_requests` -> `git_merge_request_checks` in `insert_check`,
//! `git_merge_requests` -> `git_merge_request_diffs` in `save_diff`).
//! `ProjectRepository::delete` takes the same locks and clears the same rows in that order.
//! Each write re-checks the parent rows it names before it stores anything: `insert` the
//! project and the task, `insert_thread` the project and the merge request, `insert_check` and
//! `save_diff` the project and the merge request. A parent row that is not there is
//! `RepoError::NotFound`, the way the foreign key in `0072_git_merge_requests.sql` refuses it.
//! Every write here follows it, so two of them cannot wait for each other's locks:
//! `insert_thread` stores the thread under `git_review_threads` and only then the comment
//! under `git_review_comments`, and `add_comment` takes that same pair in the same order.
//!
//! `0072_git_merge_requests.sql` also has `check (author_kind in ('human', 'agent',
//! 'system'))` on both review tables: a thread or a comment of any other kind is
//! `RepoError::Invalid`, the crate's error for a value the schema's `check` refuses (`lib.rs`),
//! and neither row of `insert_thread` is stored. The write whose trait answers `bool`
//! (`add_comment`) still answers `Ok(false)` first for a thread that is gone or not open: that
//! is the read-then-write order of the Postgres adapter, which never reaches the insert.

use crate::InMemoryStore;
use async_trait::async_trait;
use foundry_app::{GitMergeRequestRepository, RepoError};
use foundry_domain::{
    GitMergeRequestCheckDAO, GitMergeRequestDAO, GitMergeRequestDiffDAO,
    GitMergeRequestRevisionDAO, GitMergeRequestStatus, GitReviewCommentDAO, GitReviewThreadDAO,
    GitReviewThreadStatus,
};
use time::OffsetDateTime;
use uuid::Uuid;

#[async_trait]
impl GitMergeRequestRepository for InMemoryStore {
    async fn insert(&self, merge_request: &GitMergeRequestDAO) -> Result<(), RepoError> {
        // The rows this one points at are re-checked under the same critical section that
        // stores it, in the `projects` -> `tasks` -> `git_merge_requests` order
        // `ProjectRepository::delete` takes the same locks in. Postgres makes them foreign
        // keys (`migrations/0072_git_merge_requests.sql`: `project_id ... references projects
        // (id) on delete cascade`, `task_id ... references tasks (id)`), so a delete landing
        // between the service's checks and this write is an error there and stores nothing;
        // written without the check, the request stayed under a project row that no longer
        // existed and no query could reach it again (`list`/`get`/`find_for_task` all filter
        // by `project_id`, and `delete` had already run).
        let projects = self.projects.read().expect("lock poisoned");
        if !projects.contains_key(&merge_request.project_id) {
            return Err(RepoError::NotFound);
        }
        if let Some(task_id) = merge_request.task_id
            && !self.tasks.read().expect("lock poisoned").contains(task_id)
        {
            return Err(RepoError::NotFound);
        }
        let mut requests = self.git_merge_requests.write().expect("lock poisoned");
        if requests.contains_key(&merge_request.id) {
            return Err(RepoError::Duplicate(format!(
                "git merge request {}",
                merge_request.id
            )));
        }
        if let Some(task_id) = merge_request.task_id {
            let duplicate = requests.values().any(|existing| {
                existing.project_id == merge_request.project_id
                    && existing.task_id == Some(task_id)
                    && existing.status == GitMergeRequestStatus::Open
            });
            if duplicate {
                return Err(RepoError::Duplicate(format!(
                    "open git merge request for task {task_id}"
                )));
            }
        }
        requests.insert(merge_request.id, merge_request.clone());
        Ok(())
    }

    async fn get(
        &self,
        project_id: Uuid,
        id: Uuid,
    ) -> Result<Option<GitMergeRequestDAO>, RepoError> {
        Ok(self
            .git_merge_requests
            .read()
            .expect("lock poisoned")
            .get(&id)
            .filter(|request| request.project_id == project_id)
            .cloned())
    }

    async fn find_open_for_task(
        &self,
        project_id: Uuid,
        task_id: Uuid,
    ) -> Result<Option<GitMergeRequestDAO>, RepoError> {
        // The open one, like the Postgres adapter's `and status = 'open'` predicate (which is
        // the partial unique index's predicate). A task keeps its merged requests, so "some
        // request of this task" is not the answer: the caller is asking which request the
        // next delivery round belongs to.
        Ok(self
            .git_merge_requests
            .read()
            .expect("lock poisoned")
            .values()
            .filter(|request| {
                request.project_id == project_id
                    && request.task_id == Some(task_id)
                    && request.status == GitMergeRequestStatus::Open
            })
            .max_by_key(|request| (request.created_at, request.id))
            .cloned())
    }

    async fn list(&self, project_id: Uuid) -> Result<Vec<GitMergeRequestDAO>, RepoError> {
        let mut requests: Vec<GitMergeRequestDAO> = self
            .git_merge_requests
            .read()
            .expect("lock poisoned")
            .values()
            .filter(|request| request.project_id == project_id)
            .cloned()
            .collect();
        requests.sort_by_key(|request| std::cmp::Reverse(request.created_at));
        Ok(requests)
    }

    async fn update_open_request(
        &self,
        update: &GitMergeRequestDAO,
        now: OffsetDateTime,
    ) -> Result<bool, RepoError> {
        let mut requests = self.git_merge_requests.write().expect("lock poisoned");
        let Some(request) = requests
            .get_mut(&update.id)
            .filter(|request| request.project_id == update.project_id)
        else {
            return Ok(false);
        };
        if request.status != GitMergeRequestStatus::Open {
            return Ok(false);
        }
        // The approval names the head it reviewed: a new head has not been reviewed, and
        // `merge`/`deliver_merge` only look at `approved_by`.
        if request.head_commit != update.head_commit {
            request.approved_by = None;
            request.approved_at = None;
        }
        // The metadata is part of the request, like the commits: delivery reads the stored
        // `target_branch` and title.
        request.title = update.title.clone();
        request.description = update.description.clone();
        request.source_branch = update.source_branch.clone();
        request.target_branch = update.target_branch.clone();
        request.base_commit = update.base_commit.clone();
        request.head_commit = update.head_commit.clone();
        request.updated_at = now;
        Ok(true)
    }

    async fn outdate_threads(
        &self,
        project_id: Uuid,
        id: Uuid,
        head_commit: &str,
    ) -> Result<u64, RepoError> {
        let mut threads = self.git_review_threads.write().expect("lock poisoned");
        let mut count = 0;
        for thread in threads.values_mut() {
            if thread.project_id != project_id
                || thread.merge_request_id != id
                || thread.status != GitReviewThreadStatus::Open
                || thread.anchor_commit == head_commit
            {
                continue;
            }
            if matches!(
                thread.anchor,
                foundry_domain::GitReviewAnchor::FileLine { .. }
            ) {
                thread.status = GitReviewThreadStatus::Outdated;
                count += 1;
            }
        }
        Ok(count)
    }

    async fn save_approval(
        &self,
        project_id: Uuid,
        id: Uuid,
        approved_by: Uuid,
        now: OffsetDateTime,
    ) -> Result<bool, RepoError> {
        let mut requests = self.git_merge_requests.write().expect("lock poisoned");
        let Some(request) = requests
            .get_mut(&id)
            .filter(|request| request.project_id == project_id)
        else {
            return Ok(false);
        };
        if request.status != GitMergeRequestStatus::Open {
            return Ok(false);
        }
        request.approved_by = Some(approved_by);
        request.approved_at = Some(now);
        request.updated_at = now;
        Ok(true)
    }

    async fn save_merge_commit(
        &self,
        project_id: Uuid,
        id: Uuid,
        merge_commit: &str,
        merged_by: Uuid,
        now: OffsetDateTime,
    ) -> Result<bool, RepoError> {
        let mut requests = self.git_merge_requests.write().expect("lock poisoned");
        let Some(request) = requests
            .get_mut(&id)
            .filter(|request| request.project_id == project_id)
        else {
            return Ok(false);
        };
        if request.status != GitMergeRequestStatus::Open {
            return Ok(false);
        }
        request.merge_commit = Some(merge_commit.to_string());
        request.merged_by = Some(merged_by);
        request.merged_at = Some(now);
        request.status = GitMergeRequestStatus::Merged;
        request.updated_at = now;
        Ok(true)
    }

    async fn save_delivery_url(
        &self,
        project_id: Uuid,
        id: Uuid,
        url: &str,
    ) -> Result<bool, RepoError> {
        let mut requests = self.git_merge_requests.write().expect("lock poisoned");
        let Some(request) = requests
            .get_mut(&id)
            .filter(|request| request.project_id == project_id)
        else {
            return Ok(false);
        };
        request.delivery_url = Some(url.to_string());
        Ok(true)
    }

    async fn insert_thread(
        &self,
        thread: &GitReviewThreadDAO,
        comment: &GitReviewCommentDAO,
    ) -> Result<(), RepoError> {
        if thread.id != comment.thread_id
            || thread.project_id != comment.project_id
            || thread.merge_request_id != comment.merge_request_id
        {
            return Err(RepoError::Invalid(
                "review comment does not belong to thread".to_string(),
            ));
        }
        // `author_kind` is a `check` on both tables (`0072_git_merge_requests.sql`), so a thread
        // or a first comment of a kind the schema does not hold is refused whole: the thread is
        // not stored either. Postgres answers SQLSTATE 23514, `map_write_error` maps it to
        // `Invalid`, which is the class used here.
        if !known_author_kind(&thread.author_kind) {
            return Err(RepoError::Invalid(format!(
                "review thread author kind {}",
                thread.author_kind
            )));
        }
        if !known_author_kind(&comment.author_kind) {
            return Err(RepoError::Invalid(format!(
                "review comment author kind {}",
                comment.author_kind
            )));
        }
        // Two foreign keys of `git_review_threads` and of its first comment are checked here
        // (`0072_git_merge_requests.sql`): `merge_request_id ... references git_merge_requests
        // (id) on delete cascade` and `project_id ... references projects (id) on delete
        // cascade`. A merge request row that is gone takes its threads with it, and so does a
        // project row. Checked here under the same critical section that stores both rows, so
        // neither delete can land in between: `projects` is the first lock of the crate's
        // order and is held until the thread and comment are written.
        let projects = self.projects.read().expect("lock poisoned");
        if !projects.contains_key(&thread.project_id) {
            return Err(RepoError::NotFound);
        }
        let requests = self.git_merge_requests.read().expect("lock poisoned");
        if !requests.contains_key(&thread.merge_request_id) {
            return Err(RepoError::NotFound);
        }
        let mut threads = self.git_review_threads.write().expect("lock poisoned");
        if threads.contains_key(&thread.id) {
            return Err(RepoError::Duplicate(format!(
                "git review thread {}",
                thread.id
            )));
        }
        // The first comment is stored under the same `git_review_comments` lock, and its id is
        // that table's primary key in Postgres (`0072_git_merge_requests.sql`): a second write
        // of an id that is already stored is refused as `Duplicate` there (SQLSTATE 23505,
        // mapped by `map_write_error`), not silently replaced. Both locks are taken before
        // either row goes in, so a refused comment leaves no thread behind; the order stays
        // `git_review_threads` -> `git_review_comments`.
        let mut comments = self.git_review_comments.write().expect("lock poisoned");
        if comments.contains_key(&comment.id) {
            return Err(RepoError::Duplicate(format!(
                "git review comment {}",
                comment.id
            )));
        }
        threads.insert(thread.id, thread.clone());
        comments.insert(comment.id, comment.clone());
        Ok(())
    }

    async fn add_comment(&self, comment: &GitReviewCommentDAO) -> Result<bool, RepoError> {
        // The check and the write are one critical section: as two separate lock acquisitions
        // a `resolve_thread` (or a merge request delete, which drops the thread) could land
        // between them and leave a comment whose thread was gone - the foreign key
        // `git_review_comments.thread_id ... references git_review_threads (id)` rejects that
        // write in Postgres.
        //
        // The locks are taken in the module's order, `git_review_threads` before
        // `git_review_comments`. Taken the other way round, this function and `insert_thread`
        // (threads -> comments) each held the lock the other needed, so two concurrent
        // requests - one creating a thread, one replying to another - blocked for ever.
        let threads = self.git_review_threads.read().expect("lock poisoned");
        let mut comments = self.git_review_comments.write().expect("lock poisoned");
        let belongs = threads.get(&comment.thread_id).is_some_and(|thread| {
            thread.project_id == comment.project_id
                && thread.merge_request_id == comment.merge_request_id
                && thread.status == GitReviewThreadStatus::Open
        });
        if !belongs {
            return Ok(false);
        }
        // `git_review_comments.author_kind` has the same `check` as the thread's
        // (`0072_git_merge_requests.sql`), and it is checked after the thread is found, in the
        // read-then-write order Postgres follows.
        if !known_author_kind(&comment.author_kind) {
            return Err(RepoError::Invalid(format!(
                "review comment author kind {}",
                comment.author_kind
            )));
        }
        // `git_review_comments.id` is the table's primary key, so the Postgres adapter's write
        // of an id that is already stored fails with SQLSTATE 23505 and comes back as
        // `Duplicate`. A `HashMap::insert` replaced the stored comment instead - body, author
        // and audit columns of the first write - and reported `Ok(true)`, so a replayed or
        // retried comment silently rewrote the review history.
        if comments.contains_key(&comment.id) {
            return Err(RepoError::Duplicate(format!(
                "git review comment {}",
                comment.id
            )));
        }
        comments.insert(comment.id, comment.clone());
        Ok(true)
    }

    async fn threads(
        &self,
        project_id: Uuid,
        merge_request_id: Uuid,
    ) -> Result<Vec<GitReviewThreadDAO>, RepoError> {
        let mut threads: Vec<GitReviewThreadDAO> = self
            .git_review_threads
            .read()
            .expect("lock poisoned")
            .values()
            .filter(|thread| {
                thread.project_id == project_id && thread.merge_request_id == merge_request_id
            })
            .cloned()
            .collect();
        threads.sort_by_key(|thread| thread.created_at);
        Ok(threads)
    }

    async fn comments(
        &self,
        project_id: Uuid,
        merge_request_id: Uuid,
    ) -> Result<Vec<GitReviewCommentDAO>, RepoError> {
        let mut comments: Vec<GitReviewCommentDAO> = self
            .git_review_comments
            .read()
            .expect("lock poisoned")
            .values()
            .filter(|comment| {
                comment.project_id == project_id && comment.merge_request_id == merge_request_id
            })
            .cloned()
            .collect();
        comments.sort_by_key(|comment| comment.created_at);
        Ok(comments)
    }

    async fn thread(
        &self,
        project_id: Uuid,
        merge_request_id: Uuid,
        thread_id: Uuid,
    ) -> Result<Option<GitReviewThreadDAO>, RepoError> {
        Ok(self
            .git_review_threads
            .read()
            .expect("lock poisoned")
            .get(&thread_id)
            .filter(|thread| {
                thread.project_id == project_id && thread.merge_request_id == merge_request_id
            })
            .cloned())
    }

    async fn resolve_thread(
        &self,
        project_id: Uuid,
        merge_request_id: Uuid,
        thread_id: Uuid,
        resolved_by: Uuid,
        resolution: &str,
        now: OffsetDateTime,
    ) -> Result<bool, RepoError> {
        let mut threads = self.git_review_threads.write().expect("lock poisoned");
        let Some(thread) = threads.get_mut(&thread_id).filter(|thread| {
            thread.project_id == project_id
                && thread.merge_request_id == merge_request_id
                && thread.status == GitReviewThreadStatus::Open
        }) else {
            return Ok(false);
        };
        thread.status = GitReviewThreadStatus::Resolved;
        thread.resolved_by = Some(resolved_by);
        thread.resolved_at = Some(now);
        thread.resolution = Some(resolution.to_string());
        Ok(true)
    }

    async fn insert_check(&self, check: &GitMergeRequestCheckDAO) -> Result<(), RepoError> {
        // `git_merge_request_checks.project_id` and `.merge_request_id` are both cascading
        // foreign keys in Postgres (`0072_git_merge_requests.sql`), so a check cannot outlive
        // either its project or its merge request. Both rows are re-checked under the locks
        // that store the check, in the crate's `projects` -> `git_merge_requests` ->
        // `git_merge_request_checks` order, so a delete of either parent cannot land between
        // the check and the write.
        let projects = self.projects.read().expect("lock poisoned");
        if !projects.contains_key(&check.project_id) {
            return Err(RepoError::NotFound);
        }
        let requests = self.git_merge_requests.read().expect("lock poisoned");
        if !requests.contains_key(&check.merge_request_id) {
            return Err(RepoError::NotFound);
        }
        // `git_merge_request_checks.id` is the table's primary key as well, so the same
        // `Duplicate` the Postgres adapter answers for a replayed check id.
        let mut checks = self
            .git_merge_request_checks
            .write()
            .expect("lock poisoned");
        if checks.contains_key(&check.id) {
            return Err(RepoError::Duplicate(format!(
                "git merge request check {}",
                check.id
            )));
        }
        checks.insert(check.id, check.clone());
        Ok(())
    }

    async fn checks_at_commit(
        &self,
        project_id: Uuid,
        merge_request_id: Uuid,
        commit: &str,
    ) -> Result<Vec<GitMergeRequestCheckDAO>, RepoError> {
        let mut checks: Vec<GitMergeRequestCheckDAO> = self
            .git_merge_request_checks
            .read()
            .expect("lock poisoned")
            .values()
            .filter(|check| {
                check.project_id == project_id
                    && check.merge_request_id == merge_request_id
                    && check.commit == commit
            })
            .cloned()
            .collect();
        checks.sort_by_key(|check| check.created_at);
        Ok(checks)
    }

    async fn save_diff(&self, diff: &GitMergeRequestDiffDAO) -> Result<(), RepoError> {
        // Same two cascading foreign keys as the checks (`0072_git_merge_requests.sql`): a diff
        // belongs to a project row and to a merge request row, and both deletes take it with
        // them. Re-checked under the locks that store the diff, in the crate's `projects` ->
        // `git_merge_requests` -> `git_merge_request_diffs` order.
        let projects = self.projects.read().expect("lock poisoned");
        if !projects.contains_key(&diff.project_id) {
            return Err(RepoError::NotFound);
        }
        let requests = self.git_merge_requests.read().expect("lock poisoned");
        if !requests.contains_key(&diff.merge_request_id) {
            return Err(RepoError::NotFound);
        }
        // One diff per merge request, like the Postgres adapter's delete-and-insert: the
        // stored diff is the current review object, and `latest_diff` is the only reader.
        let mut diffs = self.git_merge_request_diffs.write().expect("lock poisoned");
        // `git_merge_request_diffs.id` is the table's primary key as well. Reusing the id of
        // another merge request's diff is SQLSTATE 23505 in Postgres and rolls the whole
        // transaction back, so both that diff and the one this call would replace stay. The
        // retain + insert below replaced the other request's row and dropped this request's
        // old one, leaving neither with a diff, and answered `Ok(())`.
        if let Some(existing) = diffs.get(&diff.id)
            && (existing.project_id != diff.project_id
                || existing.merge_request_id != diff.merge_request_id)
        {
            return Err(RepoError::Duplicate(format!(
                "git merge request diff {}",
                diff.id
            )));
        }
        diffs.retain(|_, existing| {
            existing.project_id != diff.project_id
                || existing.merge_request_id != diff.merge_request_id
        });
        diffs.insert(diff.id, diff.clone());
        Ok(())
    }

    async fn latest_diff(
        &self,
        project_id: Uuid,
        merge_request_id: Uuid,
    ) -> Result<Option<GitMergeRequestDiffDAO>, RepoError> {
        Ok(self
            .git_merge_request_diffs
            .read()
            .expect("lock poisoned")
            .values()
            .filter(|diff| {
                diff.project_id == project_id && diff.merge_request_id == merge_request_id
            })
            .max_by_key(|diff| diff.created_at)
            .cloned())
    }

    async fn append_revision(
        &self,
        project_id: Uuid,
        id: Uuid,
        base_commit: &str,
        head_commit: &str,
        patch: &str,
        now: OffsetDateTime,
    ) -> Result<GitMergeRequestRevisionDAO, RepoError> {
        Ok(GitMergeRequestRevisionDAO {
            id: Uuid::now_v7(),
            project_id,
            merge_request_id: id,
            revision: 1,
            base_commit: base_commit.to_string(),
            head_commit: head_commit.to_string(),
            patch: patch.to_string(),
            created_at: now,
        })
    }

    async fn list_revisions(
        &self,
        _project_id: Uuid,
        _id: Uuid,
    ) -> Result<Vec<GitMergeRequestRevisionDAO>, RepoError> {
        Ok(Vec::new())
    }

    async fn revision(
        &self,
        _project_id: Uuid,
        _id: Uuid,
        _revision: u32,
    ) -> Result<Option<GitMergeRequestRevisionDAO>, RepoError> {
        Ok(None)
    }

    async fn set_revision_patch(
        &self,
        _project_id: Uuid,
        _id: Uuid,
        _head_commit: &str,
        _patch: &str,
    ) -> Result<bool, RepoError> {
        Ok(false)
    }

    async fn clear_revision_history(&self, _project_id: Uuid, _id: Uuid) -> Result<(), RepoError> {
        Ok(())
    }
}

/// The `author_kind` values `0072_git_merge_requests.sql` holds, for `git_review_threads` and
/// `git_review_comments` alike.
fn known_author_kind(kind: &str) -> bool {
    matches!(kind, "human" | "agent" | "system")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::InMemoryStore;
    use foundry_app::ProjectRepository;
    use foundry_domain::{GitReviewAnchor, GitReviewSide, Project, TaskDAO, WorkflowId};
    use std::sync::Arc;
    use std::time::Duration;

    fn project() -> Project {
        Project::new(
            "Foundry",
            None,
            "git@example.com:test/repo.git",
            Uuid::now_v7(),
        )
        .unwrap()
    }

    fn merge_request(project_id: Uuid) -> GitMergeRequestDAO {
        let now = OffsetDateTime::now_utc();
        GitMergeRequestDAO {
            id: Uuid::now_v7(),
            project_id,
            task_id: None,
            title: "Code: fix login".to_string(),
            description: String::new(),
            source_branch: "code/task-1".to_string(),
            target_branch: "main".to_string(),
            base_commit: "a".repeat(64),
            head_commit: "b".repeat(64),
            status: GitMergeRequestStatus::Open,
            created_by: Uuid::now_v7(),
            created_at: now,
            updated_at: now,
            approved_by: None,
            approved_at: None,
            merge_commit: None,
            merged_by: None,
            merged_at: None,
            delivery_url: None,
        }
    }

    fn thread(request: &GitMergeRequestDAO, author_id: Uuid) -> GitReviewThreadDAO {
        GitReviewThreadDAO {
            id: Uuid::now_v7(),
            project_id: request.project_id,
            merge_request_id: request.id,
            anchor_commit: request.head_commit.clone(),
            anchor: GitReviewAnchor::FileLine {
                path: "src/login.rs".to_string(),
                line: 12,
                side: GitReviewSide::Head,
                blob_sha: "c".repeat(64),
            },
            status: GitReviewThreadStatus::Open,
            author_kind: "human".to_string(),
            author_id,
            blocking: false,
            created_at: OffsetDateTime::now_utc(),
            resolved_by: None,
            resolved_at: None,
            resolution: None,
        }
    }

    fn comment(thread: &GitReviewThreadDAO, author_id: Uuid, body: &str) -> GitReviewCommentDAO {
        GitReviewCommentDAO {
            id: Uuid::now_v7(),
            project_id: thread.project_id,
            merge_request_id: thread.merge_request_id,
            thread_id: thread.id,
            author_kind: "human".to_string(),
            author_id,
            body: body.to_string(),
            created_at: OffsetDateTime::now_utc(),
        }
    }

    fn check(request: &GitMergeRequestDAO) -> GitMergeRequestCheckDAO {
        GitMergeRequestCheckDAO {
            id: Uuid::now_v7(),
            project_id: request.project_id,
            merge_request_id: request.id,
            kind: "test".to_string(),
            command: "cargo test".to_string(),
            exit_code: Some(0),
            summary: "ok".to_string(),
            log: String::new(),
            commit: request.head_commit.clone(),
            created_at: OffsetDateTime::now_utc(),
        }
    }

    fn diff(request: &GitMergeRequestDAO, patch: &str) -> GitMergeRequestDiffDAO {
        GitMergeRequestDiffDAO {
            id: Uuid::now_v7(),
            project_id: request.project_id,
            merge_request_id: request.id,
            base_commit: request.base_commit.clone(),
            head_commit: request.head_commit.clone(),
            patch: patch.to_string(),
            created_at: OffsetDateTime::now_utc(),
        }
    }

    /// A store holding one project, one merge request and one open review thread.
    async fn store_with_thread() -> (Arc<InMemoryStore>, GitMergeRequestDAO, GitReviewThreadDAO) {
        let store = Arc::new(InMemoryStore::new());
        let project = project();
        ProjectRepository::insert(&*store, &project).await.unwrap();
        let request = merge_request(project.id);
        GitMergeRequestRepository::insert(&*store, &request)
            .await
            .unwrap();
        let thread = thread(&request, Uuid::now_v7());
        let first = comment(&thread, Uuid::now_v7(), "This branch drops the error path.");
        store.insert_thread(&thread, &first).await.unwrap();
        (store, request, thread)
    }

    /// `add_comment` takes `git_review_threads` before `git_review_comments`.
    ///
    /// The crate's one lock order is `git_merge_requests` -> `git_review_threads` ->
    /// `git_review_comments` (see the module doc): `insert_thread` takes the thread lock and
    /// then the comment lock, and `ProjectRepository::delete` takes the same pair in the same
    /// order. `add_comment` used to take them the other way round, so one request creating a
    /// thread and one replying each held the lock the other needed, and both blocked for ever.
    ///
    /// The thread lock is held here, which stops `add_comment` at its first acquisition. The
    /// comment lock must still be free: a writer that took it before waiting for the thread
    /// lock would hold it here, which is exactly the reverse order.
    // The thread lock is held across the awaits below on purpose: it is what stops
    // `add_comment` at its first acquisition, and the test has to look at the comment lock
    // while it waits.
    #[allow(clippy::await_holding_lock)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn adding_a_comment_takes_the_thread_lock_before_the_comment_lock() {
        let (store, _request, thread) = store_with_thread().await;
        let reply = comment(
            &thread,
            Uuid::now_v7(),
            "Fixed and added a regression test.",
        );

        let held = store.git_review_threads.write().expect("lock poisoned");
        let writer = {
            let store = Arc::clone(&store);
            let reply = reply.clone();
            tokio::spawn(async move { store.add_comment(&reply).await })
        };
        for _ in 0..200 {
            tokio::task::yield_now().await;
        }
        assert!(
            !writer.is_finished(),
            "add_comment finished although the thread lock is held"
        );
        assert!(
            store.git_review_comments.try_write().is_ok(),
            "add_comment held git_review_comments while it waited for git_review_threads, the \
             reverse of insert_thread's threads -> comments order: two concurrent writers \
             deadlock"
        );
        drop(held);
        assert!(
            writer
                .await
                .expect("the writing task does not panic")
                .expect("the comment is stored")
        );
        assert!(
            store
                .git_review_comments
                .read()
                .unwrap()
                .contains_key(&reply.id)
        );
    }

    /// A thread create and a reply to another thread, started together, both finish.
    ///
    /// This is the pair that used to deadlock: `insert_thread` is `threads` -> `comments` and
    /// took both write locks, `add_comment` was `comments` -> `threads`. The timeout reports a
    /// deadlock instead of hanging the test binary - the two writers block two worker threads
    /// of the four, so the timer still runs.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_new_thread_and_a_reply_started_together_both_finish() {
        for _ in 0..16 {
            let (store, request, existing) = store_with_thread().await;
            let barrier = Arc::new(tokio::sync::Barrier::new(2));

            let creating = {
                let store = Arc::clone(&store);
                let barrier = Arc::clone(&barrier);
                let thread = thread(&request, Uuid::now_v7());
                let first = comment(&thread, Uuid::now_v7(), "A comment on a new thread.");
                tokio::spawn(async move {
                    barrier.wait().await;
                    store.insert_thread(&thread, &first).await
                })
            };
            let replying = {
                let store = Arc::clone(&store);
                let barrier = Arc::clone(&barrier);
                let reply = comment(&existing, Uuid::now_v7(), "A reply on the existing thread.");
                tokio::spawn(async move {
                    barrier.wait().await;
                    store.add_comment(&reply).await
                })
            };

            let joined = tokio::time::timeout(Duration::from_secs(10), async {
                (creating.await, replying.await)
            })
            .await;
            let (created, replied) = joined.expect(
                "a new review thread and a reply started together never finished: the writers \
                 wait for each other's locks",
            );
            created
                .expect("the creating task does not panic")
                .expect("the thread is stored");
            assert!(
                replied
                    .expect("the replying task does not panic")
                    .expect("the reply is stored")
            );
        }
    }

    /// `git_review_comments.id` is a primary key in Postgres, so a second write of the same id
    /// is `Duplicate` there (SQLSTATE 23505, `map_write_error`), not a replacement.
    ///
    /// Both in-memory writes used `HashMap::insert`: `add_comment` returned `Ok(true)` and
    /// `insert_thread` `Ok(())`, so a replayed or retried delivery rewrote the stored comment -
    /// body, author and audit columns - of a review thread that was already there, and the
    /// caller saw no error.
    #[tokio::test]
    async fn a_replayed_review_comment_id_is_refused() {
        let (store, request, first_thread) = store_with_thread().await;
        let first = store
            .git_review_comments
            .read()
            .unwrap()
            .values()
            .find(|comment| comment.thread_id == first_thread.id)
            .cloned()
            .expect("the first comment of the thread is stored");

        let mut replayed = first.clone();
        replayed.body = "Replayed body.".to_string();
        replayed.author_id = Uuid::now_v7();
        assert!(
            matches!(
                store.add_comment(&replayed).await,
                Err(RepoError::Duplicate(_))
            ),
            "a replayed comment id was accepted"
        );

        // The first comment of a new thread is checked under the same lock: the refused call
        // leaves neither the comment nor the thread it named in the store.
        let other = thread(&request, Uuid::now_v7());
        let mut duplicate = comment(&other, Uuid::now_v7(), "Another body.");
        duplicate.id = first.id;
        assert!(
            matches!(
                store.insert_thread(&other, &duplicate).await,
                Err(RepoError::Duplicate(_))
            ),
            "a new thread reusing a stored comment id was accepted"
        );
        assert!(
            !store
                .git_review_threads
                .read()
                .unwrap()
                .contains_key(&other.id),
            "the refused thread was stored anyway"
        );

        let stored = store
            .git_review_comments
            .read()
            .unwrap()
            .get(&first.id)
            .cloned()
            .expect("the first comment is still stored");
        assert_eq!(stored.body, first.body, "the stored body was replaced");
        assert_eq!(
            stored.author_id, first.author_id,
            "the stored author was replaced"
        );
        assert_eq!(stored.created_at, first.created_at);
    }

    /// `git_merge_requests.task_id ... references tasks (id) on delete set null` (0072).
    ///
    /// A git merge request of one project may name a task of another (`task_id` is `nullable`
    /// and not tied to the request's project). Deleting the task's project clears the column
    /// and keeps the request; the in-memory delete only dropped the requests of the deleted
    /// project and left this one pointing at a task that was no longer there.
    #[tokio::test]
    async fn deleting_the_project_of_a_task_clears_the_task_of_another_projects_request() {
        let store = Arc::new(InMemoryStore::new());
        let owner = project();
        let task = TaskDAO::new(
            owner.id,
            None,
            WorkflowId::new("development_iteration"),
            1,
            "iteration".to_string(),
            OffsetDateTime::now_utc(),
        );
        ProjectRepository::insert_with_root(&*store, &owner, &task, &[])
            .await
            .unwrap();

        let other = project();
        ProjectRepository::insert(&*store, &other).await.unwrap();
        let mut request = merge_request(other.id);
        request.task_id = Some(task.id);
        GitMergeRequestRepository::insert(&*store, &request)
            .await
            .unwrap();

        ProjectRepository::delete(&*store, owner.id, owner.version)
            .await
            .expect("the task's project is deleted");

        assert!(
            !store.tasks.read().unwrap().contains(task.id),
            "the task of the deleted project stayed in the store"
        );
        let stored = GitMergeRequestRepository::get(&*store, other.id, request.id)
            .await
            .unwrap()
            .expect("the other project's request was deleted with the task's project");
        assert_eq!(
            stored.task_id, None,
            "the request still names the task that was deleted"
        );
        assert!(
            store
                .git_merge_requests
                .read()
                .unwrap()
                .contains_key(&request.id),
            "the other project's request stayed in the store"
        );
    }

    /// `git_review_threads.project_id`, `git_merge_request_checks.project_id` and
    /// `git_merge_request_diffs.project_id` are all `references projects (id) on delete
    /// cascade` in `0072_git_merge_requests.sql`, and `insert_thread` only re-checked the
    /// merge request a thread named. A thread (or a check, or a diff) filed under a project
    /// row that was not there was stored anyway, and no path could ever reclaim it: the
    /// project id never existed, so `ProjectRepository::delete` answers `NotFound` for it.
    #[tokio::test]
    async fn a_thread_a_check_and_a_diff_need_their_project() {
        let store = Arc::new(InMemoryStore::new());
        let owner = project();
        ProjectRepository::insert(&*store, &owner).await.unwrap();
        let request = merge_request(owner.id);
        GitMergeRequestRepository::insert(&*store, &request)
            .await
            .unwrap();
        let gone = Uuid::now_v7();

        let mut orphan_thread = thread(&request, Uuid::now_v7());
        orphan_thread.project_id = gone;
        let first = comment(
            &orphan_thread,
            Uuid::now_v7(),
            "A comment on a thread of a project that is not there.",
        );
        assert!(
            matches!(
                store.insert_thread(&orphan_thread, &first).await,
                Err(RepoError::NotFound)
            ),
            "a thread of a project that does not exist was accepted"
        );
        assert!(
            !store
                .git_review_threads
                .read()
                .unwrap()
                .contains_key(&orphan_thread.id),
            "the refused thread was stored anyway"
        );
        assert!(
            !store
                .git_review_comments
                .read()
                .unwrap()
                .contains_key(&first.id),
            "the first comment of the refused thread was stored anyway"
        );

        let mut orphan_check = check(&request);
        orphan_check.project_id = gone;
        assert!(
            matches!(
                store.insert_check(&orphan_check).await,
                Err(RepoError::NotFound)
            ),
            "a check of a project that does not exist was accepted"
        );
        assert!(
            !store
                .git_merge_request_checks
                .read()
                .unwrap()
                .contains_key(&orphan_check.id)
        );

        let mut orphan_diff = diff(&request, "a patch");
        orphan_diff.project_id = gone;
        assert!(
            matches!(
                store.save_diff(&orphan_diff).await,
                Err(RepoError::NotFound)
            ),
            "a diff of a project that does not exist was accepted"
        );
        assert!(
            store.git_merge_request_diffs.read().unwrap().is_empty(),
            "the refused diff was stored anyway"
        );
    }

    /// `git_merge_request_diffs.id` is the table's primary key in Postgres (`0072`), so
    /// reusing the id of another merge request's diff is SQLSTATE 23505 -> `Duplicate`, and
    /// the transaction rolls back with both rows kept.
    ///
    /// The in-memory `save_diff` retained this request's old diff and then inserted by id: a
    /// reused id replaced the other request's diff and dropped this request's, leaving neither
    /// with a diff and answering `Ok(())`. A replay of the same diff, for the request it
    /// belongs to, still succeeds like the Postgres delete-and-insert.
    #[tokio::test]
    async fn reusing_another_requests_diff_id_is_refused() {
        let (store, first_request, _thread) = store_with_thread().await;
        let second_request = merge_request(first_request.project_id);
        GitMergeRequestRepository::insert(&*store, &second_request)
            .await
            .unwrap();

        let first = diff(&first_request, "the first patch");
        store.save_diff(&first).await.unwrap();
        let mut reused = diff(&second_request, "the second patch");
        reused.id = first.id;
        assert!(
            matches!(store.save_diff(&reused).await, Err(RepoError::Duplicate(_))),
            "a diff id that belongs to another merge request was accepted"
        );
        {
            let stored = store.git_merge_request_diffs.read().unwrap();
            assert_eq!(
                stored.len(),
                1,
                "the refused write changed the stored diffs"
            );
            let kept = stored
                .get(&first.id)
                .expect("the first diff is still stored");
            assert_eq!(
                kept.merge_request_id, first_request.id,
                "the first request's diff was replaced by the refused write"
            );
            assert_eq!(kept.patch, first.patch);
        }

        // The same diff, replayed for the request it belongs to, replaces itself.
        store.save_diff(&first).await.unwrap();
        let stored = store.git_merge_request_diffs.read().unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(
            stored.get(&first.id).unwrap().merge_request_id,
            first_request.id
        );
    }

    /// `0072_git_merge_requests.sql` has `check (author_kind in ('human', 'agent', 'system'))`
    /// on both `git_review_threads` and `git_review_comments`.
    ///
    /// Neither write looked at the value: a thread or a comment written with any other kind was
    /// stored and read back unchanged. Postgres refuses the row (SQLSTATE 23514 on the `check`,
    /// `Invalid` here), and neither row of `insert_thread` is stored.
    #[tokio::test]
    async fn a_review_thread_and_a_comment_take_a_known_author_kind() {
        let (store, request, _thread) = store_with_thread().await;

        let mut unknown_thread_kind = thread(&request, Uuid::now_v7());
        unknown_thread_kind.author_kind = "robot".to_string();
        let first = comment(
            &unknown_thread_kind,
            Uuid::now_v7(),
            "A comment on a thread of an unknown author kind.",
        );
        assert!(
            matches!(
                store.insert_thread(&unknown_thread_kind, &first).await,
                Err(RepoError::Invalid(_))
            ),
            "a thread of an unknown author kind was accepted"
        );
        assert!(
            !store
                .git_review_threads
                .read()
                .unwrap()
                .contains_key(&unknown_thread_kind.id),
            "the refused thread was stored"
        );
        assert!(
            !store
                .git_review_comments
                .read()
                .unwrap()
                .contains_key(&first.id),
            "the first comment of the refused thread was stored"
        );

        let known_thread = thread(&request, Uuid::now_v7());
        let mut unknown_comment_kind = comment(
            &known_thread,
            Uuid::now_v7(),
            "A comment of an unknown author kind.",
        );
        unknown_comment_kind.author_kind = "robot".to_string();
        assert!(
            matches!(
                store
                    .insert_thread(&known_thread, &unknown_comment_kind)
                    .await,
                Err(RepoError::Invalid(_))
            ),
            "a first comment of an unknown author kind was accepted"
        );
        assert!(
            !store
                .git_review_threads
                .read()
                .unwrap()
                .contains_key(&known_thread.id),
            "the thread of the refused comment was stored"
        );

        let mut reply = comment(&_thread, Uuid::now_v7(), "A reply of an unknown kind.");
        reply.author_kind = "robot".to_string();
        assert!(
            matches!(store.add_comment(&reply).await, Err(RepoError::Invalid(_))),
            "a reply of an unknown author kind was accepted"
        );
        assert!(
            !store
                .git_review_comments
                .read()
                .unwrap()
                .contains_key(&reply.id),
            "the refused reply was stored"
        );
    }
}
