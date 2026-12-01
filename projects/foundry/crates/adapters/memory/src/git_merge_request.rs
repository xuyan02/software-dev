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

    async fn find_for_task(
        &self,
        project_id: Uuid,
        task_id: Uuid,
    ) -> Result<Option<GitMergeRequestDAO>, RepoError> {
        Ok(self
            .git_merge_requests
            .read()
            .expect("lock poisoned")
            .values()
            .find(|request| request.project_id == project_id && request.task_id == Some(task_id))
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

    async fn delete(&self, project_id: Uuid, id: Uuid) -> Result<bool, RepoError> {
        let removed = {
            let mut requests = self.git_merge_requests.write().expect("lock poisoned");
            if requests
                .get(&id)
                .is_some_and(|request| request.project_id == project_id)
            {
                requests.remove(&id);
                true
            } else {
                false
            }
        };
        if removed {
            self.git_review_threads
                .write()
                .expect("lock poisoned")
                .retain(|_, thread| {
                    !(thread.project_id == project_id && thread.merge_request_id == id)
                });
            self.git_review_comments
                .write()
                .expect("lock poisoned")
                .retain(|_, comment| {
                    !(comment.project_id == project_id && comment.merge_request_id == id)
                });
            self.git_merge_request_checks
                .write()
                .expect("lock poisoned")
                .retain(|_, check| {
                    !(check.project_id == project_id && check.merge_request_id == id)
                });
            self.git_merge_request_diffs
                .write()
                .expect("lock poisoned")
                .retain(|_, diff| !(diff.project_id == project_id && diff.merge_request_id == id));
            self.git_merge_request_revisions
                .write()
                .expect("lock poisoned")
                .retain(|revision| {
                    !(revision.project_id == project_id && revision.merge_request_id == id)
                });
        }
        Ok(removed)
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
        let mut revisions = self
            .git_merge_request_revisions
            .write()
            .expect("lock poisoned");
        let next = revisions
            .iter()
            .filter(|revision| revision.project_id == project_id && revision.merge_request_id == id)
            .map(|revision| revision.revision)
            .max()
            .unwrap_or(0)
            + 1;
        let revision = GitMergeRequestRevisionDAO {
            id: Uuid::now_v7(),
            project_id,
            merge_request_id: id,
            revision: next,
            base_commit: base_commit.to_string(),
            head_commit: head_commit.to_string(),
            patch: patch.to_string(),
            created_at: now,
        };
        revisions.push(revision.clone());
        Ok(revision)
    }

    async fn list_revisions(
        &self,
        project_id: Uuid,
        id: Uuid,
    ) -> Result<Vec<GitMergeRequestRevisionDAO>, RepoError> {
        let mut revisions: Vec<GitMergeRequestRevisionDAO> = self
            .git_merge_request_revisions
            .read()
            .expect("lock poisoned")
            .iter()
            .filter(|revision| revision.project_id == project_id && revision.merge_request_id == id)
            .cloned()
            .collect();
        revisions.sort_by_key(|revision| revision.revision);
        Ok(revisions)
    }

    async fn revision(
        &self,
        project_id: Uuid,
        id: Uuid,
        revision: u32,
    ) -> Result<Option<GitMergeRequestRevisionDAO>, RepoError> {
        Ok(self
            .git_merge_request_revisions
            .read()
            .expect("lock poisoned")
            .iter()
            .find(|candidate| {
                candidate.project_id == project_id
                    && candidate.merge_request_id == id
                    && candidate.revision == revision
            })
            .cloned())
    }

    async fn set_revision_patch(
        &self,
        project_id: Uuid,
        id: Uuid,
        head_commit: &str,
        patch: &str,
    ) -> Result<bool, RepoError> {
        let mut revisions = self
            .git_merge_request_revisions
            .write()
            .expect("lock poisoned");
        let mut updated = false;
        for revision in revisions.iter_mut() {
            if revision.project_id == project_id
                && revision.merge_request_id == id
                && revision.head_commit == head_commit
            {
                revision.patch = patch.to_string();
                updated = true;
            }
        }
        Ok(updated)
    }

    async fn update_head(
        &self,
        project_id: Uuid,
        id: Uuid,
        base_commit: &str,
        head_commit: &str,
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
        request.base_commit = base_commit.to_string();
        request.head_commit = head_commit.to_string();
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
        request.status = GitMergeRequestStatus::Merged;
        request.updated_at = now;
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
        let mut threads = self.git_review_threads.write().expect("lock poisoned");
        if threads.contains_key(&thread.id) {
            return Err(RepoError::Duplicate(format!(
                "git review thread {}",
                thread.id
            )));
        }
        threads.insert(thread.id, thread.clone());
        drop(threads);
        self.git_review_comments
            .write()
            .expect("lock poisoned")
            .insert(comment.id, comment.clone());
        Ok(())
    }

    async fn add_comment(&self, comment: &GitReviewCommentDAO) -> Result<bool, RepoError> {
        let belongs = self
            .git_review_threads
            .read()
            .expect("lock poisoned")
            .get(&comment.thread_id)
            .is_some_and(|thread| {
                thread.project_id == comment.project_id
                    && thread.merge_request_id == comment.merge_request_id
                    && thread.status == GitReviewThreadStatus::Open
            });
        if !belongs {
            return Ok(false);
        }
        self.git_review_comments
            .write()
            .expect("lock poisoned")
            .insert(comment.id, comment.clone());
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
        self.git_merge_request_checks
            .write()
            .expect("lock poisoned")
            .insert(check.id, check.clone());
        Ok(())
    }

    async fn checks(
        &self,
        project_id: Uuid,
        merge_request_id: Uuid,
    ) -> Result<Vec<GitMergeRequestCheckDAO>, RepoError> {
        let mut checks: Vec<GitMergeRequestCheckDAO> = self
            .git_merge_request_checks
            .read()
            .expect("lock poisoned")
            .values()
            .filter(|check| {
                check.project_id == project_id && check.merge_request_id == merge_request_id
            })
            .cloned()
            .collect();
        checks.sort_by_key(|check| check.created_at);
        Ok(checks)
    }

    async fn save_diff(&self, diff: &GitMergeRequestDiffDAO) -> Result<(), RepoError> {
        self.git_merge_request_diffs
            .write()
            .expect("lock poisoned")
            .insert(diff.id, diff.clone());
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
