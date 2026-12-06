//! The rules `MemoryTasks`, the dispatcher and the partition runner are pinned on.

use super::dispatch::InMemoryTaskDispatcher;
use super::store::PartitionWrite;
use crate::InMemoryStore;
use foundry_app::{RepoError, TaskDispatcher, TaskRepository};
use foundry_domain::{
    Actor, DomainEvent, DomainEventKind, Project, StageKey, TaskCommentDAO, TaskDAO, TaskState,
    WorkflowId,
};
use serde_json::json;
use std::collections::HashSet;
use std::sync::Arc;
use time::OffsetDateTime;
use uuid::Uuid;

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

/// An account row, stored: the author of a comment has to name one
/// (`task_comments.author_account_id references accounts (id)`).
async fn account_in(store: &InMemoryStore, handle: &str) -> foundry_domain::Account {
    let account = foundry_domain::Account::new(
        handle,
        handle,
        foundry_domain::AccountKind::Human,
        foundry_domain::AccountRole::Member,
        None,
        Some("hash".to_string()),
    )
    .expect("valid account");
    foundry_app::AccountRepository::insert(store, &account, &[])
        .await
        .expect("the account is stored");
    account
}

fn running_task(project_id: Uuid, parent_id: Option<Uuid>, workflow: &str, stage: &str) -> TaskDAO {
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
    let (issue, linked_task) = &built[0];
    assert_eq!(
        issue.source.reference.as_deref(),
        Some(format!("development_iteration:{}", host.id).as_str()),
        "the source reference has to name the task that ran the mutation, like Postgres"
    );
    assert_eq!(
        *linked_task, child_id,
        "the relation still points at the task the issue was created for"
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

/// Two tasks of the same store, in different projects: what a cross-project parent or
/// dependency needs to exist, and what 0086 refuses to let a write create.
async fn two_projects() -> (Arc<InMemoryStore>, Project, Project) {
    let store = Arc::new(InMemoryStore::new());
    let mine = project();
    let theirs = Project::new(
        "Theirs",
        None,
        "git@example.com:test/other.git",
        Uuid::now_v7(),
    )
    .unwrap();
    foundry_app::ProjectRepository::insert(&*store, &mine)
        .await
        .unwrap();
    foundry_app::ProjectRepository::insert(&*store, &theirs)
        .await
        .unwrap();
    (store, mine, theirs)
}

/// A child cannot be stored under a parent of another project.
///
/// 0086 replaced the `(id)` self-references of 0006 with `(id, project_id)` keys, because a
/// cross-project parent put one project's task inside another project's subtree: `children`
/// and a script's `count_children` walk `parent_id` without a project filter, so the owning
/// project never saw the child, and `ProjectRepository::delete` had to rewrite the other
/// project's row to get its own delete through. The memory adapter has no foreign keys, so it
/// answers the same question under the same lock.
#[tokio::test]
async fn a_task_cannot_hang_off_a_parent_in_another_project() {
    let (store, mine, theirs) = two_projects().await;
    let parent = running_task(theirs.id, None, "development_iteration", "working");
    store.insert_task(&parent, &[], &[]).unwrap();

    let child = running_task(mine.id, Some(parent.id), "code_develop", "work");
    let error = store
        .insert_task(&child, &[], &[])
        .expect_err("a parent in another project is not a parent");
    assert!(matches!(error, RepoError::Invalid(_)), "{error:?}");
    assert!(!store.tasks.read().unwrap().tasks.contains_key(&child.id));
}

/// A dependency cannot point at a task of another project - the same 0086 key, on the other
/// column of the `task_dependencies` row.
#[tokio::test]
async fn a_dependency_in_another_project_is_refused() {
    let (store, mine, theirs) = two_projects().await;
    let dependent = running_task(mine.id, None, "development_iteration", "working");
    let foreign = running_task(theirs.id, None, "code_develop", "work");
    store.insert_task(&dependent, &[], &[]).unwrap();
    store.insert_task(&foreign, &[], &[]).unwrap();

    let blocked = running_task(mine.id, None, "code_develop", "work");
    let error = store
        .insert_task(&blocked, &[foreign.id], &[])
        .expect_err("a dependency in another project is not a dependency");
    assert!(matches!(error, RepoError::Invalid(_)), "{error:?}");

    // The same write inside one project still goes through.
    let allowed = running_task(mine.id, None, "code_develop", "work");
    store.insert_task(&allowed, &[dependent.id], &[]).unwrap();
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
    TaskRepository::insert(&*store, &task, &[], &[])
        .await
        .expect("the task the comments belong to is inserted");
    let author = account_in(&store, "page-author").await;
    let task_id = task.id;
    let start = OffsetDateTime::now_utc();
    for index in 0..3_i64 {
        store
            .add_comment(&TaskCommentDAO {
                id: Uuid::now_v7(),
                task_id,
                author_account_id: author.id,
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
    TaskRepository::insert(&*store, &empty, &[], &[])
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
        store.insert_task(&task, &[], std::slice::from_ref(&event)),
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
        store.insert_task(&orphan, &[], &[]),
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
        store.insert_task(&sequenced, &[missing], &[]),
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
    store.insert_task(&parent, &[], &[]).unwrap();
    let child = running_task(project.id, Some(parent.id), "code_develop", "work");
    store.insert_task(&child, &[parent.id], &[]).unwrap();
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
    TaskRepository::insert(&*store, &task, &[], &[])
        .await
        .unwrap();
    let author = account_in(&store, "late-author").await;
    let at = OffsetDateTime::now_utc();
    let comment = |id: Uuid, body: &str| TaskCommentDAO {
        id,
        task_id: task.id,
        author_account_id: author.id,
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
                TaskRepository::insert(&*store, &task, &[], std::slice::from_ref(&event))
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

/// One partition copies the rows it reads, not the whole store.
///
/// `process_partition` works on a copy while it awaits, and that copy used to be the whole
/// store: every task, every comment and the whole event log of the process were cloned under
/// the read lock every write was waiting on, once per pending aggregate per tick. The view holds
/// the task, the rows its aggregate is built from and its own events, and nothing of another
/// project enters it.
#[tokio::test]
async fn a_partition_view_holds_only_the_rows_the_task_reads() {
    let (store, project) = store_with_project().await;
    let parent = running_task(project.id, None, "development_iteration", "working");
    let child = running_task(project.id, Some(parent.id), "code_develop", "work");
    let other = running_task(project.id, None, "code_develop", "work");
    let unrelated = {
        let other_project = Project::new(
            "Other",
            None,
            "git@example.com:test/other.git",
            Uuid::now_v7(),
        )
        .unwrap();
        foundry_app::ProjectRepository::insert(&*store, &other_project)
            .await
            .unwrap();
        let task = running_task(other_project.id, None, "code_develop", "work");
        TaskRepository::insert(&*store, &task, &[], &[])
            .await
            .unwrap();
        let comment_author = account_in(&store, "view-author").await;
        store
            .add_comment(&TaskCommentDAO {
                id: Uuid::now_v7(),
                task_id: task.id,
                author_account_id: comment_author.id,
                body: "not part of the partition".to_string(),
                created_at: OffsetDateTime::now_utc(),
            })
            .await
            .unwrap();
        task
    };
    store.insert_task(&parent, &[], &[]).unwrap();
    store.insert_task(&child, &[parent.id], &[]).unwrap();
    store.insert_task(&other, &[], &[]).unwrap();
    {
        let mut state = store.tasks.write().expect("lock poisoned");
        state.append(&[child_state_changed(
            parent.id,
            &child,
            TaskState::InProgress,
        )]);
    }

    let state = store.tasks.read().expect("lock poisoned");
    let view = state.partition_view(parent.id).expect("the task is stored");
    assert_eq!(
        view.tasks.keys().copied().collect::<HashSet<_>>(),
        HashSet::from([parent.id, child.id]),
        "the view copied a task the partition does not read"
    );
    assert!(
        !view.comments.contains_key(&unrelated.id),
        "the view copied another project's comment"
    );
    assert!(
        view.comments.is_empty(),
        "a partition reads no comments and must not copy any"
    );
    assert_eq!(
        view.events.len(),
        1,
        "the view holds this task's events, not the store's log"
    );
}

/// A tick visits the aggregates that have something pending, not the event log.
///
/// `process_pending` used to filter and sort every event the process had ever appended on every
/// tick, and the log only shrinks when a project is deleted. The store now keeps the aggregates
/// with an unconsumed trigger and drops one as soon as its cursor covers it - so a tick over an
/// idle store visits nothing, however much history the log holds.
#[tokio::test]
async fn a_tick_leaves_only_the_aggregates_that_have_something_pending() {
    let store = Arc::new(InMemoryStore::new());
    store.seed_builtin_workflows().unwrap();
    let project_id = Uuid::now_v7();
    let mut done = running_task(project_id, None, "development_iteration", "working");
    done.state = TaskState::Completed;
    let child = running_task(project_id, Some(done.id), "code_develop", "work");
    {
        let mut state = store.tasks.write().expect("lock poisoned");
        state.insert(&done, &[], &[]).unwrap();
        state.insert(&child, &[], &[]).unwrap();
        state.append(&[child_state_changed(done.id, &child, TaskState::Completed)]);
    }
    {
        let state = store.tasks.read().expect("lock poisoned");
        assert_eq!(
            state.pending_aggregates(100),
            vec![done.id],
            "the trigger is not in the pending set"
        );
    }

    let dispatcher = InMemoryTaskDispatcher::new(Arc::clone(&store));
    dispatcher.process_pending(100).await.unwrap();

    let state = store.tasks.read().expect("lock poisoned");
    assert!(
        state.pending_aggregates(100).is_empty(),
        "the cursor covers the trigger, so no aggregate is pending any more"
    );
    assert!(
        !state.events.is_empty(),
        "the applied event stays in the log for `operations`"
    );
}

/// A page of one task's comments is taken from that task's rows.
///
/// `comments()` asks for one page of one task and Postgres answers it with `where task_id = $1
/// order by created_at desc, id desc limit $2 offset $3`. Kept as one `Vec` across all tasks,
/// every page filtered and sorted the whole store. The per-task rows are ordered on insert, so
/// the page - and the task it belongs to - is the only thing read.
#[tokio::test]
async fn a_page_of_comments_is_taken_from_that_task_rows_only() {
    let (store, project) = store_with_project().await;
    let task = running_task(project.id, None, "code_develop", "work");
    TaskRepository::insert(&*store, &task, &[], &[])
        .await
        .unwrap();
    let other = running_task(project.id, None, "code_develop", "work");
    TaskRepository::insert(&*store, &other, &[], &[])
        .await
        .unwrap();
    let author = account_in(&store, "rows-author").await;
    let at = OffsetDateTime::now_utc();
    let comment = |task_id: Uuid, body: &str, created_at: OffsetDateTime| TaskCommentDAO {
        id: Uuid::now_v7(),
        task_id,
        author_account_id: author.id,
        body: body.to_string(),
        created_at,
    };
    store
        .add_comment(&comment(task.id, "first", at))
        .await
        .unwrap();
    store
        .add_comment(&comment(other.id, "elsewhere", at))
        .await
        .unwrap();
    store
        .add_comment(&comment(task.id, "second", at))
        .await
        .unwrap();

    let page: Vec<String> = TaskRepository::comments(&*store, task.id, 1, 0)
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.body)
        .collect();
    assert_eq!(page, ["second"]);
    {
        let state = store.tasks.read().expect("lock poisoned");
        assert_eq!(
            state.comments.len(),
            2,
            "each task keeps its own comment rows"
        );
        assert_eq!(state.comments[&task.id].len(), 2);
        assert_eq!(state.comments[&other.id].len(), 1);
    }
}

/// `TaskRepository::actors_many` answers a whole page and agrees with `actors`.
///
/// The task list shows one row per task and each row shows its actors. Asking `actors` per row
/// made a page of `limit` tasks cost `limit` reads; the batched method is what the list uses now,
/// so it has to return exactly what the single-task read returns for the same task.
#[tokio::test]
async fn a_page_of_actors_is_answered_for_the_whole_page_at_once() {
    let store = Arc::new(InMemoryStore::new());
    store.seed_builtin_workflows().unwrap();
    let project_id = Uuid::now_v7();
    let first = running_task(project_id, None, "development_iteration", "working");
    let second = running_task(project_id, None, "development_iteration", "working");
    {
        let mut state = store.tasks.write().expect("lock poisoned");
        state.insert(&first, &[], &[]).unwrap();
        state.insert(&second, &[], &[]).unwrap();
    }
    let account = foundry_domain::Account::new(
        "owner",
        "Owner",
        foundry_domain::AccountKind::Agent,
        foundry_domain::AccountRole::Member,
        None,
        None,
    )
    .unwrap();
    foundry_app::AccountRepository::insert(&*store, &account, &[])
        .await
        .unwrap();
    {
        let mut state = store.tasks.write().expect("lock poisoned");
        state
            .insert_actors(&[foundry_domain::TaskActorDAO {
                task_id: first.id,
                role_key: foundry_domain::RoleKey::new("driving"),
                account_id: account.id,
                active: true,
                work: None,
            }])
            .unwrap();
    }

    let ids = [first.id, second.id, Uuid::now_v7()];
    let grouped = TaskRepository::actors_many(&*store, &ids).await.unwrap();
    assert_eq!(grouped.len(), ids.len(), "every requested id is answered");
    // `TaskActorRow` is not `PartialEq`: compare the projection the list view reads.
    let projection = |rows: &[foundry_app::TaskActorRow]| {
        rows.iter()
            .map(|row| {
                (
                    row.role_key.as_str().to_string(),
                    row.account_id,
                    row.display_name.clone(),
                    row.agent_definition_id,
                    row.active,
                    row.work.clone(),
                )
            })
            .collect::<Vec<_>>()
    };
    for id in [first.id, second.id] {
        assert_eq!(
            grouped.get(&id).map(|rows| projection(rows)),
            Some(projection(
                &TaskRepository::actors(&*store, id).await.unwrap()
            )),
            "the batched read agrees with the single-task read"
        );
    }
    assert_eq!(grouped.get(&first.id).map(Vec::len), Some(1));
    assert_eq!(grouped.get(&second.id).map(Vec::len), Some(0));
}

/// A duplicate task id is a conflict, not a storage failure.
///
/// `tasks.id` is a primary key; Postgres answers the duplicate with 23505, which the adapter
/// maps to `RepoError::Duplicate` and the service turns into 409. `Backend` here made the same
/// write a 500 (`app/src/task/service.rs`: `From<RepoError> for TaskDispatchError`), so a
/// retried create answered differently on the two adapters.
#[tokio::test]
async fn a_duplicate_task_id_is_a_conflict() {
    let (store, project) = store_with_project().await;
    let task = running_task(project.id, None, "development_iteration", "working");
    TaskRepository::insert(&*store, &task, &[], &[])
        .await
        .unwrap();
    assert!(matches!(
        TaskRepository::insert(&*store, &task, &[], &[]).await,
        Err(RepoError::Duplicate(_))
    ));
}

/// `task_comments.id` is a primary key in Postgres (`0006_tasks.sql`), so a second comment with
/// a stored id is SQLSTATE 23505 there - `RepoError::Duplicate` - and keeps the first row.
///
/// The in-memory write never looked at the id: `MemoryTasks.comments` is a `Vec` per task, so a
/// replayed or retried comment was stored a second time, appeared twice in `comments()` and
/// could not be removed by id.
#[tokio::test]
async fn two_comments_cannot_share_an_id() {
    let (store, project) = store_with_project().await;
    let task = running_task(project.id, None, "code_develop", "work");
    TaskRepository::insert(&*store, &task, &[], &[])
        .await
        .unwrap();
    let author = account_in(&store, "comment-author").await;
    let at = OffsetDateTime::now_utc();
    let first = TaskCommentDAO {
        id: Uuid::now_v7(),
        task_id: task.id,
        author_account_id: author.id,
        body: "first body".to_string(),
        created_at: at,
    };
    store.add_comment(&first).await.unwrap();

    let mut second = first.clone();
    second.body = "second body".to_string();
    assert!(
        matches!(
            store.add_comment(&second).await,
            Err(RepoError::Duplicate(_))
        ),
        "a comment id that is already stored was accepted"
    );
    let rows = store.comments(task.id, 10, 0).await.unwrap();
    assert_eq!(rows.len(), 1, "the refused write stored a second row");
    assert_eq!(rows[0].body, "first body");
}

/// `task_comments.author_account_id ... references accounts (id)` (`0006_tasks.sql`).
///
/// The write only checked the task row, so a comment naming an account that is not there was
/// stored - and read back with an empty `author_display_name` and a default `author_kind`,
/// because `comments()` resolves the author and falls back when the account is missing. Postgres
/// refuses the write; here it is `NotFound`, the crate's answer for a write that names a missing
/// row (see `lib.rs`).
#[tokio::test]
async fn a_comment_is_not_stored_against_an_author_that_is_gone() {
    let (store, project) = store_with_project().await;
    let task = running_task(project.id, None, "code_develop", "work");
    TaskRepository::insert(&*store, &task, &[], &[])
        .await
        .unwrap();

    let orphan = TaskCommentDAO {
        id: Uuid::now_v7(),
        task_id: task.id,
        author_account_id: Uuid::now_v7(),
        body: "written by nobody".to_string(),
        created_at: OffsetDateTime::now_utc(),
    };
    assert!(
        matches!(store.add_comment(&orphan).await, Err(RepoError::NotFound)),
        "a comment of an account that does not exist was accepted"
    );
    assert!(
        store.comments(task.id, 10, 0).await.unwrap().is_empty(),
        "the refused comment was stored"
    );
}

/// A replayed send is idempotent on both adapters, not a conflict.
///
/// `task_operations` (renamed from `task_inputs` in 0008) has `unique (task_id,
/// idempotency_key)`, and `PostgresTaskDispatcher::apply_command` answers `Ok(())` when the key
/// is already stored instead of letting the unique violation come back as `Duplicate`: the key
/// exists so a retried delivery is answered once. This store's `inputs` set is the same rule.
/// Answering `Duplicate` here would make the ordinary replay a 409 on one backend and a 200 on
/// the other, which is the difference the two are meant not to have.
#[tokio::test]
async fn a_replayed_send_is_idempotent() {
    let (store, project) = store_with_project().await;
    store.seed_builtin_workflows().unwrap();
    let account = account_in(&store, "sender").await;
    let task = running_task(project.id, None, "development_iteration", "dispatch");
    TaskRepository::insert(&*store, &task, &[], &[])
        .await
        .unwrap();
    // The stage's `dispatched` operation is open to an active `dispatcher` of the task.
    store
        .tasks
        .write()
        .expect("lock poisoned")
        .insert_actors(&[foundry_domain::TaskActorDAO {
            task_id: task.id,
            role_key: foundry_domain::RoleKey::new("dispatcher"),
            account_id: account.id,
            active: true,
            work: None,
        }])
        .unwrap();
    let dispatcher = InMemoryTaskDispatcher::new(Arc::clone(&store));
    let send = || foundry_app::TaskCommand::SendOperation {
        actor_id: account.id,
        operation: foundry_domain::OperationName::new("dispatched"),
        idempotency_key: "the-same-delivery".to_string(),
    };

    dispatcher
        .process(task.id, Some(send()))
        .await
        .expect("the first send is accepted");
    dispatcher
        .process(task.id, Some(send()))
        .await
        .expect("a replayed send is answered once, not refused");

    let state = store.tasks.read().expect("lock poisoned");
    assert_eq!(
        state.inputs.len(),
        1,
        "the replay stored a second input row for the same key"
    );
    let sends = state
        .events
        .iter()
        .filter(|(_, event)| event.kind == DomainEventKind::OperationReceived)
        .count();
    assert_eq!(sends, 1, "the replayed send applied the operation twice");
}
