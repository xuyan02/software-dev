//! The in-memory `TaskDispatcher`: what a tick wakes, and which partitions it advances.

use crate::InMemoryStore;
use fornax_app::{TaskCommand, TaskDispatchError, TaskDispatcher};
use fornax_domain::{Actor, DomainEvent, DomainEventKind, TaskState};
use serde_json::json;
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

/// The in-memory `TaskDispatcher`: it wakes the Ready tasks of the store it was built over and
/// runs one partition of a task at a time.
///
/// Two differences from the Postgres dispatcher matter to a caller. `skip_human_review` is not
/// implemented: a task that lands in `human_review` stays there (see the crate documentation),
/// where the Postgres dispatcher auto-approves it. And the `woken` set is kept per process, so a
/// restart may append another `DispatchRequested` for a task this process had already woken - a
/// workflow has to tolerate that replay (see the `TaskDispatcher` contract in `fornax-app`).
///
/// `new` takes an `Arc` to the store the rest of the process writes: the dispatcher reads and
/// appends through that one store, and its `woken` set only covers the tasks woken through this
/// instance, so every dispatcher of one process has to share the same store.
pub struct InMemoryTaskDispatcher {
    store: Arc<InMemoryStore>,
    /// Ready tasks already woken by this process.
    woken: Mutex<HashSet<Uuid>>,
}

impl InMemoryTaskDispatcher {
    /// Build a dispatcher over `store`, the store the other repositories and dispatchers of
    /// this process use.
    pub fn new(store: Arc<InMemoryStore>) -> Self {
        Self {
            store,
            woken: Mutex::new(HashSet::new()),
        }
    }
}

#[async_trait::async_trait]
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
        // The aggregates the store knows hold an unconsumed trigger - not a filtered, sorted
        // copy of the whole event log, which is what one tick used to pay for.
        let ids: Vec<Uuid> = {
            let state = self.store.tasks.read().expect("lock poisoned");
            state.pending_aggregates(limit.max(0) as usize)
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

impl InMemoryTaskDispatcher {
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
    pub(crate) fn wake(&self, ids: &[Uuid]) -> Vec<Uuid> {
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
