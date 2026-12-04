//! In-memory Task repository and `task-workflow` consumer.
//!
//! The store holds the aggregate, its projections and the event log under one
//! lock, which gives the same serialization guarantee the Postgres adapter gets
//! from the consumer cursor row.

use crate::InMemoryStore;
use async_trait::async_trait;
use foundry_app::{
    RepoError, TaskActorRow, TaskCommand, TaskCommentRow, TaskDependencyRow, TaskDispatchError,
    TaskDispatcher, TaskFilter, TaskListRow, TaskRepository,
};
use foundry_domain::{
    Account, AccountKind, Actor, ChildState, DependencyState, DomainEvent, DomainEventKind,
    Project, TaskActorDAO, TaskAggregate, TaskCommentDAO, TaskDAO, TaskEvent, TaskMutation,
    TaskOperation, TaskState,
};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, Weak};
use time::OffsetDateTime;
use uuid::Uuid;

#[derive(Clone, Default)]
pub(crate) struct MemoryTasks {
    tasks: HashMap<Uuid, TaskDAO>,
    dependencies: HashMap<Uuid, Vec<Uuid>>,
    actors: HashMap<Uuid, Vec<TaskActorDAO>>,
    comments: Vec<TaskCommentDAO>,
    inputs: HashSet<(Uuid, String)>,
    events: Vec<(u64, DomainEvent)>,
    cursors: HashMap<Uuid, u64>,
    seq: u64,
}

/// What `process_partition` hands to `MemoryTasks::merge_partition`: the facts only the
/// partition that ran knows, which cannot be re-derived from the clone it worked on.
struct PartitionWrite<'a> {
    task_id: Uuid,
    /// Highest sequence number the live store held when the partition cloned it, read before
    /// the partition appended any event of its own.
    snapshot_high: u64,
    /// Tasks this partition created, taken from the mutations it applied. Never inferred from
    /// a snapshot-minus-live difference: that difference also matches rows another writer
    /// deleted while the partition was running.
    created: &'a [Uuid],
    /// Events this partition appended, in the order it appended them.
    appended: &'a [(u64, DomainEvent)],
}

impl MemoryTasks {
    /// Store a task, its dependencies and its events as one row set.
    ///
    /// The rows it points at are not checked here: the project rows live beside the tasks, so
    /// `InMemoryStore::write_task` checks them under the same locks that store this task. The
    /// Postgres adapter gets the same from the `tasks`/`task_dependencies` foreign keys.
    pub(crate) fn insert(
        &mut self,
        task: &TaskDAO,
        dependencies: &[Uuid],
        events: &[DomainEvent],
    ) -> Result<(), RepoError> {
        if self.tasks.contains_key(&task.id) {
            return Err(RepoError::Backend(format!(
                "task {} already exists",
                task.id
            )));
        }
        self.tasks.insert(task.id, task.clone());
        if !dependencies.is_empty() {
            self.dependencies.insert(task.id, dependencies.to_vec());
        }
        self.append(events);
        Ok(())
    }

    /// Insert actors for a Task assembled outside the dispatcher (project
    /// creation or merge-request creation). Stage entry activates them.
    pub(crate) fn insert_actors(&mut self, actors: &[TaskActorDAO]) -> Result<(), RepoError> {
        for actor in actors {
            if !self.tasks.contains_key(&actor.task_id) {
                return Err(RepoError::NotFound);
            }
            let rows = self.actors.entry(actor.task_id).or_default();
            if rows.iter().any(|existing| {
                existing.role_key == actor.role_key && existing.account_id == actor.account_id
            }) {
                continue;
            }
            rows.push(actor.clone());
        }
        Ok(())
    }

    fn append(&mut self, events: &[DomainEvent]) {
        for event in events {
            self.seq += 1;
            self.events.push((self.seq, event.clone()));
        }
    }

    /// Remove every task in a project and the rows that key off those tasks.
    /// Returns the removed task ids so callers can clean separate stores.
    pub(crate) fn delete_project(&mut self, project_id: Uuid) -> Vec<Uuid> {
        let ids: HashSet<Uuid> = self
            .tasks
            .values()
            .filter(|task| task.project_id == project_id)
            .map(|task| task.id)
            .collect();
        self.tasks.retain(|_, task| task.project_id != project_id);
        self.dependencies.retain(|task_id, dependencies| {
            !ids.contains(task_id) && !dependencies.iter().any(|id| ids.contains(id))
        });
        self.actors.retain(|task_id, _| !ids.contains(task_id));
        self.comments
            .retain(|comment| !ids.contains(&comment.task_id));
        self.inputs.retain(|(task_id, _)| !ids.contains(task_id));
        self.events.retain(|(_, event)| {
            event.aggregate_id != project_id && !ids.contains(&event.aggregate_id)
        });
        self.cursors.retain(|task_id, _| !ids.contains(task_id));
        ids.into_iter().collect()
    }

    /// Drop the events of an aggregate that is no longer in the store.
    ///
    /// `delete_project` removes the events it can see, but an event appended after it ran - by
    /// `dispatch_ready`, which selects the task under the read lock and appends under the write
    /// lock - survives it. No consumer can apply such an event (`process_partition` has no
    /// aggregate to apply it to), so it is removed instead of being selected again on every
    /// tick. The task row is re-checked under the caller's write lock: a task that still exists
    /// keeps its events.
    fn drop_events_of(&mut self, task_id: Uuid) {
        if self.tasks.contains_key(&task_id) {
            return;
        }
        self.events
            .retain(|(_, event)| event.aggregate_id != task_id);
        self.cursors.remove(&task_id);
    }

    /// Write one partition's results into the live store.
    ///
    /// `process_partition` works on a clone because workflow calls may await, and it used to
    /// assign that clone back (`*store = state`). Every write that landed in the meantime was
    /// silently rolled back, and a lost `dispatch_requested` was the worst of them -
    /// `dispatch_ready` had already recorded the task as woken, so it never appended the event
    /// again and the task stayed `pending` forever.
    ///
    /// Only what this partition is responsible for is written: the task itself, the child
    /// tasks it created, its own inputs and cursor, the events it appended, and the actors
    /// of the task and of those children. Everything else belongs to another partition -
    /// another task's aggregate, or a write that landed while this one was computing
    /// (`add_comment`, `insert_actors`, another task's `dispatch_requested`) - and copying
    /// the snapshot over it either rolled that write back or resurrected a row somebody had
    /// just deleted.
    fn merge_partition(&mut self, partition: &MemoryTasks, write: &PartitionWrite<'_>) {
        let PartitionWrite {
            task_id,
            snapshot_high,
            created,
            appended,
        } = *write;
        // The project was deleted while this partition was running (`delete_project`
        // takes the project and every task of it out of the live store without waiting
        // for an in-flight partition). Writing the snapshot back would resurrect the
        // task, its actors, inputs, cursor and events under a project that no longer
        // exists - an orphan `list(project_id)` returns and `process_pending` keeps
        // dispatching.
        if !self.tasks.contains_key(&task_id) {
            return;
        }
        // `created` is what this partition's mutations created, not "in the snapshot but
        // not in the live store": the snapshot is the whole store, so that difference also
        // holds every task another writer removed while the partition was running (a
        // `delete_project` of another project does not touch this task and so passes the
        // guard above). Writing those back resurrected deleted tasks under a project that
        // no longer exists - `list(project_id)` returned them, `dispatch_ready` woke them
        // and `process_partition` advanced them, while every issue they asked for belonged
        // to a project `project_quality` answers `NotFound` for.
        if let Some(task) = partition.tasks.get(&task_id) {
            self.tasks.insert(task_id, task.clone());
        }
        if let Some(dependencies) = partition.dependencies.get(&task_id) {
            self.dependencies.insert(task_id, dependencies.clone());
        }
        for id in created {
            let Some(task) = partition.tasks.get(id) else {
                continue;
            };
            self.tasks.insert(*id, task.clone());
            if let Some(dependencies) = partition.dependencies.get(id) {
                self.dependencies.insert(*id, dependencies.clone());
            }
        }
        // Actors are merged row by row, not replaced: the snapshot this partition worked
        // from is older than any activation another partition has written since, and
        // replacing the list with it marked an actor that had just been activated as
        // inactive again - the account was then no longer allowed to act.
        for id in std::iter::once(task_id).chain(created.iter().copied()) {
            let Some(actors) = partition.actors.get(&id) else {
                continue;
            };
            let live = self.actors.entry(id).or_default();
            for actor in actors {
                match live.iter_mut().find(|existing| {
                    existing.role_key == actor.role_key && existing.account_id == actor.account_id
                }) {
                    Some(existing) => *existing = actor.clone(),
                    None => live.push(actor.clone()),
                }
            }
        }
        for key in partition
            .inputs
            .iter()
            .filter(|(owner, _)| *owner == task_id)
        {
            self.inputs.insert(key.clone());
        }
        // Every trigger event the live store held when the partition cloned it has a sequence
        // number at or below `snapshot_high`, and that number is the clone-time one, not the
        // clone's own last number: this partition appends its own events to the clone, so the
        // clone's last sequence number is `snapshot_high + k` for the `k` events it made, and
        // using it as the boundary swallowed concurrent triggers. Events for this task above
        // `snapshot_high` were appended by another writer while the partition was running;
        // the partition did not apply them, so they have to stay pending. They are moved to
        // the end of the log after the events this partition produced, which keeps the single
        // cursor a prefix of what has been applied. A concurrent `child.state_changed` for
        // this task that landed in `(snapshot_high, snapshot_high + k]` used to stay where it
        // was and then got a lower sequence number than the cursor written below - left in
        // the log but never applied: `pending` skips it and `process_pending` no longer
        // selects the aggregate, so a parent never saw its child finish.
        let mut carried = Vec::new();
        self.events.retain(|(seq, event)| {
            if *seq > snapshot_high && event.aggregate_id == task_id {
                carried.push(event.clone());
                false
            } else {
                true
            }
        });
        for (_, event) in appended {
            self.seq += 1;
            self.events.push((self.seq, event.clone()));
        }
        // Append before moving the cursor: the cursor is a live sequence number, and the
        // snapshot's own number only says where the clone stopped. Writing it back left
        // every event this partition appended above the cursor, so the next round applied
        // them a second time - a replayed `OperationReceived` fails against the stage the
        // task has already moved to, and the task never advances again.
        //
        // It is written whether or not this partition appended anything, because it means
        // "the last sequence number this partition applied", not "the last one it made".
        // `foundry_domain::apply` returns `unchanged` on several paths that really are reached
        // (a trigger that arrives after the task completed, an operation for another stage, a
        // platform `DispatchRequested`, a stage that declares no handler for the event), so a
        // partition can consume an event and append none. Skipping the write there left that
        // event pending: `process_pending` picked the task on every tick, re-applied the same
        // event forever, kept it in the page of `limit` ids, and a handler whose only effect is
        // `create_issue` added an issue per tick. `PostgresTaskDispatcher::process` writes its
        // cursor outside the event loop for the same reason.
        self.cursors.insert(task_id, self.seq);
        for event in carried {
            self.seq += 1;
            self.events.push((self.seq, event.clone()));
        }
    }

    fn is_ready(&self, task_id: Uuid) -> bool {
        self.dependencies
            .get(&task_id)
            .is_none_or(|dependencies| self.dependencies_ready(dependencies))
    }

    /// Whether this store holds the task row - what the `tasks` foreign keys of the other
    /// tables (`task_comments.task_id`, `task_actors.task_id`, `arche_merge_requests.task_id`)
    /// answer for a write that points at one.
    pub(crate) fn contains(&self, task_id: Uuid) -> bool {
        self.tasks.contains_key(&task_id)
    }

    fn dependencies_ready(&self, dependencies: &[Uuid]) -> bool {
        dependencies.iter().all(|id| {
            self.tasks
                .get(id)
                .is_some_and(|task| task.state.is_terminal())
        })
    }

    fn aggregate(&self, task_id: Uuid) -> Option<TaskAggregate> {
        let task = self.tasks.get(&task_id)?.clone();
        let dependencies = self
            .dependencies
            .get(&task_id)
            .into_iter()
            .flatten()
            .filter_map(|id| {
                let task = self.tasks.get(id)?;
                Some(DependencyState {
                    task_id: *id,
                    state: task.state,
                    result: task.result.clone(),
                })
            })
            .collect();
        let children = self
            .tasks
            .values()
            .filter(|child| child.parent_id == Some(task_id))
            .map(|child| ChildState {
                task_id: child.id,
                workflow: child.workflow.clone(),
                state: child.state,
                result: child.result.clone(),
            })
            .collect();
        Some(TaskAggregate {
            task,
            actors: self.actors.get(&task_id).cloned().unwrap_or_default(),
            dependencies,
            children,
        })
    }

    fn persist(&mut self, mutation: &TaskMutation) {
        self.tasks.insert(mutation.task.id, mutation.task.clone());
        for actor in &mutation.actors {
            let actors = self.actors.entry(actor.task_id).or_default();
            match actors.iter_mut().find(|existing| {
                existing.role_key == actor.role_key && existing.account_id == actor.account_id
            }) {
                Some(existing) => *existing = actor.clone(),
                None => actors.push(actor.clone()),
            }
        }
        for child in &mutation.children {
            self.tasks.insert(child.task.id, child.task.clone());
            self.dependencies
                .insert(child.task.id, child.dependencies.clone());
        }
        self.append(&mutation.events);
    }

    fn pending(&self, task_id: Uuid, last_seq: u64) -> Vec<(u64, DomainEvent)> {
        self.events
            .iter()
            .filter(|(seq, event)| {
                *seq > last_seq && event.aggregate_id == task_id && is_trigger(event.kind)
            })
            .cloned()
            .collect()
    }
}

/// A `limit`/`offset` as a count, closed over the whole `i64` domain a caller can hand in.
///
/// A negative value counts as 0 - neither adapter gives a page for it. A value too large for
/// `usize` can only appear where `usize` is narrower than `i64`; it counts as "all of what is
/// left" for a limit and "past the end" for an offset, which is what a caller asking for a number
/// that large means, and is what Postgres answers for the same pair.
fn as_count(value: i64) -> usize {
    usize::try_from(value.max(0)).unwrap_or(usize::MAX)
}

fn is_trigger(kind: DomainEventKind) -> bool {
    matches!(
        kind,
        DomainEventKind::TaskCreated
            | DomainEventKind::OperationReceived
            | DomainEventKind::ActorBound
            | DomainEventKind::TaskStateChanged
            | DomainEventKind::ChildCreated
            | DomainEventKind::ChildStateChanged
            | DomainEventKind::DispatchRequested
            | DomainEventKind::TaskReevaluated
    )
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

    async fn comments(
        &self,
        task_id: Uuid,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<TaskCommentRow>, RepoError> {
        let state = self.tasks.read().expect("lock poisoned");
        let accounts = self.accounts.read().expect("lock poisoned");
        let mut comments: Vec<&TaskCommentDAO> = state
            .comments
            .iter()
            .filter(|comment| comment.task_id == task_id)
            .collect();
        comments.sort_by_key(|comment| (comment.created_at, comment.id));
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
        let mut events: Vec<&(u64, DomainEvent)> = state
            .events
            .iter()
            .filter(|(_, event)| event.aggregate_id == task_id)
            .collect();
        events.sort_by_key(|(seq, _)| std::cmp::Reverse(*seq));
        Ok(events
            .into_iter()
            .skip(as_count(offset))
            .take(as_count(limit))
            .map(|(_, event)| TaskOperation {
                id: event.id,
                kind: event.kind,
                actor: event.actor.clone(),
                occurred_at: event.occurred_at,
                payload: event.payload.clone(),
            })
            .collect())
    }

    async fn add_comment(&self, comment: &TaskCommentDAO) -> Result<(), RepoError> {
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
        state.comments.push(comment.clone());
        Ok(())
    }
}

#[async_trait]
impl TaskDispatcher for InMemoryTaskDispatcher {
    async fn process(
        &self,
        task_id: Uuid,
        command: Option<TaskCommand>,
    ) -> Result<(), TaskDispatchError> {
        self.store.process_partition(task_id, command).await
    }

    async fn dispatch_ready(&self) -> Result<usize, TaskDispatchError> {
        let ready: Vec<Uuid> = {
            let state = self.store.tasks.read().expect("lock poisoned");
            let mut ids: Vec<Uuid> = state
                .tasks
                .values()
                .filter(|task| task.state == TaskState::Pending)
                .filter(|task| state.is_ready(task.id))
                .map(|task| task.id)
                .collect();
            ids.sort_by_key(|id| state.tasks[id].created_at);
            ids
        };

        let ready: HashSet<Uuid> = ready.into_iter().collect();
        let mut woken = self.woken.lock().expect("lock poisoned");
        woken.retain(|id| ready.contains(id));
        let ids: Vec<Uuid> = ready.difference(&woken).copied().collect();
        if ids.is_empty() {
            return Ok(0);
        }

        let appended = self.wake(&ids);
        woken.extend(appended.iter().copied());
        Ok(appended.len())
    }

    async fn process_pending(&self, limit: i64) -> Result<usize, TaskDispatchError> {
        let ids: Vec<Uuid> = {
            let state = self.store.tasks.read().expect("lock poisoned");
            let mut ids: Vec<Uuid> = state
                .events
                .iter()
                .filter(|(_, event)| is_trigger(event.kind))
                .filter(|(seq, event)| {
                    state
                        .cursors
                        .get(&event.aggregate_id)
                        .is_none_or(|cursor| seq > cursor)
                })
                .map(|(_, event)| event.aggregate_id)
                .collect();
            ids.sort_unstable();
            ids.dedup();
            ids.truncate(limit.max(0) as usize);
            ids
        };
        let mut processed = 0;
        for id in ids {
            match self.store.process_partition(id, None).await {
                Ok(()) => processed += 1,
                Err(TaskDispatchError::NotFound(_)) => {
                    // The partition has triggers in the log but no task row: `dispatch_ready`
                    // selects the task under the read lock and appends under the write lock, and
                    // a project deletion that ran in between took the row (and the events it
                    // could see) away. Such an event can never be applied, so it is dropped -
                    // left in place it was selected on every tick, took one of the `limit` slots
                    // of the page, and once enough of them had accumulated the real pending
                    // tasks were pushed out of the page for good: the dispatcher looked healthy
                    // while no task advanced.
                    self.store
                        .tasks
                        .write()
                        .expect("lock poisoned")
                        .drop_events_of(id);
                }
                Err(error) => {
                    // A partition whose trigger cannot be applied keeps its cursor, so it is
                    // selected again first on every tick. Returning here - the caller only logs
                    // it and polls again - meant every partition after it in the sorted batch
                    // never advanced: one permanently rejected task (its pinned
                    // `(workflow, version)` no longer resolves, `crates/app/src/task/service.rs`)
                    // stopped the dispatcher for all the others. `PostgresTaskDispatcher::
                    // process_pending` warns and continues for the same reason.
                    tracing::warn!(
                        task_id = %id,
                        error = %error,
                        "task partition failed; the rest of the batch continues"
                    );
                }
            }
        }
        Ok(processed)
    }
}

pub struct InMemoryTaskDispatcher {
    store: Arc<InMemoryStore>,
    /// Ready tasks already woken by this process.
    woken: Mutex<HashSet<Uuid>>,
}

impl InMemoryTaskDispatcher {
    pub fn new(store: Arc<InMemoryStore>) -> Self {
        Self {
            store,
            woken: Mutex::new(HashSet::new()),
        }
    }

    /// Append `DispatchRequested` for the ids that still need it, and report which ones got one.
    ///
    /// `dispatch_ready` picks the ids under the read lock and releases it before they are
    /// written, so the store can change in between: `ProjectRepository::delete` takes the
    /// project and its tasks out through `MemoryTasks::delete_project` without waiting for the
    /// dispatcher. Appending anyway put a trigger into the log for an aggregate that no longer
    /// exists - nobody consumes it, `delete_project` has already run and cannot clean it up, and
    /// it then holds a slot of every `process_pending` page forever. The row is therefore
    /// re-checked under the same write lock the event is appended under, and only a task that is
    /// still `pending` and still has its dependencies met is woken.
    fn wake(&self, ids: &[Uuid]) -> Vec<Uuid> {
        let mut state = self.store.tasks.write().expect("lock poisoned");
        let mut appended = Vec::with_capacity(ids.len());
        for id in ids {
            let wakeable = state
                .tasks
                .get(id)
                .is_some_and(|task| task.state == TaskState::Pending && state.is_ready(*id));
            if !wakeable {
                continue;
            }
            state.append(&[DomainEvent::new(
                DomainEventKind::DispatchRequested,
                *id,
                Actor::System,
                json!({}),
            )]);
            appended.push(*id);
        }
        appended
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
        let projects = self.projects.read().expect("lock poisoned");
        let mut tasks = self.tasks.write().expect("lock poisoned");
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
        if let Some(parent_id) = task.parent_id
            && !tasks.contains(parent_id)
        {
            return Err(RepoError::NotFound);
        }
        if dependencies.iter().any(|id| !tasks.contains(*id)) {
            return Err(RepoError::NotFound);
        }
        tasks.insert(task, dependencies, events)
    }

    /// Take the lock one task's partition is applied under.
    ///
    /// Two callers of one task must get the same lock, so an entry may only disappear while
    /// nobody holds it. The map therefore stores `Weak` handles: the strong count is at least
    /// one for as long as a caller is waiting on or holding the lock, and the entry can be
    /// dropped once the last caller releases it. Dead entries are swept here rather than in
    /// `delete_project`, because "no strong handles" - not "the task is gone" - is what makes
    /// removal safe.
    async fn task_partition_lock(&self, task_id: Uuid) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = {
            let mut locks = self.partition_locks.lock().expect("lock poisoned");
            let recycled = locks.get(&task_id).and_then(Weak::upgrade);
            match recycled {
                Some(lock) => lock,
                None => {
                    let lock = Arc::new(tokio::sync::Mutex::new(()));
                    // A task id is never reused, so a dead entry for one id will not be asked
                    // for again: sweep them in one pass instead of growing without bound.
                    locks.retain(|_, entry| entry.strong_count() > 0);
                    locks.insert(task_id, Arc::downgrade(&lock));
                    lock
                }
            }
        };
        lock.lock_owned().await
    }

    async fn process_partition(
        &self,
        task_id: Uuid,
        command: Option<TaskCommand>,
    ) -> Result<(), TaskDispatchError> {
        // One partition of a task at a time, like the cursor row lock of the Postgres
        // adapter: two consumers that read the same cursor apply the same pending events,
        // and both write their results back. The lock is taken before the aggregate is
        // read and given back after the write-back below, so the whole read-apply-write
        // is one critical section per task and different tasks still run in parallel.
        let _partition = self.task_partition_lock(task_id).await;
        // Work on a copy so a rejected command or a failing workflow leaves no
        // input row, event or cursor advance behind. Workflow calls may await,
        // so the store lock is released before the event loop runs.
        let (mut state, mut aggregate, snapshot_high) = {
            let stored = self.tasks.read().expect("lock poisoned");
            let state = stored.clone();
            let aggregate = state
                .aggregate(task_id)
                .ok_or(TaskDispatchError::NotFound(task_id))?;
            // Read here, before this partition appends anything: the highest sequence number
            // the live store held at clone time. Taken from `state` later it would also count
            // the events of this partition, which pushes the boundary past the triggers other
            // writers appended while this one was running.
            let snapshot_high = state.events.last().map(|(seq, _)| *seq).unwrap_or_default();
            (state, aggregate, snapshot_high)
        };
        // Everything this partition appends is recorded so the write-back below can copy just
        // that, instead of assigning the whole clone over the live store.
        let events_before = state.events.len();
        let mut new_issues: Vec<(foundry_domain::Issue, foundry_domain::TaskLink)> = Vec::new();
        // The tasks this partition creates. Recorded from the mutations instead of being
        // inferred from the snapshot at write-back time: the snapshot is the whole store, so
        // "in the snapshot, not in the live store" also holds the tasks another writer deleted
        // while this partition was running.
        let mut created: Vec<Uuid> = Vec::new();

        if let Some(command) = command {
            self.apply_command(&mut state, &mut aggregate, command)?;
        }

        let mut last_seq = state.cursors.get(&task_id).copied().unwrap_or(0);
        loop {
            let pending = state.pending(task_id, last_seq);
            if pending.is_empty() {
                break;
            }
            for (seq, event) in pending {
                let workflow = self
                    .pinned_workflow(&aggregate.task.workflow, aggregate.task.workflow_version)
                    .ok_or_else(|| {
                        TaskDispatchError::Rejected(format!(
                            "workflow {} version {} is not registered",
                            aggregate.task.workflow, aggregate.task.workflow_version
                        ))
                    })?;
                let trigger = TaskEvent::from_domain(&event).map_err(task_error)?;
                // `apply` takes the aggregate by value and `mutation.children` carries only
                // the children the mutation created, so the ones the task already had are
                // kept here and put back by `absorb` below.
                let carried_children = aggregate.children.clone();
                let mut mutation = foundry_domain::apply(
                    &*workflow,
                    aggregate,
                    trigger,
                    None,
                    OffsetDateTime::now_utc(),
                )
                .await
                .map_err(task_error)?;
                for child in &mut mutation.children {
                    let reference = self
                        .child_version(&mutation.task.workflow, &child.task.workflow)
                        .ok_or_else(|| {
                            TaskDispatchError::Rejected(format!(
                                "child workflow {} is not published in the parent scope",
                                child.task.workflow
                            ))
                        })?;
                    child.task.workflow_version = reference.version;
                }
                for child in &mutation.children {
                    if child.task.id != task_id && !created.contains(&child.task.id) {
                        created.push(child.task.id);
                    }
                }
                state.persist(&mutation);
                if !mutation.issues.is_empty() {
                    // Collected, not written: a rejected event later in this batch must leave
                    // no issue or link behind, and a retry would otherwise add another copy.
                    new_issues.extend(InMemoryStore::build_task_issues(
                        &mutation.task,
                        &mutation.issues,
                    )?);
                }
                aggregate = absorb(carried_children, mutation);
                last_seq = seq;
            }
        }
        state.cursors.insert(task_id, last_seq);
        let appended: Vec<(u64, DomainEvent)> = state.events[events_before..].to_vec();
        // The task, the children it created, the events it appended and the issues it asked for
        // are written back; anything else in the live store (a comment, a freshly bound actor,
        // the `dispatch_requested` event of another task) is left untouched. Assigning `state`
        // back wholesale rolled those writes away.
        //
        // The issues and links belong to the same write: `delete_project` takes the project
        // and every task of it out of the store while this partition is still computing (it
        // does not wait for the partition), and an issue whose project is gone or a link
        // whose task is gone is a row no entry point can read or clean. The Postgres adapter
        // cannot have that state at all (`task_id references tasks(id) on delete cascade`,
        // `project_id` foreign key), so the check that keeps the two adapters equal has to
        // run before the first of these rows is written, not after them.
        let mut store = self.tasks.write().expect("lock poisoned");
        if !store.tasks.contains_key(&task_id) {
            return Ok(());
        }
        // Links are inserted first: `insert_link` is the only step here that can fail
        // (`RepoError::Duplicate`), and a failure has to leave none of this partition's rows
        // behind - a retry rebuilds the issues with fresh ids, so a leftover copy would be
        // added to rather than replaced (`build_task_issues`).
        {
            let mut links = self.task_links.write().expect("lock poisoned");
            for (_, link) in &new_issues {
                links.insert_link(link)?;
            }
        }
        {
            let mut issues = self.issues.write().expect("lock poisoned");
            for (issue, _) in &new_issues {
                issues.insert(issue.id, issue.clone());
            }
        }
        store.merge_partition(
            &state,
            &PartitionWrite {
                task_id,
                snapshot_high,
                created: &created,
                appended: &appended,
            },
        );
        Ok(())
    }

    fn apply_command(
        &self,
        state: &mut MemoryTasks,
        aggregate: &mut TaskAggregate,
        command: TaskCommand,
    ) -> Result<(), TaskDispatchError> {
        let task_id = aggregate.task.id;
        match command {
            TaskCommand::SendOperation {
                actor_id,
                operation,
                idempotency_key,
            } => {
                if state.inputs.contains(&(task_id, idempotency_key.clone())) {
                    return Ok(());
                }
                if aggregate.task.state.is_terminal() {
                    return Err(TaskDispatchError::Rejected(
                        "completed tasks accept no operation".to_string(),
                    ));
                }
                let actor = self
                    .task_actor(actor_id)
                    .ok_or_else(|| TaskDispatchError::Forbidden("unknown actor".to_string()))?;
                state.inputs.insert((task_id, idempotency_key.clone()));
                state.append(&[DomainEvent::new(
                    DomainEventKind::OperationReceived,
                    task_id,
                    actor,
                    json!({
                        "operation": operation,
                        "actor_id": actor_id,
                        "idempotency_key": idempotency_key,
                    }),
                )]);
            }
            TaskCommand::BindActor {
                role,
                account_id,
                bound_by,
            } => {
                if aggregate.task.state.is_terminal() {
                    return Err(TaskDispatchError::Rejected(
                        "completed tasks accept no role members".to_string(),
                    ));
                }
                let workflow = self
                    .pinned_workflow(&aggregate.task.workflow, aggregate.task.workflow_version)
                    .ok_or_else(|| {
                        TaskDispatchError::Rejected(format!(
                            "workflow {} version {} is not registered",
                            aggregate.task.workflow, aggregate.task.workflow_version
                        ))
                    })?;
                if workflow
                    .roles()
                    .iter()
                    .all(|spec| spec.name != role.as_str())
                {
                    return Err(TaskDispatchError::Rejected(format!(
                        "workflow {} has no role {role}",
                        aggregate.task.workflow
                    )));
                }
                if let Some(existing) = aggregate.actors.iter().find(|actor| actor.role_key == role)
                {
                    if existing.account_id == account_id {
                        return Ok(());
                    }
                    return Err(TaskDispatchError::Rejected(format!(
                        "role {role} already has an actor"
                    )));
                }

                let actor = self.task_actor(bound_by).unwrap_or(Actor::System);
                let bound = TaskActorDAO {
                    task_id,
                    role_key: role.clone(),
                    account_id,
                    active: false,
                    work: None,
                };
                state.actors.entry(task_id).or_default().push(bound.clone());
                aggregate.actors.push(bound);
                state.append(&[DomainEvent::new(
                    DomainEventKind::ActorBound,
                    task_id,
                    actor,
                    json!({ "role": role, "account_id": account_id }),
                )]);
            }
            TaskCommand::Reevaluate => {
                if aggregate.task.state != TaskState::InProgress {
                    return Ok(());
                }
                state.append(&[DomainEvent::new(
                    DomainEventKind::TaskReevaluated,
                    task_id,
                    Actor::System,
                    json!({}),
                )]);
            }
        }
        Ok(())
    }

    fn task_actor(&self, account_id: Uuid) -> Option<Actor> {
        let accounts = self.accounts.read().expect("lock poisoned");
        accounts.get(&account_id).map(account_actor)
    }
}

fn account_actor(account: &Account) -> Actor {
    match account.kind {
        AccountKind::Human => Actor::Human {
            id: account.handle.clone(),
            name: Some(account.display_name.clone()),
        },
        AccountKind::Agent => Actor::agent(account.handle.clone(), "agent"),
    }
}

/// Apply a mutation on top of the aggregate it was computed from.
///
/// `TaskMutation::children` holds only the children the mutation created, never the ones the
/// task already had. Replacing the aggregate's children with that slice dropped every child
/// storage already held, so from the second event of one batch on the aggregate said the task
/// had no children: `count_active_children(...)` answered 0 while a child was still running,
/// `working` left for `verify`, and the `complete` gate accepted the parent. Postgres appends
/// these rows the same way (`crates/adapters/postgres/src/task.rs`), and that is what keeps the
/// two adapters equal.
fn absorb(carried: Vec<ChildState>, mutation: TaskMutation) -> TaskAggregate {
    let mut children = carried;
    children.extend(mutation.children.iter().map(|child| ChildState {
        task_id: child.task.id,
        workflow: child.task.workflow.clone(),
        state: child.task.state,
        result: child.task.result.clone(),
    }));
    TaskAggregate {
        task: mutation.task,
        actors: mutation.actors,
        dependencies: mutation.dependencies,
        children,
    }
}

fn task_error(error: foundry_domain::TaskError) -> TaskDispatchError {
    match error {
        foundry_domain::TaskError::Unauthorized(message) => TaskDispatchError::Forbidden(message),
        other => TaskDispatchError::Rejected(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use foundry_domain::{StageKey, WorkflowId};

    fn project() -> Project {
        Project::new(
            "Foundry",
            None,
            "git@example.com:test/repo.git",
            Uuid::now_v7(),
        )
        .unwrap()
    }

    async fn store_with_project() -> (Arc<InMemoryStore>, Project) {
        let store = Arc::new(InMemoryStore::new());
        let project = project();
        foundry_app::ProjectRepository::insert(&*store, &project)
            .await
            .unwrap();
        (store, project)
    }

    /// `DELETE /projects/{id}` - the call that used to interleave with the write paths.
    async fn delete_project(store: &InMemoryStore, project: &Project) {
        foundry_app::ProjectRepository::delete(store, project.id, project.version)
            .await
            .expect("the project is deleted");
    }

    fn running_task(
        project_id: Uuid,
        parent_id: Option<Uuid>,
        workflow: &str,
        stage: &str,
    ) -> TaskDAO {
        let mut task = TaskDAO::new(
            project_id,
            parent_id,
            WorkflowId::new(workflow),
            1,
            format!("{workflow} task"),
            OffsetDateTime::now_utc(),
        );
        task.state = TaskState::InProgress;
        task.stage = Some(StageKey::new(stage));
        task
    }

    fn child_state_changed(parent: Uuid, child: &TaskDAO, state: TaskState) -> DomainEvent {
        DomainEvent::new(
            DomainEventKind::ChildStateChanged,
            parent,
            Actor::System,
            json!({
                "child_id": child.id,
                "child_workflow": child.workflow.as_str(),
                "child_state": state,
                "result": null,
            }),
        )
    }

    /// Every event of one batch counts the children the task already has.
    ///
    /// `development_iteration` leaves `working` on `count_active_children('code_develop') == 0`,
    /// so two `child.state_changed` events of one batch with a child still in progress must keep
    /// it in `working`. `TaskMutation::children` only carries the children of that one event, so
    /// an aggregate rebuilt from it alone loses the child after the first event and the second
    /// one counts 0 and leaves the stage while the child is still running.
    #[tokio::test]
    async fn a_batch_of_child_events_keeps_the_children_stored_before_it() {
        let store = Arc::new(InMemoryStore::new());
        store.seed_builtin_workflows().unwrap();
        let project_id = Uuid::now_v7();
        let parent = running_task(project_id, None, "development_iteration", "working");
        let child = running_task(project_id, Some(parent.id), "code_develop", "work");
        {
            let mut state = store.tasks.write().expect("lock poisoned");
            state.insert(&parent, &[], &[]).unwrap();
            state.insert(&child, &[], &[]).unwrap();
            state.append(&[
                child_state_changed(parent.id, &child, TaskState::InProgress),
                child_state_changed(parent.id, &child, TaskState::InProgress),
            ]);
        }

        let dispatcher = InMemoryTaskDispatcher::new(Arc::clone(&store));
        dispatcher.process_pending(100).await.unwrap();

        let state = store.tasks.read().expect("lock poisoned");
        let parent = state.tasks.get(&parent.id).unwrap();
        assert_eq!(
            parent.stage.as_deref(),
            Some("working"),
            "the second event counted no active child and left working while code_develop was \
             still in progress"
        );
    }

    /// A trigger that produces no event still has to move the cursor.
    ///
    /// `foundry_domain::apply` answers `unchanged` on several reachable paths (a trigger that
    /// arrives after the task completed, an operation for another stage, a platform
    /// `DispatchRequested`, a stage that declares no handler for the event), so one partition can
    /// consume an event and append none of its own. Writing the cursor only when the partition
    /// appended something left that event pending: `process_pending` selected the task on every
    /// tick and applied the same event again, and a handler whose only effect is `create_issue`
    /// added an issue per tick.
    #[tokio::test]
    async fn a_trigger_that_produces_no_event_still_moves_the_cursor() {
        let store = Arc::new(InMemoryStore::new());
        store.seed_builtin_workflows().unwrap();
        let project_id = Uuid::now_v7();
        let mut parent = running_task(project_id, None, "development_iteration", "working");
        parent.state = TaskState::Completed;
        let child = running_task(project_id, Some(parent.id), "code_develop", "work");
        {
            let mut state = store.tasks.write().expect("lock poisoned");
            state.insert(&parent, &[], &[]).unwrap();
            state.insert(&child, &[], &[]).unwrap();
            state.append(&[child_state_changed(parent.id, &child, TaskState::Completed)]);
        }

        let dispatcher = InMemoryTaskDispatcher::new(Arc::clone(&store));
        assert_eq!(
            dispatcher.process_pending(100).await.unwrap(),
            1,
            "the trigger was pending before the first round"
        );
        assert_eq!(
            dispatcher.process_pending(100).await.unwrap(),
            0,
            "the applied trigger appended no event of its own, so the cursor stayed behind and \
             every round applied it again"
        );
    }

    fn dispatch_requested(task_id: Uuid) -> DomainEvent {
        DomainEvent::new(
            DomainEventKind::DispatchRequested,
            task_id,
            Actor::System,
            json!({}),
        )
    }

    /// One partition that can never be applied must not stop the rest of the batch.
    ///
    /// The batch is `ids.sort_unstable()` and a partition whose pinned `(workflow, version)` no
    /// longer resolves fails on every tick (its cursor never advances), so returning its error
    /// left every id sorted after it unprocessed on every tick as well - the state
    /// `crates/app/src/task/service.rs` documents as real.
    #[tokio::test]
    async fn a_partition_that_cannot_be_applied_does_not_stop_the_rest_of_the_batch() {
        let store = Arc::new(InMemoryStore::new());
        store.seed_builtin_workflows().unwrap();
        let project_id = Uuid::now_v7();
        let mut broken = running_task(
            project_id,
            None,
            "workflow_that_no_longer_exists",
            "working",
        );
        broken.id = Uuid::from_u128(1);
        let mut live = running_task(project_id, None, "development_iteration", "working");
        live.id = Uuid::from_u128(2);
        {
            let mut state = store.tasks.write().expect("lock poisoned");
            state.insert(&broken, &[], &[]).unwrap();
            state.insert(&live, &[], &[]).unwrap();
            state.append(&[dispatch_requested(broken.id), dispatch_requested(live.id)]);
        }

        let dispatcher = InMemoryTaskDispatcher::new(Arc::clone(&store));
        assert_eq!(
            dispatcher.process_pending(100).await.unwrap(),
            1,
            "the rejected partition returned its error and the task sorted behind it was never \
             dispatched"
        );
    }

    /// A trigger whose task row is gone must not keep a slot in the page.
    ///
    /// `dispatch_ready` selects the task under the read lock and appends under the write lock, so
    /// a project deletion that lands in between leaves a `dispatch_requested` behind for an id
    /// nobody can dispatch; `delete_project` has already run and cannot clean it. Every tick
    /// reselected it, and once enough of them had accumulated they filled the `limit` slots and
    /// pushed the real pending tasks out of the page for good.
    #[tokio::test]
    async fn an_event_of_a_task_that_is_gone_is_dropped_instead_of_filling_the_page() {
        let store = Arc::new(InMemoryStore::new());
        store.seed_builtin_workflows().unwrap();
        let project_id = Uuid::now_v7();
        // Sorted before the live task, so with `limit = 1` the orphan owns the only slot.
        let mut ghost = running_task(project_id, None, "development_iteration", "working");
        ghost.id = Uuid::from_u128(1);
        let mut live = running_task(project_id, None, "development_iteration", "working");
        live.id = Uuid::from_u128(2);
        {
            let mut state = store.tasks.write().expect("lock poisoned");
            state.insert(&ghost, &[], &[]).unwrap();
            state.append(&[dispatch_requested(ghost.id)]);
            state.insert(&live, &[], &[]).unwrap();
            state.append(&[dispatch_requested(live.id)]);
            state.tasks.remove(&ghost.id);
        }

        let dispatcher = InMemoryTaskDispatcher::new(Arc::clone(&store));
        assert_eq!(
            dispatcher.process_pending(1).await.unwrap(),
            0,
            "a partition without a task row applied nothing"
        );
        assert_eq!(
            dispatcher.process_pending(1).await.unwrap(),
            1,
            "the event of the deleted task kept the only slot and the live task was never seen"
        );
        let state = store.tasks.read().expect("lock poisoned");
        assert!(
            state
                .events
                .iter()
                .all(|(_, event)| event.aggregate_id != ghost.id),
            "an event that no aggregate can apply was left in the log"
        );
    }

    /// `dispatch_ready` re-checks the task under the lock it appends under.
    ///
    /// The ids come from the read lock and the write happens after it is released; a task that a
    /// project deletion removed in that window must not be woken, or the log keeps an event for
    /// an aggregate nobody can dispatch and nobody can clean.
    #[tokio::test]
    async fn a_task_deleted_between_selection_and_append_is_not_woken() {
        let store = Arc::new(InMemoryStore::new());
        store.seed_builtin_workflows().unwrap();
        let project_id = Uuid::now_v7();
        let mut pending = running_task(project_id, None, "development_iteration", "working");
        pending.state = TaskState::Pending;
        {
            let mut state = store.tasks.write().expect("lock poisoned");
            state.insert(&pending, &[], &[]).unwrap();
        }
        // The window `dispatch_ready` has between its two locks.
        store
            .tasks
            .write()
            .expect("lock poisoned")
            .tasks
            .remove(&pending.id);

        let dispatcher = InMemoryTaskDispatcher::new(Arc::clone(&store));
        assert!(
            dispatcher.wake(&[pending.id]).is_empty(),
            "a task row that is gone was woken anyway"
        );
        let state = store.tasks.read().expect("lock poisoned");
        assert!(
            state.events.is_empty(),
            "the wake appended an event for a task that no longer exists"
        );
    }

    /// An issue names the task whose mutation asked for it, in the Postgres form.
    ///
    /// `IssueSource.reference` is the only pointer back from an issue to the run that produced
    /// it. The Postgres adapter writes `<workflow>:<task id>` of the task that ran the mutation
    /// (`persist_created_issues`); this adapter used to write the id of the *link* task - a child
    /// task when the workflow created one - so the same domain event produced different data on
    /// the two backends.
    #[test]
    fn a_created_issue_names_the_task_that_asked_for_it() {
        let project_id = Uuid::now_v7();
        let host = running_task(project_id, None, "development_iteration", "working");
        let child_id = Uuid::now_v7();
        let spec = foundry_domain::TaskIssueCreate {
            kind: "task_request".to_string(),
            title: "Add the thing".to_string(),
            description: "why".to_string(),
            relation: "produces".to_string(),
            pool: None,
            task: None,
            link_task_id: Some(child_id),
        };

        let built = InMemoryStore::build_task_issues(&host, &[spec]).unwrap();
        let (issue, link) = &built[0];
        assert_eq!(
            issue.source.reference.as_deref(),
            Some(format!("development_iteration:{}", host.id).as_str()),
            "the source reference has to name the task that ran the mutation, like Postgres"
        );
        assert_eq!(
            link.task_id, child_id,
            "the link still points at the task the issue was created for"
        );
    }

    /// A trigger another writer appends for this task while a partition runs stays pending.
    ///
    /// The boundary `merge_partition` uses to carry them over is the sequence number the live
    /// store had when the partition cloned it, not the clone's own last number: the partition
    /// appends its own events to the clone, so the latter is `snapshot_high + k`. A concurrent
    /// trigger whose sequence number landed in `(snapshot_high, snapshot_high + k]` was neither
    /// applied (it is not in the clone) nor carried (it is not above the boundary), and the
    /// cursor written afterwards passed it - `pending` skips it and `process_pending` no longer
    /// selects the task, so a parent never saw its child finish.
    #[tokio::test]
    async fn a_concurrent_trigger_is_not_skipped_by_the_cursor_of_a_running_partition() {
        let store = Arc::new(InMemoryStore::new());
        store.seed_builtin_workflows().unwrap();
        let project_id = Uuid::now_v7();
        let parent = running_task(project_id, None, "development_iteration", "working");
        let child = running_task(project_id, Some(parent.id), "code_develop", "work");
        {
            let mut state = store.tasks.write().expect("lock poisoned");
            state.insert(&parent, &[], &[]).unwrap();
            state.insert(&child, &[], &[]).unwrap();
            state.append(&[child_state_changed(
                parent.id,
                &child,
                TaskState::InProgress,
            )]);
        }

        let (mut partition, snapshot_high) = {
            let state = store.tasks.read().expect("lock poisoned");
            let snapshot_high = state.events.last().map(|(seq, _)| *seq).unwrap_or_default();
            (state.clone(), snapshot_high)
        };
        // The partition applies the trigger and appends an event of its own.
        let events_before = partition.events.len();
        partition.append(&[child_state_changed(
            parent.id,
            &child,
            TaskState::InProgress,
        )]);
        let appended: Vec<(u64, DomainEvent)> = partition.events[events_before..].to_vec();
        // Another partition appends a second `child.state_changed` for the same task in the
        // meantime; its live sequence number is `snapshot_high + 1`.
        let concurrent = child_state_changed(parent.id, &child, TaskState::Completed);
        store
            .tasks
            .write()
            .expect("lock poisoned")
            .append(std::slice::from_ref(&concurrent));

        {
            let mut state = store.tasks.write().expect("lock poisoned");
            state.merge_partition(
                &partition,
                &PartitionWrite {
                    task_id: parent.id,
                    snapshot_high,
                    created: &[],
                    appended: &appended,
                },
            );
        }

        let state = store.tasks.read().expect("lock poisoned");
        let cursor = state.cursors[&parent.id];
        let pending: Vec<Uuid> = state
            .pending(parent.id, cursor)
            .into_iter()
            .map(|(_, event)| event.id)
            .collect();
        assert_eq!(
            pending,
            vec![concurrent.id],
            "the trigger another writer appended during the partition was left below the cursor"
        );
    }

    /// A task another writer deleted while a partition ran is not written back.
    ///
    /// The partition clones the whole store, so "in the snapshot, not in the live store" also
    /// holds every task a concurrent `delete_project` removed - of another project too, which
    /// the guard on this partition's own `task_id` does not cover. Writing those back
    /// resurrected them under a project that no longer exists: `list(project_id)` returned
    /// them, `dispatch_ready` woke them and `process_partition` advanced them.
    #[tokio::test]
    async fn a_partition_merge_does_not_resurrect_a_concurrently_deleted_task() {
        let store = Arc::new(InMemoryStore::new());
        store.seed_builtin_workflows().unwrap();
        let project_id = Uuid::now_v7();
        let other_project_id = Uuid::now_v7();
        let parent = running_task(project_id, None, "development_iteration", "working");
        let other = running_task(other_project_id, None, "code_develop", "work");
        {
            let mut state = store.tasks.write().expect("lock poisoned");
            state.insert(&parent, &[], &[]).unwrap();
            state.insert(&other, &[], &[]).unwrap();
        }

        let mut partition = store.tasks.read().expect("lock poisoned").clone();
        // No event was appended yet, so the clone-time boundary is 0.
        let snapshot_high = partition
            .events
            .last()
            .map(|(seq, _)| *seq)
            .unwrap_or_default();
        // The partition applies a mutation that creates a child.
        let child = running_task(project_id, Some(parent.id), "code_develop", "work");
        let events_before = partition.events.len();
        partition.tasks.insert(child.id, child.clone());
        partition.dependencies.insert(child.id, Vec::new());
        partition.append(&[DomainEvent::new(
            DomainEventKind::ChildCreated,
            parent.id,
            Actor::System,
            json!({ "child_id": child.id, "child_workflow": child.workflow.as_str() }),
        )]);
        let appended: Vec<(u64, DomainEvent)> = partition.events[events_before..].to_vec();
        // Another request deletes the other project while the partition is still running.
        store
            .tasks
            .write()
            .expect("lock poisoned")
            .delete_project(other_project_id);

        {
            let mut state = store.tasks.write().expect("lock poisoned");
            state.merge_partition(
                &partition,
                &PartitionWrite {
                    task_id: parent.id,
                    snapshot_high,
                    created: &[child.id],
                    appended: &appended,
                },
            );
        }

        let state = store.tasks.read().expect("lock poisoned");
        assert!(
            !state.tasks.contains_key(&other.id),
            "a task the concurrent `delete_project` removed was written back"
        );
        assert!(
            !state.dependencies.contains_key(&other.id),
            "the dependencies of the resurrected task were written back too"
        );
        assert!(
            state.tasks.contains_key(&child.id),
            "the child this partition created has to be written"
        );
    }

    /// Every `(limit, offset)` a caller can hand in names a page of an existing list.
    ///
    /// The page is the tail window `order by created_at desc, id desc limit $2 offset $3`
    /// selects in Postgres, so the two adapters answer the same request the same way. The
    /// arithmetic is closed over the whole `i64` domain: an offset past the end is an empty page,
    /// a limit of 0 or a negative one is an empty page, and neither `offset + limit` (which
    /// overflowed at the top of the domain) nor a slice with `start > end` is ever built.
    #[tokio::test]
    async fn a_page_of_comments_is_named_by_any_pair_of_numbers() {
        let (store, project) = store_with_project().await;
        let task = running_task(project.id, None, "code_develop", "work");
        store
            .insert(&task, &[], &[])
            .await
            .expect("the task the comments belong to is inserted");
        let author = Uuid::now_v7();
        let task_id = task.id;
        let start = OffsetDateTime::now_utc();
        for index in 0..3_i64 {
            store
                .add_comment(&TaskCommentDAO {
                    id: Uuid::now_v7(),
                    task_id,
                    author_account_id: author,
                    body: format!("comment {index}"),
                    created_at: start + time::Duration::seconds(index),
                })
                .await
                .unwrap();
        }

        let page = |limit: i64, offset: i64| {
            let store = store.clone();
            async move {
                store
                    .comments(task_id, limit, offset)
                    .await
                    .unwrap()
                    .into_iter()
                    .map(|row| row.body)
                    .collect::<Vec<String>>()
            }
        };

        // The newest page first, then the one before it, then nothing.
        assert_eq!(page(2, 0).await, ["comment 1", "comment 2"]);
        assert_eq!(page(2, 2).await, ["comment 0"]);
        assert!(page(2, 3).await.is_empty());
        // An offset at the top of the domain is a page past the end, not a panic. `offset +
        // limit` used to overflow there (debug) or wrap to a negative (release), placing the
        // start of the window after its end.
        assert!(page(50, i64::MAX).await.is_empty());
        assert!(page(1, i64::MAX - 1).await.is_empty());
        assert_eq!(
            page(i64::MAX, 0).await,
            ["comment 0", "comment 1", "comment 2"]
        );
        // A limit of 0 or below gives no page; a negative offset counts as 0, as in the query
        // the Postgres adapter runs.
        assert!(page(0, 0).await.is_empty());
        assert!(page(-1, 0).await.is_empty());
        assert_eq!(page(2, -1).await, ["comment 1", "comment 2"]);

        // A task without comments keeps answering the same way.
        let empty = running_task(project.id, None, "code_develop", "work");
        store
            .insert(&empty, &[], &[])
            .await
            .expect("the empty task is inserted");
        assert!(
            store
                .comments(empty.id, 50, i64::MAX)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(store.comments(empty.id, 50, 0).await.unwrap().is_empty());
    }

    /// A task is not written into a project that is no longer there.
    ///
    /// `TaskService::create_task` (`create_task_with_dependencies`, `spawn_children` alike)
    /// checks the project, reads the parent and *then* writes, so a `DELETE /projects/{id}`
    /// landing in between used to store the task and its `TaskCreated`/`ChildCreated` events
    /// under a project row that was already gone. Nothing could reach that task again - there
    /// is no single-task delete here, `list` takes a project id and `delete_project` only
    /// removes the rows it can see - while `dispatch_ready` kept waking it and
    /// `process_partition` kept advancing it. Postgres refuses the same write on
    /// `tasks.project_id references projects (id)`.
    #[tokio::test]
    async fn a_task_is_not_written_into_a_project_that_is_gone() {
        let (store, project) = store_with_project().await;
        let task = running_task(project.id, None, "code_develop", "work");
        let event = DomainEvent::new(
            DomainEventKind::TaskCreated,
            task.id,
            Actor::System,
            json!({ "title": task.title }),
        );

        delete_project(&store, &project).await;

        assert!(matches!(
            store.insert(&task, &[], std::slice::from_ref(&event)).await,
            Err(RepoError::NotFound)
        ));
        let state = store.tasks.read().expect("lock poisoned");
        assert!(
            !state.tasks.contains_key(&task.id),
            "the task of a deleted project was stored"
        );
        assert!(
            !state.events.iter().any(|(_, stored)| stored.id == event.id),
            "the event of a task that was refused was stored"
        );
    }

    /// A task is not written against a parent or a dependency that is not there.
    ///
    /// The other two references `migrations/0006_tasks.sql` makes foreign keys -
    /// `tasks.parent_id references tasks (id)` and `task_dependencies.depends_on_task_id
    /// references tasks (id)`. A parent task deleted between the caller's read and the write
    /// used to leave a child that `list(project_id)` returned and `is_ready` waited for
    /// forever.
    #[tokio::test]
    async fn a_task_is_not_written_against_a_task_that_is_gone() {
        let (store, project) = store_with_project().await;
        let missing = Uuid::now_v7();

        let orphan = running_task(project.id, Some(missing), "code_develop", "work");
        assert!(matches!(
            store.insert(&orphan, &[], &[]).await,
            Err(RepoError::NotFound)
        ));
        assert!(
            !store
                .tasks
                .read()
                .expect("lock poisoned")
                .tasks
                .contains_key(&orphan.id),
            "the child of a parent that is not there was stored"
        );

        let sequenced = running_task(project.id, None, "code_develop", "work");
        assert!(matches!(
            store.insert(&sequenced, &[missing], &[]).await,
            Err(RepoError::NotFound)
        ));
        assert!(
            !store
                .tasks
                .read()
                .expect("lock poisoned")
                .tasks
                .contains_key(&sequenced.id),
            "the task that depends on a task that is not there was stored"
        );

        // A parent and a dependency that are there are still written.
        let parent = running_task(project.id, None, "development_iteration", "working");
        store.insert(&parent, &[], &[]).await.unwrap();
        let child = running_task(project.id, Some(parent.id), "code_develop", "work");
        store.insert(&child, &[parent.id], &[]).await.unwrap();
        assert!(
            store
                .tasks
                .read()
                .expect("lock poisoned")
                .tasks
                .contains_key(&child.id)
        );
    }

    /// A comment is not written for a task that is no longer there.
    ///
    /// `TaskService::add_comment` loads the task and then writes the comment, so a `DELETE
    /// /projects/{id}` landing in between left a comment in `MemoryTasks.comments` whose
    /// `task_id` no longer existed: `comments()` selects by task id, so it could never be read
    /// again, and the `Vec` only grows. Postgres refuses it on `task_comments.task_id
    /// references tasks (id)`.
    #[tokio::test]
    async fn a_comment_is_not_written_for_a_task_that_is_gone() {
        let (store, project) = store_with_project().await;
        let task = running_task(project.id, None, "code_develop", "work");
        store.insert(&task, &[], &[]).await.unwrap();
        let at = OffsetDateTime::now_utc();
        let comment = |id: Uuid, body: &str| TaskCommentDAO {
            id,
            task_id: task.id,
            author_account_id: Uuid::now_v7(),
            body: body.to_string(),
            created_at: at,
        };
        store
            .add_comment(&comment(Uuid::now_v7(), "sent"))
            .await
            .unwrap();

        delete_project(&store, &project).await;

        assert!(matches!(
            store.add_comment(&comment(Uuid::now_v7(), "late")).await,
            Err(RepoError::NotFound)
        ));
        let state = store.tasks.read().expect("lock poisoned");
        assert_eq!(
            state.comments.len(),
            0,
            "the comment of a deleted task was stored"
        );
    }

    /// Whatever the interleaving of a write and a `delete_project` of the same project, no
    /// task row is left pointing at a project that is not there.
    ///
    /// The two take their locks in the same order (`projects` then `tasks`), so whichever
    /// reaches `projects` first decides: the other sees the rows it left. Before the write
    /// path took the `projects` lock at all, the insert only needed `tasks` and slipped in
    /// after `delete_project` had already picked the rows it would remove.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_delete_and_a_write_of_one_project_leave_no_orphan() {
        for _ in 0..16 {
            let (store, project) = store_with_project().await;
            let mut writers = Vec::new();
            for _ in 0..4 {
                let store = store.clone();
                let task = running_task(project.id, None, "code_develop", "work");
                writers.push(tokio::spawn(async move {
                    let event = DomainEvent::new(
                        DomainEventKind::TaskCreated,
                        task.id,
                        Actor::System,
                        json!({ "title": task.title }),
                    );
                    store
                        .insert(&task, &[], std::slice::from_ref(&event))
                        .await
                        .map(|()| task.id)
                }));
            }
            let deletion = {
                let store = store.clone();
                let (id, version) = (project.id, project.version);
                tokio::spawn(async move {
                    foundry_app::ProjectRepository::delete(&*store, id, version).await
                })
            };
            for writer in writers {
                let stored = writer.await.expect("the writer does not panic");
                // A refused write is the answer once the project is gone.
                if let Err(error) = &stored {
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

            let state = store.tasks.read().expect("lock poisoned");
            let projects = store.projects.read().expect("lock poisoned");
            for task in state.tasks.values() {
                assert!(
                    projects.contains_key(&task.project_id),
                    "a task written while its project was deleted stayed behind"
                );
            }
            for (_, event) in &state.events {
                assert!(
                    state.tasks.contains_key(&event.aggregate_id),
                    "the event of a task that did not stay behind was left in the log"
                );
            }
        }
    }
}
