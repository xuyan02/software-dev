//! In-memory persistence for Git merge requests.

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
        // `git_review_threads.merge_request_id` is a foreign key in Postgres
        // (`0072_git_merge_requests.sql`), and it cascades: a merge request row that is gone
        // takes its threads with it. Checked here under the same critical section that stores
        // the thread, so a delete of the merge request cannot land in between.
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
        threads.insert(thread.id, thread.clone());
        self.git_review_comments
            .write()
            .expect("lock poisoned")
            .insert(comment.id, comment.clone());
        Ok(())
    }

    async fn add_comment(&self, comment: &GitReviewCommentDAO) -> Result<bool, RepoError> {
        // The check and the write are one critical section: as two separate lock acquisitions
        // a `resolve_thread` (or a merge request delete, which drops the thread) could land
        // between them and leave a comment whose thread was gone - the foreign key
        // `git_review_comments.thread_id ... references git_review_threads (id)` rejects that
        // write in Postgres.
        let mut comments = self.git_review_comments.write().expect("lock poisoned");
        let threads = self.git_review_threads.read().expect("lock poisoned");
        let belongs = threads.get(&comment.thread_id).is_some_and(|thread| {
            thread.project_id == comment.project_id
                && thread.merge_request_id == comment.merge_request_id
                && thread.status == GitReviewThreadStatus::Open
        });
        if !belongs {
            return Ok(false);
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
        // `git_merge_request_checks.merge_request_id` is a cascading foreign key in Postgres,
        // so a check cannot outlive its merge request.
        let requests = self.git_merge_requests.read().expect("lock poisoned");
        if !requests.contains_key(&check.merge_request_id) {
            return Err(RepoError::NotFound);
        }
        self.git_merge_request_checks
            .write()
            .expect("lock poisoned")
            .insert(check.id, check.clone());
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
        // Same cascading foreign key as the checks: a diff belongs to a merge request row.
        let requests = self.git_merge_requests.read().expect("lock poisoned");
        if !requests.contains_key(&diff.merge_request_id) {
            return Err(RepoError::NotFound);
        }
        // One diff per merge request, like the Postgres adapter's delete-and-insert: the
        // stored diff is the current review object, and `latest_diff` is the only reader.
        let mut diffs = self.git_merge_request_diffs.write().expect("lock poisoned");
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
