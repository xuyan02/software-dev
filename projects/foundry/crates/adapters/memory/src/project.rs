//! `ProjectRepository` for `InMemoryStore`: the project row, its members and its cascade.

use crate::InMemoryStore;
use foundry_app::{ProjectFilter, ProjectRepository, RepoError};
use foundry_domain::{DomainEvent, Project, TaskDAO};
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
        self.task_links
            .write()
            .expect("lock poisoned")
            .delete_tasks(&task_ids);
        self.issues
            .write()
            .expect("lock poisoned")
            .retain(|_, issue| issue.project_id != id);
        // `arche_merge_requests.project_id references projects (id)` and
        // `arche_merge_requests.task_id references tasks (id)` are two independent foreign
        // keys, both `on delete cascade` (`0048_design_space_merge_requests.sql`, renamed to
        // `arche_merge_requests` in `0074`), and `MergeRequestRepository::insert` checks them
        // separately: a request may name this project while its task belongs to another one.
        // Postgres removes the project's tasks first, so that request goes with the task's
        // project too; filtering on `project_id` alone left it behind - readable by
        // `find_for_task` under the kept project while `get`/`list` on the removed one no
        // longer answered.
        self.merge_requests
            .write()
            .expect("lock poisoned")
            .retain(|_, request| request.project_id != id && !task_ids.contains(&request.task_id));
        // `git_merge_requests.task_id references tasks (id) on delete set null` (`0072`),
        // unlike the arche request's task column: a request naming this project goes with
        // `project_id`, while one whose task it names - the two are checked separately by
        // `GitMergeRequestRepository::insert` as well - stays without the task.
        let removed_git_requests: Vec<Uuid> = {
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
        // `git_review_threads.merge_request_id references git_merge_requests (id) on delete
        // cascade`, so a thread goes with the request it names even when its own
        // `project_id` points at another project (which `insert_thread` accepts: it checks
        // that the request and the thread's own project exist, not that the request is in
        // that project).
        let removed_threads: Vec<Uuid> = {
            let mut threads = self.git_review_threads.write().expect("lock poisoned");
            let removed = threads
                .values()
                .filter(|thread| {
                    thread.project_id == id
                        || removed_git_requests.contains(&thread.merge_request_id)
                })
                .map(|thread| thread.id)
                .collect::<Vec<_>>();
            threads.retain(|_, thread| {
                thread.project_id != id && !removed_git_requests.contains(&thread.merge_request_id)
            });
            removed
        };
        // `git_review_comments` cascades from its thread and from its request as well
        // (`0072`), and the checks and the diff cascade from the request: every one of them
        // also keeps the `project_id` filter, because each cascades from the project row too.
        self.git_review_comments
            .write()
            .expect("lock poisoned")
            .retain(|_, comment| {
                comment.project_id != id
                    && !removed_git_requests.contains(&comment.merge_request_id)
                    && !removed_threads.contains(&comment.thread_id)
            });
        self.git_merge_request_checks
            .write()
            .expect("lock poisoned")
            .retain(|_, check| {
                check.project_id != id && !removed_git_requests.contains(&check.merge_request_id)
            });
        self.git_merge_request_diffs
            .write()
            .expect("lock poisoned")
            .retain(|_, diff| {
                diff.project_id != id && !removed_git_requests.contains(&diff.merge_request_id)
            });
        // `code_comments.project_id references projects (id) on delete cascade` and
        // `code_comments.task_id references tasks (id) on delete cascade` are two independent
        // foreign keys (`0088_code_comments.sql`), and `insert_comment` checks them as such: a
        // comment may name this project while its task belongs to another one. Postgres
        // removes the project's tasks first, so such a comment goes with the task's project
        // too. Left behind, it stayed readable by id while every query that filters by task
        // (`list_threads`) or by project (`list_project_threads`) had lost it.
        //
        // `code_comment_replies.comment_id references code_comments (id) on delete cascade`:
        // the replies go with the comments this delete takes, not with the project they never
        // name.
        let removed_comments: Vec<Uuid> = {
            let mut comments = self.code_comments.write().expect("lock poisoned");
            let removed = comments
                .values()
                .filter(|comment| comment.project_id == id || task_ids.contains(&comment.task_id))
                .map(|comment| comment.id)
                .collect::<Vec<_>>();
            comments.retain(|_, comment| {
                comment.project_id != id && !task_ids.contains(&comment.task_id)
            });
            removed
        };
        self.code_comment_replies
            .write()
            .expect("lock poisoned")
            .retain(|_, reply| !removed_comments.contains(&reply.comment_id));
        // `file_quality_scores` is keyed by project and cascades from it as well
        // (`0089_file_quality_scores.sql`).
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
    use foundry_domain::{
        Account, AccountKind, AccountRole, GitMergeRequestDAO, GitMergeRequestStatus,
        GitReviewAnchor, GitReviewCommentDAO, GitReviewThreadDAO, GitReviewThreadStatus, Project,
        ProjectRole,
    };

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
            Project::new("Foundry", None, "git@example.com:test/repo.git", owner.id).unwrap();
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

    /// `code_comments` and `file_quality_scores` cascade from the project in Postgres
    /// (`0088_code_comments.sql`, `0089_file_quality_scores.sql`), and
    /// `code_comment_replies` cascades from the comment. The memory delete left all three
    /// behind: the comments were gone from every query (they filter by project or task) but
    /// still reachable by id, and a later project with the same id would have inherited them.
    #[tokio::test]
    async fn deleting_a_project_removes_its_code_comments_and_file_quality_scores() {
        use crate::code_comment::test_support::{draft_comment, draft_reply, store_with_task};
        use foundry_app::CodeCommentRepository;
        use foundry_domain::{CodeCommentScope, CodeCommentState};

        let (store, project, task, author) = store_with_task().await;
        let comment = draft_comment(&project, &task, &author);
        CodeCommentRepository::insert_comment(&store, &comment)
            .await
            .unwrap();
        let reply = draft_reply(&comment, &author);
        CodeCommentRepository::insert_reply(&store, &reply)
            .await
            .unwrap();
        store
            .file_quality_scores
            .write()
            .expect("lock poisoned")
            .insert((project.id, "a".repeat(40), 2), 7);

        ProjectRepository::delete(&store, project.id, project.version)
            .await
            .unwrap();

        assert!(
            CodeCommentRepository::get_comment(&store, comment.id)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            store
                .code_comment_replies
                .read()
                .expect("lock poisoned")
                .is_empty()
        );
        assert!(
            store
                .file_quality_scores
                .read()
                .expect("lock poisoned")
                .is_empty()
        );
        let threads = CodeCommentRepository::list_threads(
            &store,
            task.id,
            author.id,
            None,
            None,
            Some(CodeCommentState::Open),
            CodeCommentScope::All,
        )
        .await
        .unwrap();
        assert!(threads.is_empty());
    }

    /// `code_comments` carries two independent foreign keys - `project_id references
    /// projects (id)` and `task_id references tasks (id)`, both `on delete cascade`
    /// (`0088_code_comments.sql`) - so a comment may name one project while its task belongs
    /// to another. `insert_comment` checks the two columns separately, so that row can exist.
    /// Postgres deletes the project's tasks first and the comment goes with the task it names;
    /// filtering on `project_id` alone left it behind, readable by id while no listing could
    /// reach it.
    #[tokio::test]
    async fn deleting_a_project_removes_the_comments_of_its_tasks() {
        use crate::code_comment::test_support::{draft_comment, store_with_task};
        use foundry_app::CodeCommentRepository;

        let (store, removed, task, author) = store_with_task().await;
        let kept = Project::new("Kept", None, "git@example.com:test/kept.git", author.id).unwrap();
        ProjectRepository::insert(&store, &kept).await.unwrap();
        // `draft_comment` names `kept` as the comment's project and `task` as its task, and the
        // task belongs to `removed`: the two columns of the row point at different projects,
        // which is what `insert_comment` checks them separately for.
        let comment = draft_comment(&kept, &task, &author);
        CodeCommentRepository::insert_comment(&store, &comment)
            .await
            .unwrap();

        ProjectRepository::delete(&store, removed.id, removed.version)
            .await
            .unwrap();

        assert!(
            ProjectRepository::get(&store, kept.id)
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            CodeCommentRepository::get_comment(&store, comment.id)
                .await
                .unwrap()
                .is_none()
        );
    }

    fn review_owner() -> Account {
        Account::new(
            "alice",
            "Alice",
            AccountKind::Human,
            AccountRole::Member,
            None,
            Some("hash".to_string()),
        )
        .unwrap()
    }

    fn git_request(
        project_id: Uuid,
        task_id: Option<Uuid>,
        created_by: Uuid,
    ) -> GitMergeRequestDAO {
        let now = time::OffsetDateTime::now_utc();
        GitMergeRequestDAO {
            id: Uuid::now_v7(),
            project_id,
            task_id,
            title: "Review the removal".to_string(),
            description: String::new(),
            source_branch: "code/task".to_string(),
            target_branch: "master".to_string(),
            base_commit: "base".to_string(),
            head_commit: "head".to_string(),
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
        }
    }

    fn review_thread(
        request: &GitMergeRequestDAO,
        project_id: Uuid,
        author_id: Uuid,
    ) -> GitReviewThreadDAO {
        GitReviewThreadDAO {
            id: Uuid::now_v7(),
            project_id,
            merge_request_id: request.id,
            anchor_commit: request.head_commit.clone(),
            anchor: GitReviewAnchor::General,
            status: GitReviewThreadStatus::Open,
            author_kind: "human".to_string(),
            author_id,
            blocking: false,
            created_at: time::OffsetDateTime::now_utc(),
            resolved_by: None,
            resolved_at: None,
            resolution: None,
        }
    }

    fn review_comment(
        thread: &GitReviewThreadDAO,
        project_id: Uuid,
        author_id: Uuid,
    ) -> GitReviewCommentDAO {
        GitReviewCommentDAO {
            id: Uuid::now_v7(),
            project_id,
            merge_request_id: thread.merge_request_id,
            thread_id: thread.id,
            author_kind: "human".to_string(),
            author_id,
            body: "follows the request".to_string(),
            created_at: time::OffsetDateTime::now_utc(),
        }
    }

    /// `arche_merge_requests` carries two independent foreign keys - `project_id references
    /// projects (id) on delete cascade` and `task_id references tasks (id) on delete cascade` -
    /// and `git_merge_requests` names its task `on delete set null` (`0048`, `0072`), so a
    /// request may name one project while its task belongs to another. The insert calls of both
    /// repositories check the columns one at a time, so such rows exist. Postgres deletes the
    /// project's tasks first: the arche request goes with the task, the git request stays
    /// without it, and the requests of the deleted project take their threads, comments,
    /// checks and diff with them even when those rows name the kept project -
    /// `git_review_threads`/`git_review_comments`/`git_merge_request_checks`/
    /// `git_merge_request_diffs` all cascade from `merge_request_id`. Filtering on `project_id`
    /// alone left every one of them behind.
    #[tokio::test]
    async fn deleting_a_project_removes_the_requests_and_threads_of_its_tasks() {
        use foundry_app::{GitMergeRequestRepository, MergeRequestRepository, TaskRepository};
        use foundry_domain::{
            ArcheMergeRequestDAO, GitMergeRequestCheckDAO, GitMergeRequestDiffDAO, WorkflowId,
        };
        use time::OffsetDateTime;

        let store = InMemoryStore::new();
        let owner = review_owner();
        let kept = Project::new("Kept", None, "git@example.com:test/kept.git", owner.id).unwrap();
        let removed = Project::new(
            "Removed",
            None,
            "git@example.com:test/removed.git",
            owner.id,
        )
        .unwrap();
        ProjectRepository::insert(&store, &kept).await.unwrap();
        ProjectRepository::insert(&store, &removed).await.unwrap();
        let task = TaskDAO::new(
            removed.id,
            None,
            WorkflowId::new("project"),
            1,
            "Removed project goal",
            OffsetDateTime::now_utc(),
        );
        TaskRepository::insert(&store, &task, &[], &[])
            .await
            .unwrap();

        let now = OffsetDateTime::now_utc();
        // `(kept, removed's task)`: the arche request cascades from the task.
        let arche_request = ArcheMergeRequestDAO {
            id: Uuid::now_v7(),
            project_id: kept.id,
            title: "Merge the removal".to_string(),
            description: String::new(),
            source_branch: "code/task".to_string(),
            target_branch: "master".to_string(),
            source_commit: "a".repeat(64),
            target_commit: "b".repeat(64),
            task_id: task.id,
            merge_commit: None,
            approved_content_digest: None,
            approved_source_commit: None,
            approved_by: None,
            approved_at: None,
            created_by: owner.id,
            created_at: now,
            updated_at: now,
        };
        MergeRequestRepository::insert(&store, &arche_request)
            .await
            .unwrap();
        // `(kept, removed's task)` again, on the git side: this task column is
        // `on delete set null`, so the request stays.
        let kept_request = git_request(kept.id, Some(task.id), owner.id);
        GitMergeRequestRepository::insert(&store, &kept_request)
            .await
            .unwrap();
        // A request of `removed` whose thread, comment, check and diff all name `kept`: the
        // adapters check only that the request exists, as Postgres does behind `merge_request_id`.
        let removed_request = git_request(removed.id, None, owner.id);
        GitMergeRequestRepository::insert(&store, &removed_request)
            .await
            .unwrap();
        let thread = review_thread(&removed_request, kept.id, owner.id);
        let comment = review_comment(&thread, kept.id, owner.id);
        GitMergeRequestRepository::insert_thread(&store, &thread, &comment)
            .await
            .unwrap();
        let check = GitMergeRequestCheckDAO {
            id: Uuid::now_v7(),
            project_id: kept.id,
            merge_request_id: removed_request.id,
            kind: "test".to_string(),
            command: "cargo test".to_string(),
            exit_code: Some(0),
            summary: String::new(),
            log: String::new(),
            commit: removed_request.head_commit.clone(),
            created_at: now,
        };
        GitMergeRequestRepository::insert_check(&store, &check)
            .await
            .unwrap();
        let diff = GitMergeRequestDiffDAO {
            id: Uuid::now_v7(),
            project_id: kept.id,
            merge_request_id: removed_request.id,
            base_commit: "base".to_string(),
            head_commit: "head".to_string(),
            patch: String::new(),
            created_at: now,
        };
        GitMergeRequestRepository::save_diff(&store, &diff)
            .await
            .unwrap();

        ProjectRepository::delete(&store, removed.id, removed.version)
            .await
            .unwrap();

        assert!(
            ProjectRepository::get(&store, kept.id)
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            MergeRequestRepository::get(&store, kept.id, arche_request.id)
                .await
                .unwrap()
                .is_none(),
            "the arche request of a deleted task was left behind"
        );
        let stored_request = GitMergeRequestRepository::get(&store, kept.id, kept_request.id)
            .await
            .unwrap();
        assert!(
            stored_request.is_some(),
            "the git request naming the kept project was deleted with the task"
        );
        assert_eq!(
            stored_request.and_then(|request| request.task_id),
            None,
            "the git request of a deleted task kept its task id"
        );
        assert!(
            GitMergeRequestRepository::get(&store, kept.id, removed_request.id)
                .await
                .unwrap()
                .is_none(),
            "the git request of the deleted project was left behind"
        );
        assert!(
            GitMergeRequestRepository::thread(&store, kept.id, removed_request.id, thread.id)
                .await
                .unwrap()
                .is_none(),
            "the thread of the deleted project's request was left behind"
        );
        assert!(
            GitMergeRequestRepository::comments(&store, kept.id, removed_request.id)
                .await
                .unwrap()
                .is_empty(),
            "the comment of the deleted project's request was left behind"
        );
        assert!(
            GitMergeRequestRepository::checks_at_commit(
                &store,
                kept.id,
                removed_request.id,
                &removed_request.head_commit
            )
            .await
            .unwrap()
            .is_empty(),
            "the check of the deleted project's request was left behind"
        );
        assert!(
            GitMergeRequestRepository::latest_diff(&store, kept.id, removed_request.id)
                .await
                .unwrap()
                .is_none(),
            "the diff of the deleted project's request was left behind"
        );
    }

    /// `ProjectRepository::insert_with_root` stores a task row, so it asks the question
    /// `tasks.parent_id` asks before it writes one: a root task whose parent is not there is
    /// `NotFound` and one whose parent belongs to another project is `Invalid`. The refused call
    /// leaves neither row behind - this adapter removes the project row it had already written,
    /// Postgres rolls the transaction back. The memory adapter reaches the check through
    /// `InMemoryStore::write_task`; the Postgres adapter left this path to the two keys of 0086,
    /// where the two answers were one `foreign_key_violation`.
    #[tokio::test]
    async fn a_root_task_with_a_parent_the_project_cannot_hold_is_refused() {
        use foundry_app::TaskRepository;
        use foundry_domain::WorkflowId;
        use time::OffsetDateTime;

        let store = InMemoryStore::new();
        let owner = review_owner();
        let other =
            Project::new("Other", None, "git@example.com:test/other.git", owner.id).unwrap();
        ProjectRepository::insert(&store, &other).await.unwrap();
        let foreign_parent = TaskDAO::new(
            other.id,
            None,
            WorkflowId::new("project"),
            1,
            "Other project goal",
            OffsetDateTime::now_utc(),
        );
        TaskRepository::insert(&store, &foreign_parent, &[], &[])
            .await
            .unwrap();

        let missing_parent = Project::new(
            "Missing",
            None,
            "git@example.com:test/missing.git",
            owner.id,
        )
        .unwrap();
        let mut root = TaskDAO::new(
            missing_parent.id,
            Some(Uuid::now_v7()),
            WorkflowId::new("project"),
            1,
            "Project goal",
            OffsetDateTime::now_utc(),
        );
        root.state = foundry_domain::TaskState::Pending;
        assert!(matches!(
            ProjectRepository::insert_with_root(&store, &missing_parent, &root, &[]).await,
            Err(RepoError::NotFound)
        ));
        assert!(
            ProjectRepository::get(&store, missing_parent.id)
                .await
                .unwrap()
                .is_none(),
            "the project row of a refused root task was left behind"
        );
        assert!(
            !store.tasks.read().unwrap().contains(root.id),
            "the root task of a refused project was stored"
        );

        let foreign = Project::new(
            "Foreign",
            None,
            "git@example.com:test/foreign.git",
            owner.id,
        )
        .unwrap();
        let mut root = TaskDAO::new(
            foreign.id,
            Some(foreign_parent.id),
            WorkflowId::new("project"),
            1,
            "Project goal",
            OffsetDateTime::now_utc(),
        );
        root.state = foundry_domain::TaskState::Pending;
        assert!(matches!(
            ProjectRepository::insert_with_root(&store, &foreign, &root, &[]).await,
            Err(RepoError::Invalid(_))
        ));
        assert!(
            ProjectRepository::get(&store, foreign.id)
                .await
                .unwrap()
                .is_none(),
            "the project row of a refused root task was left behind"
        );
        assert!(
            !store.tasks.read().unwrap().contains(root.id),
            "the root task of a refused project was stored"
        );
    }
}
