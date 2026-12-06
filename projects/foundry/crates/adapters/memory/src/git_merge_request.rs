//! In-memory persistence for Git merge requests.

use crate::InMemoryStore;
use async_trait::async_trait;
use foundry_app::{GitMergeRequestRepository, RepoError};
use foundry_domain::{
    GitMergeRequestCheckDAO, GitMergeRequestDAO, GitMergeRequestDiffDAO, GitMergeRequestStatus,
    GitReviewCommentDAO, GitReviewThreadDAO, GitReviewThreadStatus,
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
        // `git_review_threads.project_id` and `git_review_comments.project_id` are foreign
        // keys into `projects` (`0072_git_merge_requests.sql`), so Postgres rejects a thread
        // (or a comment) naming a project that is not there. Checked under the same critical
        // section that stores the two rows: written without the check, the pair stayed in the
        // store naming a project no reader ever asks about (`thread`/`threads` filter by
        // `project_id`) and no cascade ever reached (they start at the project or the
        // request) - the same "stored, but cannot be read back" rows the code comment writer
        // no longer produces.
        //
        // Lock order: `projects` -> `git_merge_requests` -> `git_review_threads` ->
        // `git_review_comments`, the order `ProjectRepository::delete` takes its locks in.
        let projects = self.projects.read().expect("lock poisoned");
        // The consistency check above makes the two columns the same value; both are listed
        // anyway so this check reads the way the two foreign keys do.
        for project_id in [thread.project_id, comment.project_id] {
            if !projects.contains_key(&project_id) {
                return Err(RepoError::NotFound);
            }
        }
        // `git_review_threads.merge_request_id` is a foreign key in Postgres
        // (`0072_git_merge_requests.sql`), and it cascades: a merge request row that is gone
        // takes its threads with it. Checked here under the same critical section that stores
        // the thread, so a delete of the merge request cannot land in between.
        let requests = self.git_merge_requests.read().expect("lock poisoned");
        if !requests.contains_key(&thread.merge_request_id) {
            return Err(RepoError::NotFound);
        }
        // Lock order: `git_review_threads` then `git_review_comments`, as in `add_comment`.
        let mut threads = self.git_review_threads.write().expect("lock poisoned");
        if threads.contains_key(&thread.id) {
            return Err(RepoError::Duplicate(format!(
                "git review thread {}",
                thread.id
            )));
        }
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
        // The lock order is `git_review_threads` then `git_review_comments`, the order
        // `insert_thread` takes the same two locks in. This call used to take them the other
        // way round, so an `insert_thread` and an `add_comment` running at the same time could
        // each hold the lock the other was waiting for and both blocked for good. Every writer
        // that touches both rows has to follow this order; a writer of one table alone cannot
        // close a cycle.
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
        // `git_review_comments.id` is the primary key in Postgres, so reusing an id is a
        // unique violation that `map_write_error` reports as `Duplicate`. Checked after
        // `belongs`, the order Postgres takes: a comment on a missing or closed thread
        // returns `Ok(false)` without ever reaching the insert.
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
        // `git_merge_request_checks.merge_request_id` and `.project_id` are cascading foreign
        // keys in Postgres, so a check can outlive neither row. Lock order as in
        // `insert_thread`: `projects` -> `git_merge_requests` -> `git_merge_request_checks`.
        let projects = self.projects.read().expect("lock poisoned");
        if !projects.contains_key(&check.project_id) {
            return Err(RepoError::NotFound);
        }
        let requests = self.git_merge_requests.read().expect("lock poisoned");
        if !requests.contains_key(&check.merge_request_id) {
            return Err(RepoError::NotFound);
        }
        let mut checks = self
            .git_merge_request_checks
            .write()
            .expect("lock poisoned");
        // `git_merge_request_checks.id` is the primary key in Postgres, so reusing an id is a
        // unique violation that `map_write_error` reports as `Duplicate`. `HashMap::insert`
        // overwrote the row instead, silently replacing another request's review evidence while
        // the caller was told the write succeeded. Checked under the same critical section that
        // stores the check, in the `projects` -> `git_merge_requests` ->
        // `git_merge_request_checks` order taken above.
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
        // Same two cascading foreign keys as the checks: a diff belongs to a merge request
        // row and to a project row. Lock order as in `insert_thread`: `projects` ->
        // `git_merge_requests` -> `git_merge_request_diffs`.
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
        // `git_merge_request_diffs.id` is the primary key in Postgres too, so an id another row
        // already holds is a unique violation that `map_write_error` reports as `Duplicate`.
        // Checked before the `retain` below: that call drops this request's previous diff, and a
        // refusal after it would leave the request without a diff. A row of *this* request is
        // not a duplicate - Postgres deletes it in the same transaction before the insert.
        if diffs.get(&diff.id).is_some_and(|stored| {
            stored.project_id != diff.project_id || stored.merge_request_id != diff.merge_request_id
        }) {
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::InMemoryStore;
    use foundry_app::ProjectRepository;
    use foundry_domain::{GitReviewAnchor, Project};
    use std::sync::mpsc;
    use std::time::Duration;

    fn merge_request(project_id: Uuid) -> GitMergeRequestDAO {
        let now = OffsetDateTime::now_utc();
        GitMergeRequestDAO {
            id: Uuid::now_v7(),
            project_id,
            task_id: None,
            title: "Review the change".to_string(),
            description: String::new(),
            source_branch: "code/task".to_string(),
            target_branch: "master".to_string(),
            base_commit: "base".to_string(),
            head_commit: "head".to_string(),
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

    fn draft_thread(request: &GitMergeRequestDAO) -> GitReviewThreadDAO {
        GitReviewThreadDAO {
            id: Uuid::now_v7(),
            project_id: request.project_id,
            merge_request_id: request.id,
            anchor_commit: request.head_commit.clone(),
            anchor: GitReviewAnchor::General,
            status: GitReviewThreadStatus::Open,
            author_kind: "agent".to_string(),
            author_id: Uuid::now_v7(),
            blocking: false,
            created_at: OffsetDateTime::now_utc(),
            resolved_by: None,
            resolved_at: None,
            resolution: None,
        }
    }

    fn draft_comment(thread: &GitReviewThreadDAO) -> GitReviewCommentDAO {
        GitReviewCommentDAO {
            id: Uuid::now_v7(),
            project_id: thread.project_id,
            merge_request_id: thread.merge_request_id,
            thread_id: thread.id,
            author_kind: "agent".to_string(),
            author_id: Uuid::now_v7(),
            body: "Please fix this".to_string(),
            created_at: OffsetDateTime::now_utc(),
        }
    }

    async fn store_with_thread() -> (
        std::sync::Arc<InMemoryStore>,
        GitMergeRequestDAO,
        GitReviewThreadDAO,
    ) {
        let store = std::sync::Arc::new(InMemoryStore::new());
        let project = Project::new(
            "Foundry",
            None,
            "git@example.com:test/repo.git",
            Uuid::now_v7(),
        )
        .unwrap();
        ProjectRepository::insert(&*store, &project).await.unwrap();
        let request = merge_request(project.id);
        GitMergeRequestRepository::insert(&*store, &request)
            .await
            .unwrap();
        let thread = draft_thread(&request);
        let first = draft_comment(&thread);
        GitMergeRequestRepository::insert_thread(&*store, &thread, &first)
            .await
            .unwrap();
        (store, request, thread)
    }

    /// `insert_thread` takes `git_review_threads` and then `git_review_comments`;
    /// `add_comment` took the two locks the other way round. One `insert_thread` and one
    /// `add_comment` running at the same time could each hold the lock the other was waiting
    /// for, and both blocked until the process was restarted - the two writes never meet in a
    /// single-threaded test, so this one runs them on four threads. Each worker also reports
    /// what it wrote: a lost row (a write refused, or a write that succeeded without storing
    /// anything) fails here as loudly as a deadlock, which the earlier version of this test,
    /// discarding both results and checking only that the threads finished, did not.
    #[test]
    fn concurrent_thread_writes_and_comment_writes_do_not_deadlock() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let (store, request, thread) = runtime.block_on(store_with_thread());
        let (finished, wait) = mpsc::channel();
        for worker in 0..4 {
            let store = store.clone();
            let request = request.clone();
            let thread = thread.clone();
            let finished = finished.clone();
            std::thread::spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .build()
                    .unwrap();
                let mut written = 0;
                for _ in 0..50 {
                    let written_here = if worker % 2 == 0 {
                        let new_thread = draft_thread(&request);
                        let new_comment = draft_comment(&new_thread);
                        runtime
                            .block_on(GitMergeRequestRepository::insert_thread(
                                &*store,
                                &new_thread,
                                &new_comment,
                            ))
                            .map(|()| 1)
                    } else {
                        let new_comment = draft_comment(&thread);
                        runtime
                            .block_on(GitMergeRequestRepository::add_comment(
                                &*store,
                                &new_comment,
                            ))
                            .map(usize::from)
                    };
                    match written_here {
                        Ok(stored) => written += stored,
                        Err(error) => {
                            let _ = finished.send(Err((worker, error)));
                            return;
                        }
                    }
                }
                let _ = finished.send(Ok(written));
            });
        }
        let mut written = 0;
        for _ in 0..4 {
            let outcome = wait
                .recv_timeout(Duration::from_secs(30))
                .expect("insert_thread and add_comment deadlocked on the two locks");
            match outcome {
                Ok(writes) => written += writes,
                Err((worker, error)) => {
                    panic!("worker {worker} had a write refused: {error:?}")
                }
            }
        }
        assert_eq!(written, 200, "every write has to be accepted");
        let threads = runtime
            .block_on(GitMergeRequestRepository::threads(
                &*store,
                request.project_id,
                request.id,
            ))
            .unwrap();
        let comments = runtime
            .block_on(GitMergeRequestRepository::comments(
                &*store,
                request.project_id,
                request.id,
            ))
            .unwrap();
        assert_eq!(threads.len(), 101, "1 stored thread + 2 workers x 50");
        assert_eq!(comments.len(), 201, "1 stored comment + 2 x 50 + 2 x 50");
    }

    /// `git_review_comments.id` is the primary key in Postgres; the second `insert_thread`
    /// with the same comment id is a `Duplicate` there.
    #[tokio::test]
    async fn insert_thread_rejects_a_duplicate_comment_id() {
        let (store, request, _first_thread) = store_with_thread().await;
        let second_thread = draft_thread(&request);
        let mut second_comment = draft_comment(&second_thread);
        let stored = GitMergeRequestRepository::comments(&*store, request.project_id, request.id)
            .await
            .unwrap();
        second_comment.id = stored[0].id;

        let result =
            GitMergeRequestRepository::insert_thread(&*store, &second_thread, &second_comment)
                .await;
        assert!(matches!(result, Err(RepoError::Duplicate(_))));
        assert!(
            GitMergeRequestRepository::thread(
                &*store,
                request.project_id,
                request.id,
                second_thread.id
            )
            .await
            .unwrap()
            .is_none(),
            "the refused thread is not stored either"
        );
    }

    /// `git_review_threads.project_id` and `git_review_comments.project_id` are foreign keys
    /// into `projects` in Postgres; the pair this test writes names a project that is not
    /// there, so both rows have to be refused with `NotFound` instead of being stored where no
    /// query would reach them.
    #[tokio::test]
    async fn insert_thread_rejects_a_missing_project() {
        let (store, request, _first_thread) = store_with_thread().await;
        let mut thread = draft_thread(&request);
        thread.project_id = Uuid::now_v7();
        // `draft_comment` copies the thread's columns, so the consistency check still passes
        // and the project check is the one that answers.
        let comment = draft_comment(&thread);

        let result = GitMergeRequestRepository::insert_thread(&*store, &thread, &comment).await;
        assert!(matches!(result, Err(RepoError::NotFound)));
        assert_eq!(
            GitMergeRequestRepository::threads(&*store, request.project_id, request.id)
                .await
                .unwrap()
                .len(),
            1,
            "the refused thread must not be stored"
        );
        assert_eq!(
            GitMergeRequestRepository::comments(&*store, request.project_id, request.id)
                .await
                .unwrap()
                .len(),
            1,
            "the refused comment must not be stored"
        );
    }

    /// The checks and the diff cascade from the request and from the project, so a check or a
    /// diff naming a project that is not there has to be `NotFound` in both backends - the
    /// memory store used to accept the write and hide the row behind a `project_id` no reader
    /// asks for.
    #[tokio::test]
    async fn check_and_diff_writes_reject_a_missing_project() {
        let (store, request, _thread) = store_with_thread().await;
        let missing_project = Uuid::now_v7();
        let check = GitMergeRequestCheckDAO {
            id: Uuid::now_v7(),
            project_id: missing_project,
            merge_request_id: request.id,
            kind: "test".to_string(),
            command: "cargo test".to_string(),
            exit_code: Some(0),
            summary: String::new(),
            log: String::new(),
            commit: request.head_commit.clone(),
            created_at: OffsetDateTime::now_utc(),
        };
        assert!(matches!(
            GitMergeRequestRepository::insert_check(&*store, &check).await,
            Err(RepoError::NotFound)
        ));
        let diff = GitMergeRequestDiffDAO {
            id: Uuid::now_v7(),
            project_id: missing_project,
            merge_request_id: request.id,
            base_commit: "base".to_string(),
            head_commit: "head".to_string(),
            patch: String::new(),
            created_at: OffsetDateTime::now_utc(),
        };
        assert!(matches!(
            GitMergeRequestRepository::save_diff(&*store, &diff).await,
            Err(RepoError::NotFound)
        ));
        assert!(
            GitMergeRequestRepository::checks_at_commit(
                &*store,
                request.project_id,
                request.id,
                &check.commit,
            )
            .await
            .unwrap()
            .is_empty()
        );
        assert!(
            GitMergeRequestRepository::latest_diff(&*store, request.project_id, request.id)
                .await
                .unwrap()
                .is_none()
        );
    }

    /// `git_review_comments.id` is the primary key in Postgres; a second `add_comment` with an
    /// id that is already stored is a unique violation and reaches the caller as `Duplicate`,
    /// with the first row untouched. The memory store used to overwrite the row and report
    /// success, so the two backends disagreed on the very same call.
    #[tokio::test]
    async fn add_comment_rejects_a_duplicate_id() {
        let (store, request, thread) = store_with_thread().await;
        let stored = GitMergeRequestRepository::comments(&*store, request.project_id, request.id)
            .await
            .unwrap();
        assert_eq!(stored.len(), 1);
        let mut duplicate = draft_comment(&thread);
        duplicate.id = stored[0].id;
        duplicate.body = "overwrite the first comment".to_string();

        let result = GitMergeRequestRepository::add_comment(&*store, &duplicate).await;
        assert!(matches!(result, Err(RepoError::Duplicate(_))));

        let after = GitMergeRequestRepository::comments(&*store, request.project_id, request.id)
            .await
            .unwrap();
        assert_eq!(after.len(), 1, "the refused write must not add a row");
        assert_eq!(
            after[0].body, "Please fix this",
            "the stored comment must keep its body"
        );
    }

    /// `git_merge_request_checks.id` is the primary key in Postgres, so a second check with an
    /// id that is already stored is a unique violation that `map_write_error` reports as
    /// `Duplicate`. The memory store used `HashMap::insert` and answered `Ok`, which replaced
    /// another request's row without a word while `checks_at_commit` - the input of the
    /// approve/merge gate - silently lost it.
    #[tokio::test]
    async fn insert_check_rejects_a_duplicate_id() {
        let (store, request, _thread) = store_with_thread().await;
        let check = GitMergeRequestCheckDAO {
            id: Uuid::now_v7(),
            project_id: request.project_id,
            merge_request_id: request.id,
            kind: "test".to_string(),
            command: "cargo test".to_string(),
            exit_code: Some(0),
            summary: "all green".to_string(),
            log: String::new(),
            commit: request.head_commit.clone(),
            created_at: OffsetDateTime::now_utc(),
        };
        GitMergeRequestRepository::insert_check(&*store, &check)
            .await
            .unwrap();

        let other = merge_request(request.project_id);
        GitMergeRequestRepository::insert(&*store, &other)
            .await
            .unwrap();
        let mut duplicate = check.clone();
        duplicate.merge_request_id = other.id;
        duplicate.commit = other.head_commit.clone();
        duplicate.summary = "overwrite the first check".to_string();

        let result = GitMergeRequestRepository::insert_check(&*store, &duplicate).await;
        assert!(matches!(result, Err(RepoError::Duplicate(_))));

        let first = GitMergeRequestRepository::checks_at_commit(
            &*store,
            request.project_id,
            request.id,
            &check.commit,
        )
        .await
        .unwrap();
        assert_eq!(first.len(), 1, "the refused write must not move the row");
        assert_eq!(
            first[0].summary, "all green",
            "the stored check must keep its summary"
        );
        assert!(
            GitMergeRequestRepository::checks_at_commit(
                &*store,
                other.project_id,
                other.id,
                &duplicate.commit
            )
            .await
            .unwrap()
            .is_empty(),
            "the refused write must not appear under the other request"
        );
    }

    /// `git_merge_request_diffs.id` is the primary key in Postgres: reusing an id that belongs
    /// to another request is a unique violation, answered `Duplicate`, and the transaction
    /// rolls back. The memory store used to `retain` this request's old diff and then overwrite
    /// the other request's row by id - that request's `latest_diff` was gone with no error.
    #[tokio::test]
    async fn save_diff_rejects_a_duplicate_id() {
        let (store, request, _thread) = store_with_thread().await;
        let diff = GitMergeRequestDiffDAO {
            id: Uuid::now_v7(),
            project_id: request.project_id,
            merge_request_id: request.id,
            base_commit: "base".to_string(),
            head_commit: "head".to_string(),
            patch: "the first patch".to_string(),
            created_at: OffsetDateTime::now_utc(),
        };
        GitMergeRequestRepository::save_diff(&*store, &diff)
            .await
            .unwrap();

        let other = merge_request(request.project_id);
        GitMergeRequestRepository::insert(&*store, &other)
            .await
            .unwrap();
        let mut duplicate = diff.clone();
        duplicate.merge_request_id = other.id;
        duplicate.patch = "the other patch".to_string();

        let result = GitMergeRequestRepository::save_diff(&*store, &duplicate).await;
        assert!(matches!(result, Err(RepoError::Duplicate(_))));

        let first = GitMergeRequestRepository::latest_diff(&*store, request.project_id, request.id)
            .await
            .unwrap()
            .expect("the refused write must not take the first request's diff away");
        assert_eq!(first.id, diff.id);
        assert_eq!(first.patch, "the first patch");
        assert!(
            GitMergeRequestRepository::latest_diff(&*store, other.project_id, other.id)
                .await
                .unwrap()
                .is_none(),
            "the refused write must not become the other request's diff"
        );
    }
}
