//! `TaskRepository` for `InMemoryStore`: the projections the use cases read.

use crate::InMemoryStore;
use async_trait::async_trait;
use foundry_app::{
    RepoError, TaskActorRow, TaskCommentRow, TaskDependencyRow, TaskFilter, TaskListRow,
    TaskRepository,
};
use foundry_domain::{DomainEvent, TaskCommentDAO, TaskDAO, TaskOperation, TaskState};
use uuid::Uuid;

/// A `limit`/`offset` as a count, closed over the whole `i64` domain a caller can hand in.
///
/// A negative value counts as 0 - neither adapter gives a page for it. A value too large for
/// `usize` can only appear where `usize` is narrower than `i64`; it counts as "all of what is
/// left" for a limit and "past the end" for an offset, which is what a caller asking for a number
/// that large means, and is what Postgres answers for the same pair.
fn as_count(value: i64) -> usize {
    usize::try_from(value.max(0)).unwrap_or(usize::MAX)
}

#[async_trait]
impl TaskRepository for InMemoryStore {
    async fn insert(
        &self,
        task: &TaskDAO,
        dependencies: &[Uuid],
        events: &[DomainEvent],
    ) -> Result<(), RepoError> {
        self.insert_task(task, dependencies, events)
    }

    async fn get(&self, id: Uuid) -> Result<Option<TaskDAO>, RepoError> {
        Ok(self
            .tasks
            .read()
            .expect("lock poisoned")
            .tasks
            .get(&id)
            .cloned())
    }

    async fn get_many(&self, ids: &[Uuid]) -> Result<Vec<TaskDAO>, RepoError> {
        // One read lock for the whole batch: the ids come from a single list query, so the
        // alternative - a lock per id - paid for the same map lookup N times.
        let state = self.tasks.read().expect("lock poisoned");
        Ok(ids
            .iter()
            .filter_map(|id| state.tasks.get(id).cloned())
            .collect())
    }

    async fn list(
        &self,
        project_id: Uuid,
        filter: TaskFilter,
    ) -> Result<Vec<TaskListRow>, RepoError> {
        let state = self.tasks.read().expect("lock poisoned");
        let mut rows: Vec<TaskListRow> = state
            .tasks
            .values()
            .filter(|task| task.project_id == project_id)
            .filter(|task| filter.state.is_none_or(|value| task.state == value))
            .filter(|task| {
                !filter.unfinished
                    || matches!(task.state, TaskState::Pending | TaskState::InProgress)
            })
            .filter(|task| {
                filter
                    .stage
                    .as_ref()
                    .is_none_or(|stage| task.stage.as_ref() == Some(stage))
            })
            .filter(|task| {
                filter
                    .parent_id
                    .is_none_or(|parent_id| task.parent_id == Some(parent_id))
            })
            .filter(|task| {
                filter
                    .workflow
                    .as_ref()
                    .is_none_or(|workflow| task.workflow == *workflow)
            })
            .filter(|task| {
                filter
                    .text
                    .as_deref()
                    .is_none_or(|text| task.title.to_lowercase().contains(&text.to_lowercase()))
            })
            .filter(|task| {
                let actors = state.actors.get(&task.id);
                filter.role.as_ref().is_none_or(|role| {
                    actors.is_some_and(|actors| actors.iter().any(|actor| actor.role_key == *role))
                })
            })
            .filter(|task| {
                filter.active_actor.is_none_or(|account_id| {
                    state.actors.get(&task.id).is_some_and(|actors| {
                        actors
                            .iter()
                            .any(|actor| actor.account_id == account_id && actor.active)
                    })
                })
            })
            .map(|task| TaskListRow {
                task: task.clone(),
                dependencies_ready: state.is_ready(task.id),
            })
            .filter(|row| {
                filter.dispatch_state.is_none_or(|dispatch| {
                    dispatch
                        == foundry_domain::TaskDispatchState::derive(
                            row.task.state,
                            row.dependencies_ready,
                        )
                })
            })
            .collect();
        rows.sort_by_key(|row| row.task.created_at);
        rows.truncate(filter.limit.unwrap_or(100).max(0) as usize);
        Ok(rows)
    }

    async fn dependencies(&self, task_id: Uuid) -> Result<Vec<TaskDependencyRow>, RepoError> {
        let state = self.tasks.read().expect("lock poisoned");
        Ok(state
            .dependencies
            .get(&task_id)
            .into_iter()
            .flatten()
            .filter_map(|id| {
                let task = state.tasks.get(id)?;
                Some(TaskDependencyRow {
                    task_id: *id,
                    title: task.title.clone(),
                    state: task.state,
                    result: task.result.clone(),
                })
            })
            .collect())
    }

    async fn actors(&self, task_id: Uuid) -> Result<Vec<TaskActorRow>, RepoError> {
        let state = self.tasks.read().expect("lock poisoned");
        let accounts = self.accounts.read().expect("lock poisoned");
        let mut rows: Vec<TaskActorRow> = state
            .actors
            .get(&task_id)
            .into_iter()
            .flatten()
            .map(|actor| TaskActorRow {
                role_key: actor.role_key.clone(),
                account_id: actor.account_id,
                display_name: accounts
                    .get(&actor.account_id)
                    .map(|account| account.display_name.clone())
                    .unwrap_or_default(),
                agent_definition_id: None,
                active: actor.active,
                work: actor.work.clone(),
            })
            .collect();
        rows.sort_by(|left, right| {
            right
                .active
                .cmp(&left.active)
                .then_with(|| left.role_key.cmp(&right.role_key))
                .then_with(|| left.display_name.cmp(&right.display_name))
        });
        Ok(rows)
    }

    async fn actors_many(
        &self,
        ids: &[Uuid],
    ) -> Result<std::collections::HashMap<Uuid, Vec<TaskActorRow>>, RepoError> {
        // One read lock for the whole page: `actors` per row took two locks per task and
        // rebuilt the same sorted vector for every task that shares its actors' role keys.
        let state = self.tasks.read().expect("lock poisoned");
        let accounts = self.accounts.read().expect("lock poisoned");
        let mut grouped = std::collections::HashMap::with_capacity(ids.len());
        for task_id in ids {
            let mut rows: Vec<TaskActorRow> = state
                .actors
                .get(task_id)
                .into_iter()
                .flatten()
                .map(|actor| TaskActorRow {
                    role_key: actor.role_key.clone(),
                    account_id: actor.account_id,
                    display_name: accounts
                        .get(&actor.account_id)
                        .map(|account| account.display_name.clone())
                        .unwrap_or_default(),
                    agent_definition_id: None,
                    active: actor.active,
                    work: actor.work.clone(),
                })
                .collect();
            rows.sort_by(|left, right| {
                right
                    .active
                    .cmp(&left.active)
                    .then_with(|| left.role_key.cmp(&right.role_key))
                    .then_with(|| left.display_name.cmp(&right.display_name))
            });
            grouped.insert(*task_id, rows);
        }
        Ok(grouped)
    }

    async fn comments(
        &self,
        task_id: Uuid,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<TaskCommentRow>, RepoError> {
        let state = self.tasks.read().expect("lock poisoned");
        let accounts = self.accounts.read().expect("lock poisoned");
        // One task's comments, already in `(created_at, id)` order: the page is a window of that
        // list, not a sort of every comment the process holds.
        let comments: &[TaskCommentDAO] = state
            .comments
            .get(&task_id)
            .map(Vec::as_slice)
            .unwrap_or_default();
        // The page is the window `limit` long that ends `offset` comments before the newest
        // one, which is the tail `order by created_at desc, id desc limit $2 offset $3` selects
        // in Postgres. Both ends are taken from the length, so the walk is closed over the whole
        // parameter domain: any `(limit, offset)` - including a `limit` of 0, a negative one and
        // an `offset` past the end - names a window instead of a panic. Nothing here adds the two
        // together: `offset + limit` overflows `i64` at the top of the domain, and the wrapped
        // result used to place `start` after `end`.
        let skip = as_count(offset);
        let take = as_count(limit);
        let end = comments.len().saturating_sub(skip);
        let start = end.saturating_sub(take);
        Ok(comments[start..end]
            .iter()
            .map(|comment| TaskCommentRow {
                id: comment.id,
                author_account_id: comment.author_account_id,
                author_display_name: accounts
                    .get(&comment.author_account_id)
                    .map(|account| account.display_name.clone())
                    .unwrap_or_default(),
                author_kind: accounts
                    .get(&comment.author_account_id)
                    .map(|account| account.kind)
                    .unwrap_or_default(),
                body: comment.body.clone(),
                created_at: comment.created_at,
            })
            .collect())
    }

    async fn operations(
        &self,
        task_id: Uuid,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<TaskOperation>, RepoError> {
        let state = self.tasks.read().expect("lock poisoned");
        // The window is taken from this task's own event index, newest first, instead of
        // filtering and sorting the whole log - the cost of one page follows the page and this
        // task's history, not every event of every aggregate.
        Ok(state
            .page_of_events(task_id, as_count(limit), as_count(offset))
            .into_iter()
            .map(|event| TaskOperation {
                id: event.id,
                kind: event.kind,
                actor: event.actor.clone(),
                occurred_at: event.occurred_at,
                payload: event.payload.clone(),
            })
            .collect())
    }

    async fn comments_many(
        &self,
        ids: &[Uuid],
        limit: i64,
        offset: i64,
    ) -> Result<std::collections::HashMap<Uuid, Vec<TaskCommentRow>>, RepoError> {
        // One read lock for the batch: `comments` per task took the same two locks once per
        // row, which is what a batch entry was paying for pages that are usually empty.
        let state = self.tasks.read().expect("lock poisoned");
        let accounts = self.accounts.read().expect("lock poisoned");
        let mut grouped = std::collections::HashMap::with_capacity(ids.len());
        for task_id in ids {
            let comments: &[TaskCommentDAO] = state
                .comments
                .get(task_id)
                .map(Vec::as_slice)
                .unwrap_or_default();
            let skip = as_count(offset);
            let take = as_count(limit);
            let end = comments.len().saturating_sub(skip);
            let start = end.saturating_sub(take);
            grouped.insert(
                *task_id,
                comments[start..end]
                    .iter()
                    .map(|comment| TaskCommentRow {
                        id: comment.id,
                        author_account_id: comment.author_account_id,
                        author_display_name: accounts
                            .get(&comment.author_account_id)
                            .map(|account| account.display_name.clone())
                            .unwrap_or_default(),
                        author_kind: accounts
                            .get(&comment.author_account_id)
                            .map(|account| account.kind)
                            .unwrap_or_default(),
                        body: comment.body.clone(),
                        created_at: comment.created_at,
                    })
                    .collect(),
            );
        }
        Ok(grouped)
    }

    async fn operations_many(
        &self,
        ids: &[Uuid],
        limit: i64,
        offset: i64,
    ) -> Result<std::collections::HashMap<Uuid, Vec<TaskOperation>>, RepoError> {
        let state = self.tasks.read().expect("lock poisoned");
        let mut grouped = std::collections::HashMap::with_capacity(ids.len());
        for task_id in ids {
            grouped.insert(
                *task_id,
                state
                    .page_of_events(*task_id, as_count(limit), as_count(offset))
                    .into_iter()
                    .map(|event| TaskOperation {
                        id: event.id,
                        kind: event.kind,
                        actor: event.actor.clone(),
                        occurred_at: event.occurred_at,
                        payload: event.payload.clone(),
                    })
                    .collect(),
            );
        }
        Ok(grouped)
    }

    async fn add_comment(&self, comment: &TaskCommentDAO) -> Result<(), RepoError> {
        // `task_comments.author_account_id ... references accounts (id)` (`0006_tasks.sql`).
        // The write never looked at the author, so a comment naming an account that is not there
        // was stored and then read back with an empty `author_display_name` and a default
        // `author_kind` - `comments()` resolves the author and falls back when it is missing.
        // Postgres refuses the row; here it is `NotFound`, the crate's answer for a write that
        // names a missing row (see `lib.rs`).
        //
        // The check goes through `account_by_id`, so the read guard is dropped before it returns:
        // binding an `RwLockReadGuard` here and taking `tasks` below while it is still alive would
        // make this write path `accounts -> tasks`, the reverse of the `tasks -> accounts` order of
        // `actors()`, `actors_many()`, `comments()` and `comments_many()`. With an account write
        // queued on `accounts` (`AccountRepository` writes it alone), a path that holds `tasks`
        // while it waits for `accounts` closes the cycle. Nothing is lost by re-reading: the
        // account rows have no delete path (`insert`, `insert_first_admin` and
        // `save_keeping_an_active_admin` only add or replace), so a row that was there when it was
        // checked cannot be gone by the time the comment is stored - unlike the task row checked
        // below, which `DELETE /projects/{id}` can remove in between.
        if self.account_by_id(comment.author_account_id).is_none() {
            return Err(RepoError::NotFound);
        }
        let mut state = self.tasks.write().expect("lock poisoned");
        // The comment points at a task, and `task_comments.task_id references tasks (id) on
        // delete cascade` in Postgres: `TaskService::add_comment` loads the task and then
        // writes the comment, so a `DELETE /projects/{id}` landing in between used to leave a
        // comment under a task that no longer exists. `comments()` selects by task id and
        // `MemoryTasks.comments` is a `Vec` that only grows, so nothing could read or remove
        // it again. Checking under the write lock the comment is stored with closes the window.
        if !state.tasks.contains_key(&comment.task_id) {
            return Err(RepoError::NotFound);
        }
        // `task_comments.id` is the table's primary key: a second write of a stored id is
        // SQLSTATE 23505 in Postgres - `RepoError::Duplicate` - and keeps the first row. The
        // rows are held per task, so the check is against the id index, not this task's list:
        // the id is unique across the whole table.
        if state.comment_ids.contains_key(&comment.id) {
            return Err(RepoError::Duplicate(format!("task comment {}", comment.id)));
        }
        // Kept ordered by `(created_at, id)` on insert, so `comments()` reads a window instead of
        // sorting this task's whole history per page.
        let rows = state.comments.entry(comment.task_id).or_default();
        let at = rows.partition_point(|existing| {
            (existing.created_at, existing.id) <= (comment.created_at, comment.id)
        });
        rows.insert(at, comment.clone());
        state.comment_ids.insert(comment.id, comment.task_id);
        Ok(())
    }
}
