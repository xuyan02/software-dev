//! `IssueRepository` for `InMemoryStore`: issue rows and the project row they point at.

use crate::InMemoryStore;
use fornax_app::{IssueFilter, IssueRepository, RepoError};
use fornax_domain::{DomainEvent, Issue, IssueComment};
use uuid::Uuid;

#[async_trait::async_trait]
impl IssueRepository for InMemoryStore {
    async fn insert(&self, issue: &Issue) -> Result<(), RepoError> {
        // An issue points at its project - `issues.project_id references projects (id)` in
        // `migrations/0002_issues.sql` - so the project row is re-checked under the write that
        // stores the issue, in the `projects` -> `issues` order `ProjectRepository::delete`
        // takes the same two locks in. Without it, `IssueService::create` (which checks the
        // project and the member role and then writes) let a `DELETE /projects/{id}` land in
        // between: the issue was stored after `delete` had already run its `issues.retain`, so
        // the row pointed at a project that no longer existed. `list` needs a live project id
        // to reach it and `delete` does not run twice, so no entry point could read or clean it
        // again, while `save`/`transition` kept writing to the orphan they can still find by
        // id. Postgres answers the same request with a foreign-key error and stores nothing.
        let projects = self.projects.read().expect("lock poisoned");
        let mut issues = self.issues.write().expect("lock poisoned");
        if !projects.contains_key(&issue.project_id) {
            return Err(RepoError::NotFound);
        }
        // `issues.id` is a primary key in Postgres, and a duplicate comes back as SQLSTATE
        // 23505, which `map_write_error` maps to `RepoError::Duplicate` (a 409, not a 500).
        if issues.contains_key(&issue.id) {
            return Err(RepoError::Duplicate(format!("issue {}", issue.id)));
        }
        issues.insert(issue.id, issue.clone());
        Ok(())
    }

    async fn save(&self, issue: &Issue, expected_version: u32) -> Result<(), RepoError> {
        // The same re-check as `insert`, under the same locks and in the same order: an update
        // of an issue whose project row is gone is an update of a row the project delete should
        // have taken with it (both adapters delete a project's issues), so the issue is
        // `NotFound` here instead of being written back as an orphan.
        let projects = self.projects.read().expect("lock poisoned");
        let mut issues = self.issues.write().expect("lock poisoned");
        if !projects.contains_key(&issue.project_id) {
            return Err(RepoError::NotFound);
        }
        let stored = issues.get(&issue.id).ok_or(RepoError::NotFound)?;
        if stored.version != expected_version {
            return Err(RepoError::Conflict {
                expected: expected_version,
                actual: stored.version,
            });
        }
        issues.insert(issue.id, issue.clone());
        Ok(())
    }

    async fn get(&self, id: Uuid) -> Result<Option<Issue>, RepoError> {
        Ok(self.issues.read().expect("lock poisoned").get(&id).cloned())
    }

    async fn add_comment(
        &self,
        issue_id: Uuid,
        comment: &IssueComment,
        expected_version: u32,
        events: &[DomainEvent],
    ) -> Result<(), RepoError> {
        // Same checks as `save` (the project row and the caller's version), but the write
        // appends the one comment instead of replacing the aggregate, and the events of that
        // append go in with it.
        let projects = self.projects.read().expect("lock poisoned");
        let mut issues = self.issues.write().expect("lock poisoned");
        let issue = issues.get_mut(&issue_id).ok_or(RepoError::NotFound)?;
        if !projects.contains_key(&issue.project_id) {
            return Err(RepoError::NotFound);
        }
        if issue.version != expected_version {
            return Err(RepoError::Conflict {
                expected: expected_version,
                actual: issue.version,
            });
        }
        issue.comments.push(comment.clone());
        issue.version += 1;
        // The comment's own timestamp, not "now": the append is the write that produced the
        // comment, so the issue's `updated_at` tracks the entity the caller created and a
        // replay of the same comment (same timestamp) leaves the same row. The stored row is
        // the caller's data, the way `save` keeps the issue's `updated_at` rather than
        // stamping a new one.
        issue.updated_at = comment.created_at;
        drop(issues);
        drop(projects);
        self.append_write_events(events);
        Ok(())
    }

    async fn list(&self, project_id: Uuid, filter: IssueFilter) -> Result<Vec<Issue>, RepoError> {
        let issues = self.issues.read().expect("lock poisoned");
        let mut result: Vec<Issue> = issues
            .values()
            .filter(|issue| issue.project_id == project_id)
            .filter(|issue| {
                filter.status.is_none_or(|status| issue.status == status)
                    && filter.kind.is_none_or(|kind| issue.kind == kind)
                    && filter
                        .source
                        .is_none_or(|source| issue.source.kind == source)
                    && filter.pool.is_none_or(|pool| issue.pool == Some(pool))
                    && filter.assignee.as_ref().is_none_or(|assignee| {
                        issue.assignee.as_ref().is_some_and(|a| a.id() == assignee)
                    })
                    && filter.text.as_ref().is_none_or(|text| {
                        let needle = text.to_lowercase();
                        issue.title.to_lowercase().contains(&needle)
                            || issue.description.to_lowercase().contains(&needle)
                    })
            })
            .cloned()
            .collect();
        // Newest first: the issue inbox is a queue, not an archive.
        result.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        Ok(crate::page::window(result, filter.offset, filter.limit))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::InMemoryStore;
    use fornax_app::ProjectRepository;
    use fornax_domain::{
        Account, AccountKind, AccountRole, Actor, IssueKind, IssuePool, IssueSource,
        IssueSourceKind, IssueStatus, Project, TransitionEvidence,
    };
    use uuid::Uuid;

    fn project() -> Project {
        let owner = Account::new(
            "alice",
            "Alice",
            AccountKind::Human,
            AccountRole::Admin,
            None,
            Some("hash".to_string()),
        )
        .unwrap();
        Project::new("Fornax", None, "git@example.com:test/repo.git", owner.id).unwrap()
    }

    fn issue(project_id: Uuid, title: &str) -> Issue {
        Issue::new(
            project_id,
            title,
            "描述",
            IssueKind::Feedback,
            IssueSource {
                kind: IssueSourceKind::Customer,
                reference: None,
            },
            Actor::human("reporter"),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn a_stale_version_is_refused_by_save() {
        let store = InMemoryStore::new();
        let project = project();
        ProjectRepository::insert(&store, &project).await.unwrap();
        let original = issue(project.id, "退款太慢");
        IssueRepository::insert(&store, &original).await.unwrap();

        let mut updated = original.clone();
        updated.title = "退款很慢".to_string();
        updated.version = 2;
        IssueRepository::save(&store, &updated, 1).await.unwrap();

        let stale = IssueRepository::save(&store, &updated, 1).await;
        assert!(matches!(
            stale,
            Err(RepoError::Conflict {
                expected: 1,
                actual: 2
            })
        ));
    }

    #[tokio::test]
    async fn a_list_filters_by_kind_and_sorts_newest_first() {
        let store = InMemoryStore::new();
        let project = project();
        ProjectRepository::insert(&store, &project).await.unwrap();
        let first = issue(project.id, "第一条");
        let mut second = issue(project.id, "第二条");
        second.kind = IssueKind::Bug;
        IssueRepository::insert(&store, &first).await.unwrap();
        IssueRepository::insert(&store, &second).await.unwrap();

        let bugs = IssueRepository::list(
            &store,
            project.id,
            IssueFilter {
                kind: Some(IssueKind::Bug),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(bugs.len(), 1);
        assert_eq!(bugs[0].title, "第二条");
    }

    #[tokio::test]
    async fn a_list_filters_by_pool() {
        let store = InMemoryStore::new();
        let project = project();
        ProjectRepository::insert(&store, &project).await.unwrap();
        let actor = Actor::human("pm");
        let mut development = issue(project.id, "池里的需求");
        development
            .transition_to(
                IssueStatus::Pooled,
                &actor,
                TransitionEvidence {
                    pool: Some(IssuePool::Development),
                    ..Default::default()
                },
            )
            .unwrap();
        let mut tests = issue(project.id, "池里的测试");
        tests
            .transition_to(
                IssueStatus::Pooled,
                &actor,
                TransitionEvidence {
                    pool: Some(IssuePool::Tests),
                    ..Default::default()
                },
            )
            .unwrap();
        IssueRepository::insert(&store, &development).await.unwrap();
        IssueRepository::insert(&store, &tests).await.unwrap();

        let pooled = IssueRepository::list(
            &store,
            project.id,
            IssueFilter {
                status: Some(IssueStatus::Pooled),
                pool: Some(IssuePool::Development),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(pooled.len(), 1);
        assert_eq!(pooled[0].title, "池里的需求");
    }

    #[tokio::test]
    async fn a_comment_is_appended_without_rewriting_the_discussion() {
        let store = InMemoryStore::new();
        let project = project();
        ProjectRepository::insert(&store, &project).await.unwrap();
        let mut issue = issue(project.id, "退款太慢");
        issue
            .comment(Actor::human("reporter"), "第一条", false)
            .unwrap();
        IssueRepository::insert(&store, &issue).await.unwrap();
        let first = issue.comments[0].clone();

        let mut appended = issue.clone();
        appended
            .comment(Actor::human("pm"), "第二条", false)
            .unwrap();
        let second = appended.comments[1].clone();
        let event = fornax_domain::DomainEvent::new(
            fornax_domain::DomainEventKind::IssueCommented,
            issue.id,
            Actor::human("pm"),
            serde_json::to_value(&second).unwrap(),
        );
        IssueRepository::add_comment(&store, issue.id, &second, issue.version, &[event])
            .await
            .unwrap();

        let stored = IssueRepository::get(&store, issue.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.comments.len(), 2);
        assert_eq!(
            stored.comments[0], first,
            "the earlier comment was rewritten"
        );
        assert_eq!(stored.comments[1], second);
        assert_eq!(stored.version, issue.version + 1);
        assert_eq!(store.write_events().len(), 1);

        // The append still refuses a stale version, and the discussion keeps its two rows.
        assert!(matches!(
            IssueRepository::add_comment(&store, issue.id, &second, issue.version, &[]).await,
            Err(RepoError::Conflict {
                expected: 2,
                actual: 3
            })
        ));
        assert_eq!(
            IssueRepository::get(&store, issue.id)
                .await
                .unwrap()
                .unwrap()
                .comments
                .len(),
            2
        );
    }

    #[tokio::test]
    async fn an_issue_is_not_written_into_a_project_that_is_gone() {
        let store = InMemoryStore::new();
        let project = project();
        ProjectRepository::insert(&store, &project).await.unwrap();
        let existing = issue(project.id, "退款太慢");
        IssueRepository::insert(&store, &existing).await.unwrap();

        ProjectRepository::delete(&store, project.id, project.version)
            .await
            .unwrap();

        let late = issue(project.id, "退款太慢");
        assert!(matches!(
            IssueRepository::insert(&store, &late).await,
            Err(RepoError::NotFound)
        ));
        let mut updated = existing.clone();
        updated.title = "退款很慢".to_string();
        updated.version = 2;
        assert!(matches!(
            IssueRepository::save(&store, &updated, 1).await,
            Err(RepoError::NotFound)
        ));
        assert_eq!(
            store.issue_count(),
            0,
            "an issue of a deleted project was stored"
        );
    }

    #[tokio::test]
    async fn a_list_honours_limit_and_offset() {
        let store = InMemoryStore::new();
        let project = project();
        ProjectRepository::insert(&store, &project).await.unwrap();
        for index in 0..5 {
            IssueRepository::insert(&store, &issue(project.id, &format!("问题 {index}")))
                .await
                .unwrap();
        }

        // The page is taken from the adapter, not by the caller: five rows exist and a
        // request for two must cost two.
        let page = IssueRepository::list(
            &store,
            project.id,
            IssueFilter {
                limit: Some(2),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(page.len(), 2);

        let tail = IssueRepository::list(
            &store,
            project.id,
            IssueFilter {
                offset: Some(4),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(tail.len(), 1);

        // An offset past the end is an empty page, not the whole list.
        let past_end = IssueRepository::list(
            &store,
            project.id,
            IssueFilter {
                offset: Some(9),
                limit: Some(2),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(past_end.is_empty());
    }

    /// A duplicate issue id is a conflict, like every other duplicate primary key in the crate.
    ///
    /// `issues.id` is a primary key in Postgres: the second `insert` is SQLSTATE 23505, which
    /// the adapter maps to `RepoError::Duplicate` (409). Answering `Backend` here made the two
    /// adapters disagree on the same write - 500 in memory, 409 in Postgres.
    #[tokio::test]
    async fn a_duplicate_issue_id_is_a_conflict() {
        let store = InMemoryStore::new();
        let project = project();
        ProjectRepository::insert(&store, &project).await.unwrap();
        let issue = issue(project.id, "退款太慢");
        IssueRepository::insert(&store, &issue).await.unwrap();
        assert!(matches!(
            IssueRepository::insert(&store, &issue).await,
            Err(RepoError::Duplicate(_))
        ));
    }
}
