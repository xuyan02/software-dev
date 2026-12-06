//! The rows the in-memory Task store keeps, and how one partition's results are written back.
//!
//! The store holds the aggregate, its projections and the event log under one lock, which gives
//! the same serialization guarantee the Postgres adapter gets from the consumer cursor row.
//!
//! Every projection is indexed by the key the read paths ask for: comments by task, events by
//! aggregate, tasks by project and a task's children by parent. The read paths (`comments`,
//! `operations`, the dispatcher's pending scan, one partition's view) are reached with a project
//! or task id, so an unindexed store answered each of them by scanning everything this process
//! had ever written and the cost of one page grew with the whole history.

use fornax_app::RepoError;
use fornax_domain::{
    ChildState, DependencyState, DomainEvent, DomainEventKind, TaskActorDAO, TaskAggregate,
    TaskCommentDAO, TaskDAO, TaskMutation,
};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::ops::Bound::{Excluded, Unbounded};
use uuid::Uuid;

#[derive(Clone, Default)]
pub(crate) struct MemoryTasks {
    pub(crate) tasks: HashMap<Uuid, TaskDAO>,
    /// Tasks per project, the index `delete_project` uses: a project delete costs the rows of
    /// that project instead of a scan of every task this process ever stored.
    pub(crate) by_project: HashMap<Uuid, HashSet<Uuid>>,
    /// Children per parent, the index `partition_view` narrows an aggregate with.
    pub(crate) children: HashMap<Uuid, HashSet<Uuid>>,
    pub(crate) dependencies: HashMap<Uuid, Vec<Uuid>>,
    pub(crate) actors: HashMap<Uuid, Vec<TaskActorDAO>>,
    /// Comments per task, ordered by `(created_at, id)`.
    ///
    /// `comments()` asks for one page of one task, and the Postgres adapter answers it with
    /// `where task_id = $1 order by created_at desc, id desc limit $2 offset $3`. Kept as one
    /// `Vec` across all tasks, the page was computed by filtering the whole store and sorting
    /// every match, so its cost grew with comments of unrelated tasks.
    pub(crate) comments: HashMap<Uuid, Vec<TaskCommentDAO>>,
    /// `task_comments.id` -> the task whose rows hold it, the table's primary key.
    ///
    /// `comments` is keyed by task, so a second write of an id that another task's list holds
    /// would not be seen there: Postgres refuses it (`id uuid primary key`, SQLSTATE 23505) and
    /// this store has to answer the same. Only `add_comment` and the task delete touch it - a
    /// partition neither reads nor writes comments.
    pub(crate) comment_ids: HashMap<Uuid, Uuid>,
    pub(crate) inputs: HashSet<(Uuid, String)>,
    /// The event log, ascending by sequence number - the history `operations()` pages through.
    pub(crate) events: Vec<(u64, DomainEvent)>,
    /// Sequence numbers per aggregate, ascending: the index `pending`, `operations` and
    /// `drop_events_of` start from, so none of them walks the whole log.
    pub(crate) events_by_aggregate: HashMap<Uuid, Vec<u64>>,
    /// The trigger sequence numbers per aggregate, ascending.
    pub(crate) triggers: HashMap<Uuid, BTreeSet<u64>>,
    /// Aggregates that may hold a trigger above their cursor - what `pending_aggregates` hands
    /// to the dispatcher. Maintained on append and on cursor advance, so one tick costs the
    /// aggregates that have something to do rather than the whole event log.
    pub(crate) unconsumed: HashSet<Uuid>,
    pub(crate) cursors: HashMap<Uuid, u64>,
    seq: u64,
}

/// What `process_partition` hands to `MemoryTasks::merge_partition`: the facts only the
/// partition that ran knows, which cannot be re-derived from the view it worked on.
pub(crate) struct PartitionWrite<'a> {
    pub(crate) task_id: Uuid,
    /// Highest sequence number the live store held when the partition copied its view, read
    /// before the partition appended any event of its own.
    pub(crate) snapshot_high: u64,
    /// Tasks this partition created, taken from the mutations it applied. Never inferred from
    /// a view-minus-live difference: that difference also matches rows another writer deleted
    /// while the partition was running.
    pub(crate) created: &'a [Uuid],
    /// Events this partition appended, in the order it appended them.
    pub(crate) appended: &'a [(u64, DomainEvent)],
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
        // `tasks.id` is a primary key in Postgres, where the duplicate is SQLSTATE 23505 and
        // `map_write_error` turns it into `RepoError::Duplicate` (409, not 500).
        if self.tasks.contains_key(&task.id) {
            return Err(RepoError::Duplicate(format!("task {}", task.id)));
        }
        self.put_task(task.clone());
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

    /// Store a task row and keep the two indexes this method owns in step: `by_project` and
    /// `children`.
    ///
    /// Every write of a task row goes through here - `insert`, `persist`, `merge_partition` -
    /// because a row stored without its `by_project`/`children` entries is a row the project
    /// delete and the partition view cannot find. `dependencies` is not maintained here: the
    /// callers that have dependencies write it themselves (`insert`, `persist`,
    /// `merge_partition`), so a new write path that only calls `put_task` has to add that index
    /// too or `is_ready`/`aggregate` will not see the dependency.
    fn put_task(&mut self, task: TaskDAO) {
        if let Some(previous) = self.tasks.insert(task.id, task.clone()) {
            if previous.project_id != task.project_id
                && let Some(ids) = self.by_project.get_mut(&previous.project_id)
            {
                ids.remove(&task.id);
            }
            if previous.parent_id != task.parent_id
                && let Some(parent_id) = previous.parent_id
                && let Some(children) = self.children.get_mut(&parent_id)
            {
                children.remove(&task.id);
            }
        }
        self.by_project
            .entry(task.project_id)
            .or_default()
            .insert(task.id);
        if let Some(parent_id) = task.parent_id {
            self.children.entry(parent_id).or_default().insert(task.id);
        }
    }

    /// Remove one task row and everything keyed off that id.
    fn remove_task_row(&mut self, id: Uuid) {
        let Some(task) = self.tasks.remove(&id) else {
            return;
        };
        if let Some(ids) = self.by_project.get_mut(&task.project_id) {
            ids.remove(&id);
            if ids.is_empty() {
                self.by_project.remove(&task.project_id);
            }
        }
        if let Some(parent_id) = task.parent_id
            && let Some(children) = self.children.get_mut(&parent_id)
        {
            children.remove(&id);
            if children.is_empty() {
                self.children.remove(&parent_id);
            }
        }
        self.children.remove(&id);
        self.dependencies.remove(&id);
        self.actors.remove(&id);
        if let Some(comments) = self.comments.remove(&id) {
            for comment in &comments {
                self.comment_ids.remove(&comment.id);
            }
        }
        self.inputs.retain(|(task_id, _)| *task_id != id);
        self.drop_events_of(id);
        self.cursors.remove(&id);
    }

    pub(crate) fn append(&mut self, events: &[DomainEvent]) {
        for event in events {
            self.seq += 1;
            let seq = self.seq;
            self.push_event(seq, event.clone());
        }
    }

    /// Add one event to the log and to the indexes that point at it.
    fn push_event(&mut self, seq: u64, event: DomainEvent) {
        let aggregate_id = event.aggregate_id;
        if is_trigger(event.kind) {
            self.triggers.entry(aggregate_id).or_default().insert(seq);
            if self
                .cursors
                .get(&aggregate_id)
                .is_none_or(|cursor| seq > *cursor)
            {
                self.unconsumed.insert(aggregate_id);
            }
        }
        self.events_by_aggregate
            .entry(aggregate_id)
            .or_default()
            .push(seq);
        self.events.push((seq, event));
    }

    fn event_at(&self, seq: u64) -> Option<&DomainEvent> {
        self.events
            .binary_search_by_key(&seq, |(stored, _)| *stored)
            .ok()
            .map(|index| &self.events[index].1)
    }

    fn aggregate_events(&self, aggregate: Uuid) -> &[u64] {
        self.events_by_aggregate
            .get(&aggregate)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    /// Remove one event from the log and from the indexes that point at it.
    fn remove_event(&mut self, seq: u64) -> Option<DomainEvent> {
        let index = self
            .events
            .binary_search_by_key(&seq, |(stored, _)| *stored)
            .ok()?;
        let (_, event) = self.events.remove(index);
        let aggregate_id = event.aggregate_id;
        if let Some(seqs) = self.events_by_aggregate.get_mut(&aggregate_id)
            && let Ok(at) = seqs.binary_search(&seq)
        {
            seqs.remove(at);
        }
        if self
            .events_by_aggregate
            .get(&aggregate_id)
            .is_some_and(Vec::is_empty)
        {
            self.events_by_aggregate.remove(&aggregate_id);
        }
        if let Some(seqs) = self.triggers.get_mut(&aggregate_id) {
            seqs.remove(&seq);
        }
        if self
            .triggers
            .get(&aggregate_id)
            .is_some_and(BTreeSet::is_empty)
        {
            self.triggers.remove(&aggregate_id);
        }
        self.refresh_unconsumed(aggregate_id);
        Some(event)
    }

    /// Re-derive one aggregate's entry in `unconsumed` from its cursor.
    fn refresh_unconsumed(&mut self, aggregate: Uuid) {
        let cursor = self.cursors.get(&aggregate).copied().unwrap_or_default();
        let pending = self
            .triggers
            .get(&aggregate)
            .is_some_and(|seqs| seqs.range((Excluded(cursor), Unbounded)).next().is_some());
        if pending {
            self.unconsumed.insert(aggregate);
        } else {
            self.unconsumed.remove(&aggregate);
        }
    }

    /// The sequence number appends continue from.
    ///
    /// `partition_view` starts the view there, so everything above it is what the view appended.
    pub(crate) fn seq_base(&self) -> u64 {
        self.seq
    }

    /// The events appended above `base`, in the order they were appended.
    pub(crate) fn appended_above(&self, base: u64) -> Vec<(u64, DomainEvent)> {
        self.events
            .iter()
            .filter(|(seq, _)| *seq > base)
            .cloned()
            .collect()
    }

    /// The highest sequence number this store holds.
    pub(crate) fn highest_seq(&self) -> u64 {
        self.events.last().map(|(seq, _)| *seq).unwrap_or_default()
    }

    /// The aggregates that may have a trigger above their cursor, at most `limit` of them.
    ///
    /// This is what one dispatcher tick iterates. Reading it off the log instead meant every
    /// tick filtered and sorted every event the process had ever appended, and the event log
    /// only shrinks when a project is deleted.
    pub(crate) fn pending_aggregates(&self, limit: usize) -> Vec<Uuid> {
        let mut ids: Vec<Uuid> = self.unconsumed.iter().copied().collect();
        ids.sort_unstable();
        ids.truncate(limit);
        ids
    }

    /// One page of one aggregate's events, newest first.
    pub(crate) fn page_of_events(
        &self,
        aggregate: Uuid,
        limit: usize,
        offset: usize,
    ) -> Vec<&DomainEvent> {
        self.aggregate_events(aggregate)
            .iter()
            .rev()
            .skip(offset)
            .take(limit)
            .filter_map(|seq| self.event_at(*seq))
            .collect()
    }

    /// Remove every task in a project and the rows that key off those tasks.
    /// Returns the removed task ids so callers can clean separate stores.
    pub(crate) fn delete_project(&mut self, project_id: Uuid) -> Vec<Uuid> {
        let ids: Vec<Uuid> = self
            .by_project
            .remove(&project_id)
            .unwrap_or_default()
            .into_iter()
            .collect();
        for id in &ids {
            self.remove_task_row(*id);
        }
        // A task of another project may depend on one of these rows: the dependency list is
        // dropped rather than left pointing at a task that no longer exists, which is what
        // `task_dependencies.depends_on_task_id references tasks (id)` answers in Postgres.
        self.dependencies.retain(|task_id, dependencies| {
            !ids.contains(task_id) && !dependencies.iter().any(|id| ids.contains(id))
        });
        ids
    }

    /// Drop the events of an aggregate that is no longer in the store.
    ///
    /// `delete_project` removes the events it can see, but an event appended after it ran - by
    /// `dispatch_ready`, which selects the task under the read lock and appends under the write
    /// lock - survives it. No consumer can apply such an event (`process_partition` has no
    /// aggregate to apply it to), so it is removed instead of being selected again on every
    /// tick. The task row is re-checked under the caller's write lock: a task that still exists
    /// keeps its events.
    pub(crate) fn drop_events_of(&mut self, task_id: Uuid) {
        if self.tasks.contains_key(&task_id) {
            return;
        }
        let seqs: Vec<u64> = self.aggregate_events(task_id).to_vec();
        for seq in seqs {
            self.remove_event(seq);
        }
        self.unconsumed.remove(&task_id);
        self.cursors.remove(&task_id);
    }

    /// Write one partition's results into the live store.
    ///
    /// `process_partition` works on a view because workflow calls may await, and it used to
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
    /// the view over it either rolled that write back or resurrected a row somebody had
    /// just deleted.
    pub(crate) fn merge_partition(&mut self, partition: &MemoryTasks, write: &PartitionWrite<'_>) {
        let PartitionWrite {
            task_id,
            snapshot_high,
            created,
            appended,
        } = *write;
        // The project was deleted while this partition was running (`delete_project`
        // takes the project and every task of it out of the live store without waiting
        // for an in-flight partition). Writing the view back would resurrect the
        // task, its actors, inputs, cursor and events under a project that no longer
        // exists - an orphan `list(project_id)` returns and `process_pending` keeps
        // dispatching.
        if !self.tasks.contains_key(&task_id) {
            return;
        }
        // `created` is what this partition's mutations created, not "in the view but
        // not in the live store": the view used to be the whole store, so that difference also
        // held every task another writer removed while the partition was running (a
        // `delete_project` of another project does not touch this task and so passes the
        // guard above). Writing those back resurrected deleted tasks under a project that
        // no longer exists - `list(project_id)` returned them, `dispatch_ready` woke them
        // and `process_partition` advanced them, while every issue they asked for belonged
        // to a project `project_quality` answers `NotFound` for.
        if let Some(task) = partition.tasks.get(&task_id) {
            self.put_task(task.clone());
        }
        if let Some(dependencies) = partition.dependencies.get(&task_id) {
            self.dependencies.insert(task_id, dependencies.clone());
        }
        for id in created {
            let Some(task) = partition.tasks.get(id) else {
                continue;
            };
            self.put_task(task.clone());
            if let Some(dependencies) = partition.dependencies.get(id) {
                self.dependencies.insert(*id, dependencies.clone());
            }
        }
        // Actors are merged row by row, not replaced: the view this partition worked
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
        // Every trigger event the live store held when the partition copied its view has a
        // sequence number at or below `snapshot_high`, and that number is the copy-time one,
        // not the view's own last number: this partition appends its own events to the view, so
        // the view's last sequence number is `snapshot_high + k` for the `k` events it made, and
        // using it as the boundary swallowed concurrent triggers. Events for this task above
        // `snapshot_high` were appended by another writer while the partition was running;
        // the partition did not apply them, so they have to stay pending. They are moved to
        // the end of the log after the events this partition produced, which keeps the single
        // cursor a prefix of what has been applied. A concurrent `child.state_changed` for
        // this task that landed in `(snapshot_high, snapshot_high + k]` used to stay where it
        // was and then got a lower sequence number than the cursor written below - left in
        // the log but never applied: `pending` skips it and `process_pending` no longer
        // selects the aggregate, so a parent never saw its child finish.
        let concurrent: Vec<u64> = self
            .aggregate_events(task_id)
            .iter()
            .copied()
            .filter(|seq| *seq > snapshot_high)
            .collect();
        let mut carried = Vec::with_capacity(concurrent.len());
        for seq in concurrent {
            if let Some(event) = self.remove_event(seq) {
                carried.push(event);
            }
        }
        for (_, event) in appended {
            self.seq += 1;
            let seq = self.seq;
            self.push_event(seq, event.clone());
        }
        // Append before moving the cursor: the cursor is a live sequence number, and the
        // view's own number only says where the copy stopped. Writing it back left
        // every event this partition appended above the cursor, so the next round applied
        // them a second time - a replayed `OperationReceived` fails against the stage the
        // task has already moved to, and the task never advances again.
        //
        // It is written whether or not this partition appended anything, because it means
        // "the last sequence number this partition applied", not "the last one it made".
        // `fornax_domain::apply` returns `unchanged` on several paths that really are reached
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
            let seq = self.seq;
            self.push_event(seq, event);
        }
        self.refresh_unconsumed(task_id);
    }

    pub(crate) fn is_ready(&self, task_id: Uuid) -> bool {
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

    /// The project a task row belongs to - what the `(parent_id, project_id)` and
    /// `(depends_on_task_id, project_id)` foreign keys of 0086 answer for a write that points at
    /// one. A parent or a dependency that lives in another project is not "a task row that
    /// exists": the task tree and the dependency graph are per project, and the database keeps
    /// them that way.
    pub(crate) fn project_of(&self, task_id: Uuid) -> Option<Uuid> {
        self.tasks.get(&task_id).map(|task| task.project_id)
    }

    fn dependencies_ready(&self, dependencies: &[Uuid]) -> bool {
        dependencies.iter().all(|id| {
            self.tasks
                .get(id)
                .is_some_and(|task| task.state.is_terminal())
        })
    }

    pub(crate) fn aggregate(&self, task_id: Uuid) -> Option<TaskAggregate> {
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
            .children
            .get(&task_id)
            .into_iter()
            .flatten()
            .filter_map(|id| self.tasks.get(id))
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

    pub(crate) fn persist(&mut self, mutation: &TaskMutation) {
        self.put_task(mutation.task.clone());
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
            self.put_task(child.task.clone());
            self.dependencies
                .insert(child.task.id, child.dependencies.clone());
        }
        self.append(&mutation.events);
    }

    pub(crate) fn pending(&self, task_id: Uuid, last_seq: u64) -> Vec<(u64, DomainEvent)> {
        let Some(seqs) = self.triggers.get(&task_id) else {
            return Vec::new();
        };
        seqs.range((Excluded(last_seq), Unbounded))
            .filter_map(|seq| self.event_at(*seq).map(|event| (*seq, event.clone())))
            .collect()
    }

    /// The rows one partition works on: the task, the rows its aggregate is built from (its
    /// dependencies and children, and their actors), and its own inputs, cursor and events.
    ///
    /// `process_partition` used to clone the whole store, so one partition of one task copied
    /// every task, every comment and the whole event log of the process - under the read lock
    /// every write was waiting on - and the dispatcher does that once per pending aggregate per
    /// tick. Only these rows are read and written back, so only these are copied.
    pub(crate) fn partition_view(&self, task_id: Uuid) -> Option<MemoryTasks> {
        let task = self.tasks.get(&task_id)?.clone();
        let dependencies = self.dependencies.get(&task_id).cloned().unwrap_or_default();
        let children: Vec<Uuid> = self
            .children
            .get(&task_id)
            .into_iter()
            .flatten()
            .copied()
            .collect();
        let mut view = MemoryTasks {
            // Appends continue above the live store's last number, so the events this view
            // appends are the ones above `base` - what `process_partition` hands to
            // `merge_partition`.
            seq: self.seq,
            ..MemoryTasks::default()
        };
        view.dependencies.insert(task_id, dependencies.clone());
        view.put_task(task);
        for id in dependencies.iter().chain(children.iter()) {
            if *id == task_id {
                continue;
            }
            if let Some(row) = self.tasks.get(id) {
                view.put_task(row.clone());
            }
            if let Some(list) = self.dependencies.get(id) {
                view.dependencies.insert(*id, list.clone());
            }
        }
        for id in std::iter::once(task_id).chain(children.iter().copied()) {
            if let Some(actors) = self.actors.get(&id) {
                view.actors.insert(id, actors.clone());
            }
        }
        for key in self.inputs.iter().filter(|(owner, _)| *owner == task_id) {
            view.inputs.insert(key.clone());
        }
        if let Some(cursor) = self.cursors.get(&task_id) {
            view.cursors.insert(task_id, *cursor);
        }
        for seq in self.aggregate_events(task_id) {
            if let Some(event) = self.event_at(*seq) {
                view.push_event(*seq, event.clone());
            }
        }
        Some(view)
    }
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
