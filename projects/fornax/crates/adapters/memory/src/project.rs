//! `ProjectRepository` for `InMemoryStore`: the project row, its members and its cascade.

use crate::InMemoryStore;
use fornax_app::{ProjectFilter, ProjectRepository, RepoError};
use fornax_domain::{DomainEvent, Project, TaskDAO};
use uuid::Uuid;

#[async_trait::async_trait]
impl ProjectRepository for InMemoryStore {
    async fn insert(&self, project: &Project) -> Result<(), RepoError> {
        let mut projects = self.projects.write().expect("lock poisoned");
        if projects.contains_key(&project.id) {
            return Err(RepoError::Duplicate(format!("project id {}", project.id)));
        }
        projects.insert(project.id, project.clone());
        Ok(())
    }

    async fn insert_with_root(
        &self,
        project: &Project,
        root: &TaskDAO,
        events: &[DomainEvent],
    ) -> Result<(), RepoError> {
        // The `projects` -> `tasks` lock pair of `task::write`, taken for writing because this
        // call stores the project row itself.
        let (mut projects, mut tasks) = self.lock_project_write_tasks();
        if projects.contains_key(&project.id) {
            return Err(RepoError::Duplicate(format!("project id {}", project.id)));
        }
        // The project row and its root task are stored together, as the Postgres adapter does
        // in one transaction (`insert_with_root`). The project is the one row the root task
        // points at that is not in `projects` yet - this call is what stores it - so it goes in
        // first, under the same `projects` write lock, and comes back out when the task is
        // refused: no reader can see either half on its own, and a refused call leaves the
        // store as it found it.
        projects.insert(project.id, project.clone());
        if let Err(error) = Self::write_task(&projects, &mut tasks, root, &[], events) {
            projects.remove(&project.id);
            return Err(error);
        }
        Ok(())
    }

    async fn save(&self, project: &Project, expected_version: u32) -> Result<(), RepoError> {
        let mut projects = self.projects.write().expect("lock poisoned");
        let stored = projects.get(&project.id).ok_or(RepoError::NotFound)?;
        if stored.version != expected_version {
            return Err(RepoError::Conflict {
                expected: expected_version,
                actual: stored.version,
            });
        }
        projects.insert(project.id, project.clone());
        Ok(())
    }

    async fn get(&self, id: Uuid) -> Result<Option<Project>, RepoError> {
        Ok(self
            .projects
            .read()
            .expect("lock poisoned")
            .get(&id)
            .cloned())
    }

    /// Delete a project row and every row scoped to it, in one critical section.
    ///
    /// The order of the write locks taken below is this crate's lock-order baseline:
    /// `projects` first, then `tasks`, `issue_task_relations`, `code_comment_task_relations`,
    /// `issues`, `merge_requests`, the `git_*` review tables (`git_merge_requests`,
    /// `git_review_threads`, `git_review_comments`, `git_merge_request_checks`,
    /// `git_merge_request_diffs`), `code_comments`, `code_comment_replies`,
    /// `file_quality_scores`, `quality`, `quality_history`, `triggers` and `trigger_runs` -
    /// the order the write paths that already hold `projects` take them, except that
    /// `code_comment_replies` follows `code_comments` because `insert_reply` takes only the
    /// comment lock. Every other per-project write takes its own lock after `projects` in that
    /// same relative order (see `task::write`, `quality.rs`, `trigger.rs`, `code_comment.rs`
    /// and `file_quality.rs`), so a delete and a write of one project serialize instead of
    /// deadlocking - and a deadlock here only shows under concurrency.
    ///
    /// A new store whose rows belong to a project is appended at the position its write path
    /// takes it: after `projects`, and before any lock the write path holds while it writes
    /// this one. A store that has no write path ordering against the others can go last, as
    /// long as it is still after `projects`; reversing any pair is what turns the
    /// serialization into a deadlock.
    async fn delete(&self, id: Uuid, expected_version: u32) -> Result<(), RepoError> {
        let mut projects = self.projects.write().expect("lock poisoned");
        let stored = projects.get(&id).ok_or(RepoError::NotFound)?;
        if stored.version != expected_version {
            return Err(RepoError::Conflict {
                expected: expected_version,
                actual: stored.version,
            });
        }

        let task_ids = self
            .tasks
            .write()
            .expect("lock poisoned")
            .delete_project(id);
        self.issue_task_relations
            .write()
            .expect("lock poisoned")
            .retain(|relation| !task_ids.contains(&relation.task_id));
        self.code_comment_task_relations
            .write()
            .expect("lock poisoned")
            .retain(|relation| !task_ids.contains(&relation.task_id));
        self.issues
            .write()
            .expect("lock poisoned")
            .retain(|_, issue| issue.project_id != id);
        // `arche_merge_requests` has two independent cascades in 0048: `project_id ...
        // references projects (id) on delete cascade` and `task_id ... references tasks (id)
        // on delete cascade`. The project's own requests go, and so do the requests of other
        // projects that name one of the tasks deleted above - the two keys are not tied
        // together, so a request of another project may sit on one of this project's tasks.
        // Retaining by `project_id` alone left those rows pointing at a deleted task.
        self.merge_requests
            .write()
            .expect("lock poisoned")
            .retain(|_, request| request.project_id != id && !task_ids.contains(&request.task_id));
        // `git_merge_requests.task_id ... references tasks (id) on delete set null` (0072): a
        // request of another project that names a task deleted here keeps its row, with the
        // task it pointed at cleared; the id used to stay behind pointing at the deleted task.
        let removed_requests: Vec<Uuid> = {
            let mut requests = self.git_merge_requests.write().expect("lock poisoned");
            let removed = requests
                .values()
                .filter(|request| request.project_id == id)
                .map(|request| request.id)
                .collect::<Vec<_>>();
            requests.retain(|_, request| request.project_id != id);
            for request in requests.values_mut() {
                if request
                    .task_id
                    .is_some_and(|task_id| task_ids.contains(&task_id))
                {
                    request.task_id = None;
                }
            }
            removed
        };
        // The second parent of the four tables below cascades too (`0072_git_merge_requests.sql`):
        // `git_review_threads.merge_request_id`, `git_review_comments.merge_request_id`,
        // `git_review_comments.thread_id`, `git_merge_request_checks.merge_request_id` and
        // `git_merge_request_diffs.merge_request_id` all reference a row on delete cascade. A
        // thread of another project may name this project's merge request (the two keys are
        // independent), and deleting the request in Postgres takes that thread and its comments
        // with it. Retaining by `project_id` alone left those rows pointing at a request that was
        // no longer there, and `threads`/`comments`/checks/diffs still returned them.
        let removed_threads: Vec<Uuid> = {
            let mut threads = self.git_review_threads.write().expect("lock poisoned");
            let removed = threads
                .values()
                .filter(|thread| {
                    thread.project_id == id || removed_requests.contains(&thread.merge_request_id)
                })
                .map(|thread| thread.id)
                .collect::<Vec<_>>();
            threads.retain(|_, thread| {
                thread.project_id != id && !removed_requests.contains(&thread.merge_request_id)
            });
            removed
        };
        self.git_review_comments
            .write()
            .expect("lock poisoned")
            .retain(|_, comment| {
                comment.project_id != id
                    && !removed_requests.contains(&comment.merge_request_id)
                    && !removed_threads.contains(&comment.thread_id)
            });
        self.git_merge_request_checks
            .write()
            .expect("lock poisoned")
            .retain(|_, check| {
                check.project_id != id && !removed_requests.contains(&check.merge_request_id)
            });
        self.git_merge_request_diffs
            .write()
            .expect("lock poisoned")
            .retain(|_, diff| {
                diff.project_id != id && !removed_requests.contains(&diff.merge_request_id)
            });
        // `code_comments`, their replies and `file_quality_scores` are project-scoped rows that
        // cascade in Postgres (`migrations/0088_code_comments.sql`: `project_id ... references
        // projects (id) on delete cascade` and `code_comment_replies.comment_id ... references
        // code_comments (id) on delete cascade`; `migrations/0089_file_quality_scores.sql`:
        // `project_id ... references projects (id) on delete cascade`). Left behind, a deleted
        // project's threads stayed readable (`get_thread`/`list_threads` only need the comment
        // row) and its scores stayed in the store for the life of the process, since
        // `retain_file_quality_scores` only prunes by blob and no other path reclaims them.
        //
        // Comments are branch-scoped, not owned by a task; the relations that named the deleted
        // tasks are cleared above, with the other relation rows.
        let removed_comments: Vec<Uuid> = {
            let mut comments = self.code_comments.write().expect("lock poisoned");
            let removed = comments
                .values()
                .filter(|comment| comment.project_id == id)
                .map(|comment| comment.id)
                .collect::<Vec<_>>();
            comments.retain(|_, comment| comment.project_id != id);
            removed
        };
        self.code_comment_replies
            .write()
            .expect("lock poisoned")
            .retain(|_, reply| !removed_comments.contains(&reply.comment_id));
        self.file_quality_scores
            .write()
            .expect("lock poisoned")
            .retain(|(project_id, _, _), _| *project_id != id);
        self.quality.write().expect("lock poisoned").remove(&id);
        self.quality_history
            .write()
            .expect("lock poisoned")
            .retain(|entry| entry.project_id != id);
        // Triggers and their runs belong to the project as well - Postgres gets this from
        // `on delete cascade`. A left-behind trigger stays due forever: `list_due` keeps
        // selecting it, `run_trigger` fails on the missing project, and `next_run_at` is
        // only advanced on success, so every scheduler tick retried it without a trace.
        let removed_triggers: Vec<Uuid> = {
            let mut triggers = self.triggers.write().expect("lock poisoned");
            let removed = triggers
                .iter()
                .filter(|trigger| trigger.project_id == id)
                .map(|trigger| trigger.id)
                .collect::<Vec<_>>();
            triggers.retain(|trigger| trigger.project_id != id);
            removed
        };
        self.trigger_runs
            .write()
            .expect("lock poisoned")
            .retain(|run| !removed_triggers.contains(&run.trigger_id));
        projects.remove(&id);
        Ok(())
    }

    async fn list(&self, filter: ProjectFilter) -> Result<Vec<Project>, RepoError> {
        let projects = self.projects.read().expect("lock poisoned");
        let mut result: Vec<Project> = projects
            .values()
            .filter(|project| {
                filter.status.is_none_or(|status| project.status == status)
                    && filter
                        .member
                        .is_none_or(|account_id| project.member(account_id).is_some())
                    && filter.text.as_ref().is_none_or(|text| {
                        let needle = text.to_lowercase();
                        project.name.to_lowercase().contains(&needle)
                    })
            })
            .cloned()
            .collect();
        result.sort_by_key(|project| project.created_at);
        Ok(crate::page::window(result, filter.offset, filter.limit))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::InMemoryStore;
    use fornax_domain::{Account, AccountKind, AccountRole, Project, ProjectRole};

    #[tokio::test]
    async fn project_membership_is_persisted() {
        let store = InMemoryStore::new();
        let owner = Account::new(
            "alice",
            "Alice",
            AccountKind::Human,
            AccountRole::Member,
            None,
            Some("hash".to_string()),
        )
        .unwrap();
        let project =
            Project::new("Fornax", None, "git@example.com:test/repo.git", owner.id).unwrap();
        ProjectRepository::insert(&store, &project).await.unwrap();
        let loaded = ProjectRepository::get(&store, project.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(loaded.role_of(owner.id), Some(ProjectRole::Owner));
    }

    #[tokio::test]
    async fn project_list_filters_by_member_in_the_query() {
        let store = InMemoryStore::new();
        let alice = Account::new(
            "alice",
            "Alice",
            AccountKind::Human,
            AccountRole::Member,
            None,
            Some("hash".to_string()),
        )
        .unwrap();
        let bob = Account::new(
            "bob",
            "Bob",
            AccountKind::Human,
            AccountRole::Member,
            None,
            Some("hash".to_string()),
        )
        .unwrap();
        let hers = Project::new("Hers", None, "git@example.com:a/hers.git", alice.id).unwrap();
        let his = Project::new("His", None, "git@example.com:b/his.git", bob.id).unwrap();
        ProjectRepository::insert(&store, &hers).await.unwrap();
        ProjectRepository::insert(&store, &his).await.unwrap();

        // `ProjectService::list_visible` filters on membership; asking the adapter for the
        // member keeps the rows read tied to the projects that member can see.
        let hers_only = ProjectRepository::list(
            &store,
            ProjectFilter {
                member: Some(bob.id),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(hers_only.len(), 1);
        assert_eq!(hers_only[0].id, his.id);

        let both = ProjectRepository::list(
            &store,
            ProjectFilter {
                limit: Some(1),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(both.len(), 1);
    }

    /// A duplicate project id is a conflict, like every other duplicate primary key in the crate.
    ///
    /// The account module used to assert this too, under a test about handles: `projects.id` is a
    /// primary key in Postgres and its 23505 is `RepoError::Duplicate` here as well, but the rule
    /// belongs to this aggregate.
    #[tokio::test]
    async fn a_duplicate_project_id_is_rejected() {
        let store = InMemoryStore::new();
        let owner = Account::new(
            "alice",
            "Alice",
            AccountKind::Human,
            AccountRole::Member,
            None,
            Some("hash".to_string()),
        )
        .unwrap();
        let project =
            Project::new("Fornax", None, "git@example.com:test/repo.git", owner.id).unwrap();
        ProjectRepository::insert(&store, &project).await.unwrap();
        assert!(matches!(
            ProjectRepository::insert(&store, &project).await,
            Err(RepoError::Duplicate(_))
        ));
    }
}

#[cfg(test)]
mod cascade_tests {
    use super::*;
    use crate::InMemoryStore;
    use fornax_app::{
        AccountRepository, CodeCommentRepository, FileQualityScoreRepository,
        GitMergeRequestRepository, ProjectRepository, TaskRepository,
    };
    use fornax_domain::{
        Account, AccountKind, AccountRole, CodeCommentDAO, CodeCommentReplyDAO, CodeCommentScope,
        CodeCommentState, GitMergeRequestCheckDAO, GitMergeRequestDAO, GitMergeRequestDiffDAO,
        GitMergeRequestStatus, GitReviewAnchor, GitReviewCommentDAO, GitReviewSide,
        GitReviewThreadDAO, GitReviewThreadStatus, Project, TaskDAO, WorkflowId,
    };
    use time::OffsetDateTime;

    /// Deleting a project takes every row scoped to it, including the ones that only exist
    /// because Postgres cascades them.
    ///
    /// `code_comments` (and through it `code_comment_replies`) and `file_quality_scores` are
    /// `references projects (id) on delete cascade` in `migrations/0088_code_comments.sql` and
    /// `migrations/0089_file_quality_scores.sql`. The in-memory delete cleared the other tables
    /// by hand and missed these three: a deleted project's threads stayed readable through
    /// `get_thread` and its scores stayed in the store for the life of the process.
    #[tokio::test]
    async fn deleting_a_project_takes_its_code_comments_replies_and_file_quality_scores() {
        let store = InMemoryStore::new();
        let author = Account::new(
            "reviewer",
            "Reviewer",
            AccountKind::Human,
            AccountRole::Member,
            None,
            Some("hash".to_string()),
        )
        .unwrap();
        AccountRepository::insert(&store, &author, &[])
            .await
            .unwrap();
        let project =
            Project::new("Fornax", None, "git@example.com:test/repo.git", author.id).unwrap();
        let task = TaskDAO::new(
            project.id,
            None,
            WorkflowId::new("development_iteration"),
            1,
            "iteration".to_string(),
            OffsetDateTime::now_utc(),
        );
        ProjectRepository::insert_with_root(&store, &project, &task, &[])
            .await
            .unwrap();

        let now = OffsetDateTime::now_utc();
        let comment = CodeCommentDAO {
            id: Uuid::now_v7(),
            project_id: project.id,
            branch: "code/task-1".to_string(),
            path: "src/login.rs".to_string(),
            line: 12,
            body: "This branch drops the error path.".to_string(),
            author_id: author.id,
            author_kind: "human".to_string(),
            state: CodeCommentState::Open,
            created_at: now,
            updated_at: now,
            resolved_by: None,
            resolved_at: None,
            closed_by: None,
            closed_at: None,
        };
        store.insert_comment(&comment).await.unwrap();
        store
            .insert_reply(&CodeCommentReplyDAO {
                id: Uuid::now_v7(),
                comment_id: comment.id,
                author_id: author.id,
                author_kind: "human".to_string(),
                body: "Fixed.".to_string(),
                created_at: now,
            })
            .await
            .unwrap();
        let blob = "a".repeat(40);
        store
            .award_file_quality_scores(project.id, 1, std::slice::from_ref(&blob))
            .await
            .unwrap();
        assert!(store.get_thread(comment.id).await.unwrap().is_some());

        ProjectRepository::delete(&store, project.id, project.version)
            .await
            .expect("the project is deleted");

        assert!(
            store.get_thread(comment.id).await.unwrap().is_none(),
            "a deleted project's review thread is still readable"
        );
        assert!(
            store
                .list_threads(
                    project.id,
                    author.id,
                    "code/task-1",
                    None,
                    None,
                    CodeCommentScope::All,
                )
                .await
                .unwrap()
                .is_empty(),
            "a deleted project's review threads are still listed"
        );
        assert!(
            store.code_comment_replies.read().unwrap().is_empty(),
            "a deleted project's comment replies stayed in the store"
        );
        assert!(
            store.file_quality_scores.read().unwrap().is_empty(),
            "a deleted project's file quality scores stayed in the store"
        );
        assert!(
            store
                .file_quality_scores(project.id, None, std::slice::from_ref(&blob))
                .await
                .unwrap()
                .is_empty()
        );
        // The task delete ran too: a project delete that leaves its tasks behind would keep
        // the task's row and the relation rows that still name it.
        assert!(
            TaskRepository::get(&store, task.id)
                .await
                .unwrap()
                .is_none(),
            "a deleted project's task stayed in the store"
        );
    }

    /// The four git review tables have a second cascading parent in `0072_git_merge_requests.sql`:
    /// `git_review_threads.merge_request_id`, `git_review_comments.merge_request_id`,
    /// `git_review_comments.thread_id`, `git_merge_request_checks.merge_request_id` and
    /// `git_merge_request_diffs.merge_request_id` all reference a row `on delete cascade`.
    ///
    /// The two keys are independent, so a thread of project B may name project A's merge
    /// request. Deleting project A takes that request, and in Postgres the thread and its
    /// comments go with it. The in-memory delete only matched `project_id`, so they stayed,
    /// still pointing at a request that was no longer there.
    #[tokio::test]
    async fn deleting_a_project_takes_the_review_rows_that_name_its_merge_requests() {
        let store = InMemoryStore::new();
        let owner = Account::new(
            "reviewer",
            "Reviewer",
            AccountKind::Human,
            AccountRole::Member,
            None,
            Some("hash".to_string()),
        )
        .unwrap();
        AccountRepository::insert(&store, &owner, &[])
            .await
            .unwrap();
        let project_a = Project::new("A", None, "git@example.com:test/a.git", owner.id).unwrap();
        let project_b = Project::new("B", None, "git@example.com:test/b.git", owner.id).unwrap();
        ProjectRepository::insert(&store, &project_a).await.unwrap();
        ProjectRepository::insert(&store, &project_b).await.unwrap();

        let merge_request = |project_id: Uuid, branch: &str| {
            let now = OffsetDateTime::now_utc();
            GitMergeRequestDAO {
                id: Uuid::now_v7(),
                project_id,
                task_id: None,
                title: "Code: fix login".to_string(),
                description: String::new(),
                source_branch: branch.to_string(),
                target_branch: "main".to_string(),
                base_commit: "a".repeat(64),
                head_commit: "b".repeat(64),
                status: GitMergeRequestStatus::Open,
                created_by: owner.id,
                created_at: now,
                updated_at: now,
                approved_by: None,
                approved_at: None,
                merge_commit: None,
                merged_by: None,
                merged_at: None,
                delivery_url: None,
            }
        };
        let request_a = merge_request(project_a.id, "code/task-a");
        let request_b = merge_request(project_b.id, "code/task-b");
        GitMergeRequestRepository::insert(&store, &request_a)
            .await
            .unwrap();
        GitMergeRequestRepository::insert(&store, &request_b)
            .await
            .unwrap();

        let review_thread = |project_id: Uuid, merge_request_id: Uuid| GitReviewThreadDAO {
            id: Uuid::now_v7(),
            project_id,
            merge_request_id,
            anchor_commit: "b".repeat(64),
            anchor: GitReviewAnchor::FileLine {
                path: "src/login.rs".to_string(),
                line: 12,
                side: GitReviewSide::Head,
                blob_sha: "c".repeat(64),
            },
            status: GitReviewThreadStatus::Open,
            author_kind: "human".to_string(),
            author_id: owner.id,
            blocking: false,
            created_at: OffsetDateTime::now_utc(),
            resolved_by: None,
            resolved_at: None,
            resolution: None,
        };
        let review_comment = |thread: &GitReviewThreadDAO, body: &str| GitReviewCommentDAO {
            id: Uuid::now_v7(),
            project_id: thread.project_id,
            merge_request_id: thread.merge_request_id,
            thread_id: thread.id,
            author_kind: "human".to_string(),
            author_id: owner.id,
            body: body.to_string(),
            created_at: OffsetDateTime::now_utc(),
        };

        // A thread of project B that names project A's request, and one of project B's own.
        let on_a_request = review_thread(project_b.id, request_a.id);
        let on_a_comment = review_comment(&on_a_request, "A review of project A's request.");
        store
            .insert_thread(&on_a_request, &on_a_comment)
            .await
            .unwrap();
        let own_thread = review_thread(project_b.id, request_b.id);
        let own_comment = review_comment(&own_thread, "A review of project B's request.");
        store
            .insert_thread(&own_thread, &own_comment)
            .await
            .unwrap();

        let check_on_a_request = GitMergeRequestCheckDAO {
            id: Uuid::now_v7(),
            project_id: project_b.id,
            merge_request_id: request_a.id,
            kind: "test".to_string(),
            command: "cargo test".to_string(),
            exit_code: Some(0),
            summary: "ok".to_string(),
            log: String::new(),
            commit: "b".repeat(64),
            created_at: OffsetDateTime::now_utc(),
        };
        store.insert_check(&check_on_a_request).await.unwrap();
        let diff_on_a_request = GitMergeRequestDiffDAO {
            id: Uuid::now_v7(),
            project_id: project_b.id,
            merge_request_id: request_a.id,
            base_commit: "a".repeat(64),
            head_commit: "b".repeat(64),
            patch: "a patch".to_string(),
            created_at: OffsetDateTime::now_utc(),
        };
        store.save_diff(&diff_on_a_request).await.unwrap();

        ProjectRepository::delete(&store, project_a.id, project_a.version)
            .await
            .expect("project A is deleted");

        assert!(
            !store
                .git_merge_requests
                .read()
                .unwrap()
                .contains_key(&request_a.id),
            "the deleted project's merge request stayed"
        );
        assert!(
            store
                .git_merge_requests
                .read()
                .unwrap()
                .contains_key(&request_b.id),
            "the other project's merge request was deleted"
        );
        assert!(
            !store
                .git_review_threads
                .read()
                .unwrap()
                .contains_key(&on_a_request.id),
            "a thread naming the deleted project's merge request stayed in the store"
        );
        assert!(
            !store
                .git_review_comments
                .read()
                .unwrap()
                .contains_key(&on_a_comment.id),
            "a comment of such a thread stayed in the store"
        );
        assert!(
            !store
                .git_merge_request_checks
                .read()
                .unwrap()
                .contains_key(&check_on_a_request.id),
            "a check naming the deleted project's merge request stayed in the store"
        );
        assert!(
            !store
                .git_merge_request_diffs
                .read()
                .unwrap()
                .contains_key(&diff_on_a_request.id),
            "a diff naming the deleted project's merge request stayed in the store"
        );
        assert!(
            store
                .git_review_threads
                .read()
                .unwrap()
                .contains_key(&own_thread.id),
            "the other project's own thread was deleted"
        );
        assert!(
            store
                .git_review_comments
                .read()
                .unwrap()
                .contains_key(&own_comment.id),
            "the other project's own comment was deleted"
        );
    }
}
