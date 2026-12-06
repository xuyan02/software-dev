//! One partition of one task: read the view, apply the pending triggers, write the results back.

use super::store::{MemoryTasks, PartitionWrite};
use crate::InMemoryStore;
use foundry_app::{RepoError, TaskCommand, TaskDispatchError};
use foundry_domain::{
    Account, AccountKind, Actor, ChildState, DomainEvent, DomainEventKind, Issue, IssueKind,
    IssuePool, IssueSource, IssueSourceKind, IssueStatus, TaskActorDAO, TaskAggregate, TaskDAO,
    TaskEvent, TaskIssueCreate, TaskMutation, TaskState, TransitionEvidence,
};
use serde_json::json;
use std::sync::{Arc, Weak};
use time::OffsetDateTime;
use uuid::Uuid;

impl InMemoryStore {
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

    pub(crate) async fn process_partition(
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
        // Work on a copy of the rows this partition reads and writes back - the task, its
        // aggregate, its events - so a rejected command or a failing workflow leaves no input
        // row, event or cursor advance behind, and so the store lock is released before the
        // event loop runs (workflow calls may await). The copy used to be the whole store, so
        // one partition cost every task, comment and event of the process.
        let (mut state, mut aggregate, snapshot_high) = {
            let stored = self.tasks.read().expect("lock poisoned");
            let state = stored
                .partition_view(task_id)
                .ok_or(TaskDispatchError::NotFound(task_id))?;
            let aggregate = state
                .aggregate(task_id)
                .ok_or(TaskDispatchError::NotFound(task_id))?;
            // Read here, before this partition appends anything: the highest sequence number
            // the live store held at copy time. Taken from `state` later it would also count
            // the events of this partition, which pushes the boundary past the triggers other
            // writers appended while this one was running.
            let snapshot_high = stored.highest_seq();
            (state, aggregate, snapshot_high)
        };
        // Everything this partition appends is recorded so the write-back below can copy just
        // that, instead of assigning the whole copy over the live store. The view numbers its
        // appends above the live store's last number, which is this boundary.
        let events_base = state.seq_base();
        // (Issue, task id it is bound to by an issue_task_relation)
        let mut new_issues: Vec<(foundry_domain::Issue, Uuid)> = Vec::new();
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
        let appended: Vec<(u64, DomainEvent)> = state.appended_above(events_base);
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
        // Relations are inserted first: they are the only step here that can
        // fail (`RepoError::Duplicate`), and a failure has to leave none of
        // this partition's rows behind - a retry rebuilds the issues with fresh
        // ids, so a leftover copy would be added to rather than replaced
        // (`build_task_issues`).
        {
            let mut relations = self.issue_task_relations.write().expect("lock poisoned");
            for (issue, task_id) in &new_issues {
                if relations
                    .iter()
                    .any(|relation| relation.issue_id == issue.id && relation.released_at.is_none())
                {
                    return Err(RepoError::Duplicate(format!("issue {}", issue.id)).into());
                }
                relations.push(foundry_domain::IssueTaskRelation {
                    id: Uuid::now_v7(),
                    issue_id: issue.id,
                    task_id: *task_id,
                    created_at: OffsetDateTime::now_utc(),
                    released_at: None,
                });
            }
        }
        {
            let mut issues = self.issues.write().expect("lock poisoned");
            for (issue, _) in &new_issues {
                issues.insert(issue.id, issue.clone());
            }
        }
        // The Postgres adapter does this with a trigger: a task that reaches a
        // terminal state releases the relations it still holds.
        if matches!(
            aggregate.task.state,
            TaskState::Completed | TaskState::Failed
        ) {
            let now = OffsetDateTime::now_utc();
            for relation in self
                .issue_task_relations
                .write()
                .expect("lock poisoned")
                .iter_mut()
            {
                if relation.task_id == task_id && relation.released_at.is_none() {
                    relation.released_at = Some(now);
                }
            }
            for relation in self
                .code_comment_task_relations
                .write()
                .expect("lock poisoned")
                .iter_mut()
            {
                if relation.task_id == task_id && relation.released_at.is_none() {
                    relation.released_at = Some(now);
                }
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
                // `state.inputs` is the memory side of `task_operations` (renamed from
                // `task_inputs` in 0008), where `unique (task_id, idempotency_key)` is a unique
                // key. Sending the same key twice is idempotent, not a conflict, on both
                // adapters: `PostgresTaskDispatcher::apply_command` runs the same `select 1 from
                // task_operations where task_id = $1 and idempotency_key = $2` and answers
                // `Ok(())` when it finds the row, and only a concurrent writer that slips past
                // that check sees SQLSTATE 23505 (`Duplicate`). Answering `Duplicate` here for
                // the ordinary replay would make the two backends disagree on the one request
                // the key exists for; the unique index stays the race guard on both sides.
                if state.inputs.contains(&(task_id, idempotency_key.clone())) {
                    return Ok(());
                }
                if aggregate.task.state.is_terminal() {
                    return Err(TaskDispatchError::Rejected(
                        "completed tasks accept no operation".to_string(),
                    ));
                }
                // `task_operations.actor_id references accounts (id)` (`0008`), and an unknown
                // actor is `Forbidden` on both adapters: `load_actor(actor_id).await?` answering
                // `None` is `TaskDispatchError::Forbidden` in
                // `PostgresTaskDispatcher::apply_command`, not the `NotFound` a foreign key
                // would be. The dispatcher's error is the one the API turns into a status code,
                // so it stays the same class here.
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

impl InMemoryStore {
    /// Build the issues and links a task event asks for **without writing them**.
    ///
    /// The caller stores them once the whole partition has been applied. Writing them from
    /// inside the event loop left issues and `TaskLink` rows behind whenever a later event in
    /// the same batch was rejected: the task's state, events and cursor were discarded, but the
    /// issue and its link stayed, pointing at a task that never advanced - and a retry created
    /// another copy, because the new rows carry new ids so `insert_link`'s duplicate check
    /// never matched.
    ///
    /// `reference` is `<workflow>:<task id>` of the task that ran the mutation, the same value
    /// `persist_created_issues` writes in the Postgres adapter (`crates/adapters/postgres/src/
    /// task.rs`). It used to be the link's task id, which is a different task whenever the
    /// issue comes from a host workflow: `WorkflowContext::create_issue` creates a child task
    /// and sets `link_task_id` to that child, so the two adapters stored different data for the
    /// same domain event - `IssueSource.reference` is the only pointer from an issue back to
    /// the run that produced it, and a test asserting the Postgres value failed here.
    pub(crate) fn build_task_issues(
        task: &TaskDAO,
        issues: &[TaskIssueCreate],
    ) -> Result<Vec<(Issue, Uuid)>, RepoError> {
        let mut built = Vec::with_capacity(issues.len());
        for spec in issues {
            let kind = IssueKind::parse(&spec.kind)
                .ok_or_else(|| RepoError::Invalid(format!("unknown issue kind {:?}", spec.kind)))?;
            // The relation points at the task the issue was asked for; the
            // source reference always names the task whose mutation asked for it.
            let link_task_id = spec.link_task_id.unwrap_or(task.id);
            let mut issue = Issue::new(
                task.project_id,
                spec.title.clone(),
                spec.description.clone(),
                kind,
                IssueSource {
                    kind: IssueSourceKind::Internal,
                    reference: Some(format!("{}:{}", task.workflow.as_str(), task.id)),
                },
                Actor::System,
            )
            .map_err(|error| RepoError::Invalid(error.to_string()))?;
            if let Some(pool) = &spec.pool {
                let pool = IssuePool::parse(pool)
                    .ok_or_else(|| RepoError::Invalid(format!("unknown issue pool {pool:?}")))?;
                issue
                    .transition_to(
                        IssueStatus::Pooled,
                        &Actor::System,
                        TransitionEvidence {
                            resolution: None,
                            duplicate_of: None,
                            pool: Some(pool),
                        },
                    )
                    .map_err(|error| RepoError::Invalid(error.to_string()))?;
            }
            built.push((issue, link_task_id));
        }
        Ok(built)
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
