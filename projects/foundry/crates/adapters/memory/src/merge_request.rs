//! In-memory persistence for arche merge requests.

use crate::InMemoryStore;
use async_trait::async_trait;
use foundry_app::{MergeRequestHead, MergeRequestRepository, RepoError};
use foundry_domain::{ArcheMergeRequestDAO, DomainEvent, TaskActorDAO, TaskDAO};
use time::OffsetDateTime;
use uuid::Uuid;

#[async_trait]
impl MergeRequestRepository for InMemoryStore {
    async fn insert_with_task(
        &self,
        merge_request: &ArcheMergeRequestDAO,
        task: &TaskDAO,
        actors: &[TaskActorDAO],
        events: &[DomainEvent],
    ) -> Result<(), RepoError> {
        // Everything is checked before anything is written, under the locks that store it: the
        // request's project, the task this call writes, the task the request names and the
        // actors. Those locks are taken in the `projects` -> `tasks` -> `merge_requests` order
        // `ProjectRepository::delete` takes its locks in, before the first row is written.
        //
        // These used to be two critical sections: the task and its actors were written under
        // `projects.read()` + `tasks.write()`, both guards released with the block, and only
        // then was `merge_requests` taken. A `DELETE /projects/{id}` in between removed the
        // task (and found no request to remove) and the project, and the insert below stored a
        // request whose `project_id` and `task_id` were both gone - `get`/`find_for_task`/`list`
        // all need a live project id, and `delete` never runs twice, so nothing could reach the
        // row again. Postgres writes task, actors and request in one transaction behind the
        // `project_id`/`task_id` foreign keys of `migrations/0048_design_space_merge_requests.sql`
        // (renamed to `arche_merge_requests` in 0074) and has no such state.
        //
        // The other two rules of the request row in `0048` - `created_by uuid not null
        // references accounts (id)` and `check (source_branch <> target_branch)` - are checked
        // here before the first row is written, so a refused request leaves the store as it
        // found it, including the task this call would have stored: `NotFound` for a missing
        // account, `Invalid` for a pair of equal branches, the same classes Postgres' 23503 and
        // 23514 map to.
        self.check_request_values(merge_request)?;
        let (projects, mut tasks) = self.lock_project_tasks();
        let mut requests = self.merge_requests.write().expect("lock poisoned");
        if requests.contains_key(&merge_request.id) {
            return Err(RepoError::Duplicate(format!(
                "merge request {}",
                merge_request.id
            )));
        }
        // `task_id uuid not null unique` in 0048: one request per task, whichever task the
        // request names, so the key checked is the request's own `task_id` and not the task
        // this call writes.
        if requests
            .values()
            .any(|existing| existing.task_id == merge_request.task_id)
        {
            return Err(RepoError::Duplicate(format!(
                "merge request for task {}",
                merge_request.task_id
            )));
        }
        // The task of a merge request is a task row like any other: its project and the
        // tasks it depends on have to be there (`tasks.project_id references projects
        // (id)`), and it is written in the `projects` -> `tasks` order
        // `ProjectRepository::delete` takes the same two locks in.
        // The request names a project of its own; it is checked before the first row is
        // written, so a rejected call still leaves the store as it found it.
        if !projects.contains_key(&merge_request.project_id) {
            return Err(RepoError::NotFound);
        }
        // Every actor this call stores names a task (`task_actors.task_id references
        // tasks (id)`); `MemoryTasks::insert_actors` checks that itself, but it used to run
        // after `write_task`, so one actor naming a missing task left the task, its events and
        // the actors before it in the store with no merge request and no way to finish the
        // call (`MemoryTasks::insert` refuses the same task id afterwards, and `find_for_task`
        // answers None for ever). The actors are all checked before the first row is written,
        // so a rejected call leaves the store as it found it.
        if actors
            .iter()
            .any(|actor| actor.task_id != task.id && !tasks.contains(actor.task_id))
        {
            return Err(RepoError::NotFound);
        }
        // The request names the task it belongs to: `arche_merge_requests.task_id ...
        // references tasks (id)` in Postgres (`migrations/0048_design_space_merge_requests.sql`,
        // renamed to `arche_merge_requests` in 0074). The task row is written by this call, so
        // a request that names it is checked against the row this call stores; a request that
        // names another task has to name one the store already holds. Nothing checked it on
        // this entry point, unlike `insert` below: a call stored the task and then a request
        // whose `task_id` pointed at no row at all. Postgres refuses that write with 23503,
        // which `map_write_error` turns into `NotFound` as well; here it is `NotFound`, the
        // crate's answer for a write that names a missing row (see `lib.rs`).
        //
        // The request's project and its task stay independent keys, exactly as in 0048:
        // `project_id references projects (id)` and `task_id references tasks (id)` are two
        // separate foreign keys, and nothing ties the task's own project to the request's. A
        // request filed under one project may name a task of another; `insert` below accepts
        // that pair for the same reason, and refusing it here answered 409 where Postgres
        // answers 200.
        if merge_request.task_id != task.id && !tasks.contains(merge_request.task_id) {
            return Err(RepoError::NotFound);
        }
        Self::write_task(&projects, &mut tasks, task, &[], events)?;
        tasks.insert_actors(actors)?;
        requests.insert(merge_request.id, merge_request.clone());
        Ok(())
    }

    async fn insert(&self, merge_request: &ArcheMergeRequestDAO) -> Result<(), RepoError> {
        // The row points at a project and a task (`arche_merge_requests.project_id` and
        // `task_id` are foreign keys); the callers load the project and then write, so both are
        // re-checked here, under the `projects` -> `tasks` -> `merge_requests` order `delete`
        // takes, before the row is stored. A request stored without them is a row no entry
        // point can read (`get`/`find_for_task`/`list` take a live project id) and that `delete`
        // has already passed. Its `created_by` and its two branches are `0048`'s other two
        // rules, checked the same way (`check_request_values`).
        self.check_request_values(merge_request)?;
        let projects = self.projects.read().expect("lock poisoned");
        let tasks = self.tasks.read().expect("lock poisoned");
        let mut requests = self.merge_requests.write().expect("lock poisoned");
        if !projects.contains_key(&merge_request.project_id) {
            return Err(RepoError::NotFound);
        }
        if !tasks.contains(merge_request.task_id) {
            return Err(RepoError::NotFound);
        }
        if requests.contains_key(&merge_request.id)
            || requests
                .values()
                .any(|existing| existing.task_id == merge_request.task_id)
        {
            return Err(RepoError::Duplicate(format!(
                "merge request for task {}",
                merge_request.task_id
            )));
        }
        requests.insert(merge_request.id, merge_request.clone());
        Ok(())
    }

    async fn find_for_task(
        &self,
        project_id: Uuid,
        task_id: Uuid,
    ) -> Result<Option<ArcheMergeRequestDAO>, RepoError> {
        Ok(self
            .merge_requests
            .read()
            .expect("lock poisoned")
            .values()
            .find(|request| request.project_id == project_id && request.task_id == task_id)
            .cloned())
    }

    async fn update_commits(
        &self,
        project_id: Uuid,
        id: Uuid,
        head: &MergeRequestHead,
        now: OffsetDateTime,
    ) -> Result<bool, RepoError> {
        let mut requests = self.merge_requests.write().expect("lock poisoned");
        // `update_commits` writes the same two branch columns `0048`'s
        // `check (source_branch <> target_branch)` covers, so the pair it stores is held to the
        // rule `insert`/`insert_with_task` already check: a head whose two branches are the same
        // would leave a row Postgres refuses (SQLSTATE 23514 on the update, `Invalid` here).
        //
        // The order is Postgres'. Its statement only evaluates the check on the rows its
        // `where project_id = $1 and id = $2 and merge_commit is null` matches, so a call that
        // matches nothing answers `Ok(false)` there and never reaches the check. The row is
        // looked for first here for that reason, and the branches are checked before it is
        // changed.
        let Some(request) = requests
            .get(&id)
            .filter(|request| request.project_id == project_id)
        else {
            return Ok(false);
        };
        if request.merge_commit.is_some() {
            return Ok(false);
        }
        if head.source_branch == head.target_branch {
            return Err(RepoError::Invalid(
                "a merge request needs two different branches".to_string(),
            ));
        }
        let request = requests
            .get_mut(&id)
            .expect("the request was just read under the same lock");
        request.source_branch = head.source_branch.clone();
        request.target_branch = head.target_branch.clone();
        request.source_commit = head.source_commit.clone();
        request.target_commit = head.target_commit.clone();
        request.updated_at = now;
        Ok(true)
    }

    async fn get(
        &self,
        project_id: Uuid,
        id: Uuid,
    ) -> Result<Option<ArcheMergeRequestDAO>, RepoError> {
        Ok(self
            .merge_requests
            .read()
            .expect("lock poisoned")
            .get(&id)
            .filter(|request| request.project_id == project_id)
            .cloned())
    }

    async fn list(
        &self,
        project_id: Uuid,
        limit: usize,
    ) -> Result<Vec<ArcheMergeRequestDAO>, RepoError> {
        let mut requests: Vec<ArcheMergeRequestDAO> = self
            .merge_requests
            .read()
            .expect("lock poisoned")
            .values()
            .filter(|request| request.project_id == project_id)
            .cloned()
            .collect();
        requests.sort_by_key(|request| std::cmp::Reverse(request.created_at));
        requests.truncate(limit);
        Ok(requests)
    }

    async fn open_for_branches(
        &self,
        project_id: Uuid,
        source_branch: &str,
        target_branch: &str,
        limit: usize,
    ) -> Result<Vec<ArcheMergeRequestDAO>, RepoError> {
        let mut requests: Vec<ArcheMergeRequestDAO> = self
            .merge_requests
            .read()
            .expect("lock poisoned")
            .values()
            .filter(|request| {
                request.project_id == project_id
                    && request.source_branch == source_branch
                    && request.target_branch == target_branch
                    && request.merge_commit.is_none()
            })
            .cloned()
            .collect();
        requests.sort_by_key(|request| std::cmp::Reverse(request.created_at));
        requests.truncate(limit);
        Ok(requests)
    }

    async fn save_merge_commit(
        &self,
        project_id: Uuid,
        id: Uuid,
        merge_commit: &str,
        now: OffsetDateTime,
    ) -> Result<bool, RepoError> {
        let mut requests = self.merge_requests.write().expect("lock poisoned");
        let Some(request) = requests
            .get_mut(&id)
            .filter(|request| request.project_id == project_id)
        else {
            return Ok(false);
        };
        if request.merge_commit.is_some() {
            return Ok(false);
        }
        request.merge_commit = Some(merge_commit.to_string());
        request.updated_at = now;
        Ok(true)
    }

    async fn save_approval(
        &self,
        project_id: Uuid,
        id: Uuid,
        content_digest: &str,
        source_commit: &str,
        approved_by: Uuid,
        now: OffsetDateTime,
    ) -> Result<bool, RepoError> {
        let mut requests = self.merge_requests.write().expect("lock poisoned");
        let Some(request) = requests
            .get_mut(&id)
            .filter(|request| request.project_id == project_id)
        else {
            return Ok(false);
        };
        if request.merge_commit.is_some() {
            return Ok(false);
        }
        request.approved_content_digest = Some(content_digest.to_string());
        request.approved_source_commit = Some(source_commit.to_string());
        request.approved_by = Some(approved_by);
        request.approved_at = Some(now);
        request.updated_at = now;
        Ok(true)
    }
}

impl InMemoryStore {
    /// The request values `0048` refuses that are not keys: `created_by` has to name an account
    /// and the two branches have to differ.
    ///
    /// Both insert paths call it before they store anything, so a refused request leaves the
    /// store as it found it - including the task `insert_with_task` would otherwise have written.
    /// `update_commits` writes the same two branch columns and checks that pair itself, after it
    /// has found the row the update would change (see its note).
    fn check_request_values(&self, merge_request: &ArcheMergeRequestDAO) -> Result<(), RepoError> {
        if merge_request.source_branch == merge_request.target_branch {
            return Err(RepoError::Invalid(
                "a merge request needs two different branches".to_string(),
            ));
        }
        if self.account_by_id(merge_request.created_by).is_none() {
            return Err(RepoError::NotFound);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use foundry_app::{AccountRepository, MergeRequestRepository, ProjectRepository};
    use foundry_domain::{Account, AccountKind, AccountRole, Project, TaskState, WorkflowId};
    use std::sync::Arc;

    fn project(owner: Uuid) -> Project {
        Project::new("Foundry", None, "git@example.com:test/repo.git", owner).unwrap()
    }

    /// An account row, stored: `arche_merge_requests.created_by references accounts (id)`.
    async fn account_in(store: &InMemoryStore) -> Account {
        let account = Account::new(
            "owner",
            "Owner",
            AccountKind::Human,
            AccountRole::Member,
            None,
            Some("hash".to_string()),
        )
        .expect("valid account");
        AccountRepository::insert(store, &account, &[])
            .await
            .expect("the account is stored");
        account
    }

    fn review_task(project_id: Uuid) -> TaskDAO {
        let mut task = TaskDAO::new(
            project_id,
            None,
            WorkflowId::new("arche_merge"),
            1,
            "merge request".to_string(),
            OffsetDateTime::now_utc(),
        );
        task.state = TaskState::InProgress;
        task
    }

    fn request(project_id: Uuid, task_id: Uuid, created_by: Uuid) -> ArcheMergeRequestDAO {
        let now = OffsetDateTime::now_utc();
        ArcheMergeRequestDAO {
            id: Uuid::now_v7(),
            project_id,
            title: "title".to_string(),
            description: String::new(),
            source_branch: "feature".to_string(),
            target_branch: "main".to_string(),
            source_commit: "a".repeat(64),
            target_commit: "b".repeat(64),
            task_id,
            merge_commit: None,
            approved_content_digest: None,
            approved_source_commit: None,
            approved_by: None,
            approved_at: None,
            created_by,
            created_at: now,
            updated_at: now,
        }
    }

    fn event(task: &TaskDAO) -> DomainEvent {
        DomainEvent::new(
            foundry_domain::DomainEventKind::TaskCreated,
            task.id,
            foundry_domain::Actor::System,
            serde_json::json!({ "title": task.title }),
        )
    }

    /// A merge request is not written once its project and its task are gone.
    ///
    /// `ArcheMergeService::create` checks the project and writes the request's task, its actors
    /// and the request itself; the task and its actors used to be written in one critical
    /// section and the request row in a second one, so a `DELETE /projects/{id}` landing in
    /// between left a request whose `project_id` and `task_id` both pointed at rows that no
    /// longer existed. Postgres writes the three in one transaction behind the foreign keys of
    /// `arche_merge_requests`.
    #[tokio::test]
    async fn a_merge_request_is_not_written_into_a_project_that_is_gone() {
        let store = InMemoryStore::new();
        let owner = account_in(&store).await;
        let project = project(owner.id);
        ProjectRepository::insert(&store, &project).await.unwrap();
        ProjectRepository::delete(&store, project.id, project.version)
            .await
            .unwrap();

        let task = review_task(project.id);
        let merge_request = request(project.id, task.id, owner.id);
        assert!(matches!(
            store
                .insert_with_task(&merge_request, &task, &[], &[event(&task)])
                .await,
            Err(RepoError::NotFound)
        ));
        assert!(matches!(
            MergeRequestRepository::insert(&store, &merge_request).await,
            Err(RepoError::NotFound)
        ));
        assert!(
            store.merge_requests.read().unwrap().is_empty(),
            "the request of a deleted project was stored"
        );
        assert!(
            !store.tasks.read().unwrap().contains(task.id),
            "the task of a request that was refused was stored"
        );
    }

    /// A merge request is not written for a task that is not there, even when its project is.
    ///
    /// `arche_merge_requests.task_id references tasks (id) on delete cascade`: a request
    /// naming a task the store does not have is an error in Postgres, and `find_for_task`/`get`
    /// would never answer for it here either.
    #[tokio::test]
    async fn a_merge_request_is_not_written_against_a_task_that_is_gone() {
        let store = InMemoryStore::new();
        let owner = account_in(&store).await;
        let project = project(owner.id);
        ProjectRepository::insert(&store, &project).await.unwrap();

        let merge_request = request(project.id, Uuid::now_v7(), owner.id);
        assert!(matches!(
            MergeRequestRepository::insert(&store, &merge_request).await,
            Err(RepoError::NotFound)
        ));
        assert!(
            store.merge_requests.read().unwrap().is_empty(),
            "the request of a task that is not there was stored"
        );
    }

    /// The request row is written while the project and task rows it points at are still
    /// checked - one critical section, not two.
    ///
    /// `DELETE /projects/{id}` takes `projects` -> `tasks` -> `merge_requests`, so a create that
    /// gives `projects`/`tasks` back before it stores the request lets a delete remove the task
    /// (finding no request to remove) and the project in between, and the request is then stored
    /// pointing at two rows that are gone - `get`/`find_for_task`/`list` need a live project id
    /// and `delete` never runs twice, so nothing can reach it again.
    ///
    /// The three locks are held in one critical section now, so the create keeps the task row
    /// it wrote locked while it waits for `merge_requests`. Holding that one lock in the test
    /// stops the create just before the request row, and asking `tasks` for its write lock
    /// from here shows whether the row it wrote is still its own: a create that released it
    /// first would let a delete take it in exactly that window.
    ///
    /// The wait is an event, not a delay: the create can only reach `merge_requests` (held
    /// here) after it has taken `projects` and `tasks`, so `try_write` answering "busy" is the
    /// state "the create holds the task row and is waiting for the request row". Sleeping a
    /// fixed 20 ms and then sampling assumed the writer got that far within the delay, which
    /// made the test fail on a loaded machine while the implementation was correct.
    // The request lock is held across the awaits below on purpose: it is what stops the create
    // just before the row it stores, and the test has to look at `tasks` while it waits.
    #[allow(clippy::await_holding_lock)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_create_holds_the_rows_it_checks_until_the_request_is_stored() {
        let store = Arc::new(InMemoryStore::new());
        let owner = account_in(&store).await;
        let project = project(owner.id);
        ProjectRepository::insert(&*store, &project).await.unwrap();
        let task = review_task(project.id);
        let merge_request = request(project.id, task.id, owner.id);

        // Taken by the test, so the create below stops just before it stores the request.
        let held = store.merge_requests.write().expect("lock poisoned");
        let writer = {
            let store = Arc::clone(&store);
            let stored = merge_request.clone();
            let events = [event(&task)];
            tokio::spawn(async move { store.insert_with_task(&stored, &task, &[], &events).await })
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            if store.tasks.try_write().is_err() {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the create never took the task row while it waited for the request row"
            );
            tokio::task::yield_now().await;
        }
        // Holding the task row is one half; the other is that the create has not finished, so
        // the request row cannot have been written and the task row given back already.
        assert!(
            !writer.is_finished(),
            "the create finished while it still had to wait for the request row"
        );
        drop(held);
        writer
            .await
            .expect("the writing task does not panic")
            .expect("the request is stored");

        assert!(
            store
                .merge_requests
                .read()
                .unwrap()
                .contains_key(&merge_request.id)
        );
    }

    /// Whatever the interleaving of a create and a `delete_project` of the same project, no
    /// request and no task of it is left behind.
    ///
    /// The two take their locks in the same order (`projects` -> `tasks` -> `merge_requests`),
    /// so whichever reaches `projects` first decides: the other sees the rows it left.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_delete_and_a_create_of_one_project_leave_no_orphan() {
        for _ in 0..16 {
            let store = Arc::new(InMemoryStore::new());
            let owner = account_in(&store).await;
            let project = project(owner.id);
            ProjectRepository::insert(&*store, &project).await.unwrap();
            let mut writers = Vec::new();
            let mut written = Vec::new();
            for _ in 0..4 {
                let store = Arc::clone(&store);
                let task = review_task(project.id);
                written.push(task.id);
                let merge_request = request(project.id, task.id, owner.id);
                writers.push(tokio::spawn(async move {
                    store
                        .insert_with_task(&merge_request, &task, &[], &[event(&task)])
                        .await
                }));
            }
            let deletion = {
                let store = Arc::clone(&store);
                let (id, version) = (project.id, project.version);
                tokio::spawn(async move { ProjectRepository::delete(&*store, id, version).await })
            };
            for writer in writers {
                if let Err(error) = writer.await.expect("the writer does not panic") {
                    assert!(
                        matches!(error, RepoError::NotFound),
                        "a write of a deleted project failed for another reason: {error}"
                    );
                }
            }
            deletion
                .await
                .expect("the deleting thread does not panic")
                .expect("the project is deleted");

            let requests = store.merge_requests.read().unwrap();
            let tasks = store.tasks.read().unwrap();
            let projects = store.projects.read().unwrap();
            for request in requests.values() {
                assert!(
                    projects.contains_key(&request.project_id),
                    "a request written while its project was deleted stayed behind"
                );
                assert!(
                    tasks.contains(request.task_id),
                    "a request was left pointing at a task that was deleted"
                );
            }
            for task_id in &written {
                if tasks.contains(*task_id) {
                    assert!(
                        projects.contains_key(&project.id),
                        "the task of a request that was refused stayed behind"
                    );
                }
            }
        }
    }
    /// `insert_with_task` writes the task, so the request has to name a task that is there.
    ///
    /// `arche_merge_requests.task_id ... references tasks (id)` is a foreign key in Postgres
    /// (`migrations/0048_design_space_merge_requests.sql`): a request naming a task no row
    /// holds is refused there before any row is stored (SQLSTATE 23503, which
    /// `map_write_error` answers with `NotFound` - the same class this adapter answers for a
    /// write that names a missing row). This call used to store the task and then
    /// a request whose `task_id` pointed at nothing.
    ///
    /// What 0048 does not tie together is the request's project and its task:
    /// `project_id references projects (id)` and `task_id references tasks (id)` are two
    /// independent foreign keys, so a request filed under one project naming a task of another
    /// is a pair Postgres stores - and this adapter stores it too.
    #[tokio::test]
    async fn a_request_stored_with_its_task_names_a_task_that_is_there() {
        let store = InMemoryStore::new();
        let owner = account_in(&store).await;
        let owner_project = project(owner.id);
        ProjectRepository::insert(&store, &owner_project)
            .await
            .unwrap();
        let task = review_task(owner_project.id);

        let missing_task = request(owner_project.id, Uuid::now_v7(), owner.id);
        assert!(matches!(
            MergeRequestRepository::insert_with_task(&store, &missing_task, &task, &[], &[]).await,
            Err(RepoError::NotFound)
        ));
        assert!(
            !store.tasks.read().unwrap().contains(task.id),
            "the task of a refused request was stored"
        );

        let elsewhere = project(owner.id);
        ProjectRepository::insert(&store, &elsewhere).await.unwrap();
        let elsewhere_task = review_task(elsewhere.id);
        {
            let (projects, mut tasks) = store.lock_project_tasks();
            InMemoryStore::write_task(&projects, &mut tasks, &elsewhere_task, &[], &[]).unwrap();
        }

        // `project_id` is this project and `task_id` a task of the other one: two independent
        // foreign keys, both satisfied, so the pair is stored.
        let cross_project = request(owner_project.id, elsewhere_task.id, owner.id);
        MergeRequestRepository::insert_with_task(&store, &cross_project, &task, &[], &[])
            .await
            .expect(
                "a request naming an existing task of another project is a pair Postgres stores",
            );
        assert!(
            store
                .merge_requests
                .read()
                .unwrap()
                .contains_key(&cross_project.id),
            "the request was not stored"
        );
        assert_eq!(
            store
                .find_for_task(owner_project.id, elsewhere_task.id)
                .await
                .unwrap()
                .map(|request| request.id),
            Some(cross_project.id),
            "the stored request is not found under the task it names"
        );
        assert!(
            store.tasks.read().unwrap().contains(task.id),
            "the task written with the request was not stored"
        );

        // `arche_merge_requests.task_id ... references tasks (id) on delete cascade`: deleting
        // the project the named task lives in takes the request, although the request's own
        // project stays.
        ProjectRepository::delete(&store, elsewhere.id, elsewhere.version)
            .await
            .expect("the other project is deleted");
        assert!(
            !store
                .merge_requests
                .read()
                .unwrap()
                .contains_key(&cross_project.id),
            "a request naming a deleted task stayed behind"
        );
        assert!(
            store
                .projects
                .read()
                .unwrap()
                .contains_key(&owner_project.id),
            "deleting the other project also deleted this one"
        );
    }

    /// `arche_merge_requests.created_by uuid not null references accounts (id)` (0048).
    ///
    /// Neither insert path looked at it, so a request created by an account that is not there was
    /// stored (the service passes the authenticated account, so only a direct repository call
    /// reaches it). Postgres refuses the row; here it is `NotFound`, the crate's answer for a
    /// write that names a missing row (see `lib.rs`), and `insert_with_task` stores no task
    /// either.
    #[tokio::test]
    async fn a_request_needs_the_account_that_created_it() {
        let store = InMemoryStore::new();
        let owner = account_in(&store).await;
        let project = project(owner.id);
        ProjectRepository::insert(&store, &project).await.unwrap();
        let task = review_task(project.id);

        let orphan = request(project.id, task.id, Uuid::now_v7());
        assert!(
            matches!(
                MergeRequestRepository::insert(&store, &orphan).await,
                Err(RepoError::NotFound)
            ),
            "a request created by an account that does not exist was accepted"
        );
        assert!(matches!(
            store
                .insert_with_task(&orphan, &task, &[], &[event(&task)])
                .await,
            Err(RepoError::NotFound)
        ));
        assert!(
            store.merge_requests.read().unwrap().is_empty(),
            "the refused request was stored"
        );
        assert!(
            !store.tasks.read().unwrap().contains(task.id),
            "the task of a refused request was stored"
        );

        let kept = request(project.id, task.id, owner.id);
        store
            .insert_with_task(&kept, &task, &[], &[event(&task)])
            .await
            .expect("a request created by a stored account is accepted");
        assert!(store.merge_requests.read().unwrap().contains_key(&kept.id));
    }

    /// `0048` has `check (source_branch <> target_branch)`.
    ///
    /// A request whose source and target are the same branch is a change against itself:
    /// Postgres refuses the row (SQLSTATE 23514 on the `check`, `Invalid` here), the service
    /// refuses it before the write (`ArcheMergeService::create`), and the repository used to
    /// store it - a row the merge step could never produce a commit for. Both insert paths
    /// refuse it before storing anything, the task of `insert_with_task` included.
    #[tokio::test]
    async fn a_request_whose_branches_are_the_same_is_refused() {
        let store = InMemoryStore::new();
        let owner = account_in(&store).await;
        let project = project(owner.id);
        ProjectRepository::insert(&store, &project).await.unwrap();
        let task = review_task(project.id);

        let mut same_branch = request(project.id, task.id, owner.id);
        same_branch.target_branch = same_branch.source_branch.clone();
        assert!(
            matches!(
                MergeRequestRepository::insert(&store, &same_branch).await,
                Err(RepoError::Invalid(_))
            ),
            "a request against its own branch was accepted"
        );
        assert!(matches!(
            store
                .insert_with_task(&same_branch, &task, &[], &[event(&task)])
                .await,
            Err(RepoError::Invalid(_))
        ));
        assert!(
            store.merge_requests.read().unwrap().is_empty(),
            "the refused request was stored"
        );
        assert!(
            !store.tasks.read().unwrap().contains(task.id),
            "the task of a refused request was stored"
        );

        let kept = request(project.id, task.id, owner.id);
        store
            .insert_with_task(&kept, &task, &[], &[event(&task)])
            .await
            .expect("a request with two different branches is accepted");
        assert!(store.merge_requests.read().unwrap().contains_key(&kept.id));
    }

    /// `update_commits` writes the two branch columns the same `0048` `check
    /// (source_branch <> target_branch)` covers.
    ///
    /// `insert`/`insert_with_task` refuse a request against its own branch, but the head a merge
    /// step stores goes through this third write path, which checked nothing: a head whose
    /// source and target were the same branch overwrote a stored request with a pair Postgres
    /// refuses on the `update` (SQLSTATE 23514), and nothing rewrites those columns back. The row
    /// is looked for first, the way Postgres' `where project_id = ... and id = ... and
    /// merge_commit is null` decides whether the check is evaluated at all, and the branches are
    /// checked before the row is changed, so a refused head leaves the stored row as it was.
    #[tokio::test]
    async fn a_commit_head_against_its_own_branch_is_refused() {
        let store = InMemoryStore::new();
        let owner = account_in(&store).await;
        let project = project(owner.id);
        ProjectRepository::insert(&store, &project).await.unwrap();
        let task = review_task(project.id);
        let stored = request(project.id, task.id, owner.id);
        store
            .insert_with_task(&stored, &task, &[], &[event(&task)])
            .await
            .expect("the request is stored");

        let same_branch = MergeRequestHead {
            source_branch: "feature".to_string(),
            target_branch: "feature".to_string(),
            source_commit: "c".repeat(64),
            target_commit: "d".repeat(64),
        };
        assert!(
            matches!(
                MergeRequestRepository::update_commits(
                    &store,
                    project.id,
                    stored.id,
                    &same_branch,
                    OffsetDateTime::now_utc()
                )
                .await,
                Err(RepoError::Invalid(_))
            ),
            "a commit head against its own branch was stored"
        );
        let kept = MergeRequestRepository::get(&store, project.id, stored.id)
            .await
            .unwrap()
            .expect("the request is still stored");
        assert_eq!(kept.source_branch, stored.source_branch);
        assert_eq!(kept.target_branch, stored.target_branch);
        assert_eq!(kept.source_commit, stored.source_commit);
        assert_eq!(kept.target_commit, stored.target_commit);

        // A call that matches no row answers `false`, like Postgres' zero-row update: the check
        // is not reached, so a two-branch head is not needed to get that answer.
        assert!(
            !MergeRequestRepository::update_commits(
                &store,
                Uuid::now_v7(),
                stored.id,
                &same_branch,
                OffsetDateTime::now_utc()
            )
            .await
            .expect("a request of another project is not an error")
        );

        let moved = MergeRequestHead {
            source_branch: "feature".to_string(),
            target_branch: "main".to_string(),
            source_commit: "e".repeat(64),
            target_commit: "f".repeat(64),
        };
        assert!(
            MergeRequestRepository::update_commits(
                &store,
                project.id,
                stored.id,
                &moved,
                OffsetDateTime::now_utc()
            )
            .await
            .expect("a head with two different branches is stored")
        );
        let moved_row = MergeRequestRepository::get(&store, project.id, stored.id)
            .await
            .unwrap()
            .expect("the request is still stored");
        assert_eq!(moved_row.source_commit, moved.source_commit);
        assert_eq!(moved_row.target_commit, moved.target_commit);
    }
}
