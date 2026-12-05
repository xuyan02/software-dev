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
        self.merge_requests
            .write()
            .expect("lock poisoned")
            .retain(|_, request| request.project_id != id);
        self.git_merge_requests
            .write()
            .expect("lock poisoned")
            .retain(|_, request| request.project_id != id);
        self.git_review_threads
            .write()
            .expect("lock poisoned")
            .retain(|_, thread| thread.project_id != id);
        self.git_review_comments
            .write()
            .expect("lock poisoned")
            .retain(|_, comment| comment.project_id != id);
        self.git_merge_request_checks
            .write()
            .expect("lock poisoned")
            .retain(|_, check| check.project_id != id);
        self.git_merge_request_diffs
            .write()
            .expect("lock poisoned")
            .retain(|_, diff| diff.project_id != id);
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
    use foundry_domain::{Account, AccountKind, AccountRole, Project, ProjectRole};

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
}
