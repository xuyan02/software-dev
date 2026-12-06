//! The one place a write that points at a task row takes its locks and re-checks the rows it
//! points at.
//!
//! `migrations/0006_tasks.sql` makes the rows a task names foreign keys: `tasks.project_id
//! references projects (id) on delete cascade`, `tasks.parent_id references tasks (id)` and
//! `task_dependencies.depends_on_task_id references tasks (id)`; `0086` narrows the last two to
//! rows of the same project. The in-memory store has no
//! foreign keys, so every write that stores a task re-checks the same rows under the same
//! critical section, and the lock order is what makes that section real: `projects` first, then
//! `tasks` - the order `ProjectRepository::delete` takes them, so a delete and an insert of one
//! project cannot interleave. Reverse it anywhere and the pair deadlocks instead of reporting an
//! error, and only under concurrency.
//!
//! The three callers all take the two locks themselves and go through `write_task` in this
//! order: `InMemoryStore::insert_task` and `MergeRequestRepository::insert_with_task` use
//! `lock_project_tasks` (a `projects` read lock), while `ProjectRepository::insert_with_root`
//! uses `lock_project_write_tasks` because it stores the project row too. The writers of the
//! tables that point at a task take `lock_project_tasks` or their own `projects` read guard and
//! check the task row inside it.

use super::store::MemoryTasks;
use crate::InMemoryStore;
use fornax_app::RepoError;
use fornax_domain::{DomainEvent, Project, TaskDAO};
use std::collections::HashMap;
use std::sync::{RwLockReadGuard, RwLockWriteGuard};
use uuid::Uuid;

/// The `projects` rows a task write re-checks against, read.
pub(crate) type ProjectReadRows<'a> = RwLockReadGuard<'a, HashMap<Uuid, Project>>;
/// The same rows, held for writing by a call that stores the project row itself.
pub(crate) type ProjectWriteRows<'a> = RwLockWriteGuard<'a, HashMap<Uuid, Project>>;
/// The `tasks` rows a task write stores into, written.
pub(crate) type TaskWriteRows<'a> = RwLockWriteGuard<'a, MemoryTasks>;

impl InMemoryStore {
    /// Take the `projects` -> `tasks` lock pair, the crate's one lock order for a task write.
    pub(crate) fn lock_project_tasks(&self) -> (ProjectReadRows<'_>, TaskWriteRows<'_>) {
        let projects = self.projects.read().expect("lock poisoned");
        let tasks = self.tasks.write().expect("lock poisoned");
        (projects, tasks)
    }

    /// The same pair for a caller that also stores the project row
    /// (`ProjectRepository::insert_with_root`): the project goes in under its own write lock, and
    /// the task is re-checked against the rows that lock now holds.
    pub(crate) fn lock_project_write_tasks(&self) -> (ProjectWriteRows<'_>, TaskWriteRows<'_>) {
        let projects = self.projects.write().expect("lock poisoned");
        let tasks = self.tasks.write().expect("lock poisoned");
        (projects, tasks)
    }
}

impl InMemoryStore {
    /// Write a task the way the Postgres adapter's foreign keys would: the project row and
    /// every task row this one points at have to be in the store, re-checked under the write
    /// that stores it.
    ///
    /// `migrations/0006_tasks.sql` makes them foreign keys there - `tasks.project_id
    /// references projects (id) on delete cascade`, `tasks.parent_id references tasks (id)` and
    /// `task_dependencies.depends_on_task_id references tasks (id)` - so a `DELETE
    /// /projects/{id}` landing between the caller's `ensure_project_writable` and this write
    /// is an error there and stores nothing. Written without the check, the task and its
    /// `TaskCreated`/`ChildCreated` events stayed under a project row that no longer existed,
    /// and nothing could reach them again: there is no single-task delete, `list` takes a
    /// project id, and `delete_project` only removes the rows it could see. `dispatch_ready`
    /// meanwhile kept waking the orphan and `process_partition` kept advancing it.
    ///
    /// The locks are taken `projects` then `tasks`, the order `ProjectRepository::delete`
    /// takes them, so a delete and an insert of the same project cannot interleave: whichever
    /// reaches `projects` first sees the other's rows, and the other sees that it did.
    pub(crate) fn insert_task(
        &self,
        task: &TaskDAO,
        dependencies: &[Uuid],
        events: &[DomainEvent],
    ) -> Result<(), RepoError> {
        let (projects, mut tasks) = self.lock_project_tasks();
        Self::write_task(&projects, &mut tasks, task, dependencies, events)
    }

    /// `insert_task` for a caller that already holds the two locks: project creation stores the
    /// project row and its root task together (`ProjectRepository::insert_with_root`), and a
    /// merge request stores its task together with its actors
    /// (`MergeRequestRepository::insert_with_task`). Same checks, same lock order.
    pub(crate) fn write_task(
        projects: &HashMap<Uuid, Project>,
        tasks: &mut MemoryTasks,
        task: &TaskDAO,
        dependencies: &[Uuid],
        events: &[DomainEvent],
    ) -> Result<(), RepoError> {
        if !projects.contains_key(&task.project_id) {
            return Err(RepoError::NotFound);
        }
        if let Some(parent_id) = task.parent_id {
            match tasks.project_of(parent_id) {
                None => return Err(RepoError::NotFound),
                // The parent has to be in the same project as the child (0086): the tree is
                // per project, and a cross-project parent put one project's task inside
                // another project's subtree, where nothing that walks a project sees it.
                Some(project_id) if project_id != task.project_id => {
                    return Err(RepoError::Invalid(
                        "the parent task belongs to another project".to_owned(),
                    ));
                }
                Some(_) => {}
            }
        }
        for dependency in dependencies {
            match tasks.project_of(*dependency) {
                None => return Err(RepoError::NotFound),
                Some(project_id) if project_id != task.project_id => {
                    return Err(RepoError::Invalid(
                        "a dependency belongs to another project".to_owned(),
                    ));
                }
                Some(_) => {}
            }
        }
        tasks.insert(task, dependencies, events)
    }
}
