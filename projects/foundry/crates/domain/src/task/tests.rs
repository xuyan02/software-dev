use super::definition::dsl::parse_workflow;
use super::definition::{
    DISABLED_WORKFLOWS, DefinitionWorkflow, WorkflowBody, builtin_workflows, is_disabled_workflow,
    validate,
};
use crate::task::script::VariableValue;
use crate::{
    ACCEPT_OPERATION, ChildState, DependencyState, DomainEventKind, OperationName,
    REJECT_OPERATION, RoleKey, START_OPERATION, StageKey, TaskActorDAO, TaskAggregate, TaskDAO,
    TaskError, TaskEvent, TaskMutation, TaskResult, TaskState, TaskWorkflow, WorkflowContext,
    WorkflowId,
};
use std::sync::OnceLock;
use time::OffsetDateTime;
use uuid::Uuid;

fn now() -> OffsetDateTime {
    OffsetDateTime::now_utc()
}

/// The runtime the synchronous tests in this module run transitions on.
///
/// Building one runtime per `apply` call costs a reactor and the time/IO drivers
/// every time; a transition is called tens of times per test and there are
/// hundreds of calls in this module, so the fixed cost grew with the number of
/// assertions. One runtime for the whole module keeps that cost constant.
fn runtime() -> &'static tokio::runtime::Runtime {
    static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("build a tokio runtime for the transition tests")
    })
}

/// Run the async runtime from the synchronous tests in this module. No test
/// passes a database connection, so transitions read the aggregate snapshot.
fn apply(
    workflow: &dyn TaskWorkflow,
    aggregate: TaskAggregate,
    event: TaskEvent,
    now: OffsetDateTime,
) -> Result<TaskMutation, TaskError> {
    runtime().block_on(super::apply(workflow, aggregate, event, None, now))
}

fn builtin(id: &str) -> DefinitionWorkflow {
    builtin_workflows()
        .iter()
        .find(|workflow| workflow.id() == id)
        .cloned()
        .unwrap_or_else(|| panic!("missing builtin workflow {id}"))
}

fn task(workflow: &str, state: TaskState, stage: Option<&str>) -> TaskDAO {
    let mut task = TaskDAO::new(
        Uuid::now_v7(),
        None,
        WorkflowId::new(workflow),
        1,
        "Task",
        now(),
    );
    task.state = state;
    task.stage = stage.map(StageKey::new);
    task
}

fn actor(task_id: Uuid, role: &str, account_id: Uuid, active: bool) -> TaskActorDAO {
    TaskActorDAO {
        task_id,
        role_key: RoleKey::new(role),
        account_id,
        active,
        work: None,
    }
}

fn aggregate(
    task: TaskDAO,
    actors: Vec<TaskActorDAO>,
    dependencies: Vec<DependencyState>,
    children: Vec<ChildState>,
) -> TaskAggregate {
    TaskAggregate {
        task,
        actors,
        dependencies,
        children,
    }
}

fn child_state(child: &crate::TaskChild) -> ChildState {
    ChildState {
        task_id: child.task.id,
        workflow: child.task.workflow.clone(),
        state: child.task.state,
        result: child.task.result.clone(),
    }
}

fn aggregate_of(mutation: TaskMutation) -> TaskAggregate {
    TaskAggregate {
        task: mutation.task,
        actors: mutation.actors,
        dependencies: mutation.dependencies,
        children: mutation.children.iter().map(child_state).collect(),
    }
}

/// Apply a mutation on top of an existing aggregate, keeping every previously
/// known child and appending the ones the mutation created.
fn absorb(state: TaskAggregate, mutation: TaskMutation) -> TaskAggregate {
    let mut children = state.children;
    children.extend(mutation.children.iter().map(child_state));
    TaskAggregate {
        task: mutation.task,
        actors: mutation.actors,
        dependencies: mutation.dependencies,
        children,
    }
}

fn operation(
    workflow: &dyn TaskWorkflow,
    state: TaskAggregate,
    name: &str,
    actor_id: Uuid,
) -> TaskMutation {
    apply(
        workflow,
        state,
        TaskEvent::Operation {
            operation: OperationName::new(name),
            actor_id,
        },
        now(),
    )
    .unwrap()
}

fn child_changed(
    workflow: &dyn TaskWorkflow,
    mut state: TaskAggregate,
    child_id: Uuid,
    child_workflow: &str,
    result: &str,
) -> (TaskAggregate, TaskMutation) {
    if let Some(child) = state
        .children
        .iter_mut()
        .find(|child| child.task_id == child_id)
    {
        child.state = TaskState::Completed;
        child.result = Some(TaskResult::new(result));
    }
    let mutation = apply(
        workflow,
        state.clone(),
        TaskEvent::ChildStateChanged {
            child_id,
            child_workflow: WorkflowId::new(child_workflow),
            child_state: TaskState::Completed,
            result: Some(TaskResult::new(result)),
        },
        now(),
    )
    .unwrap();
    (state, mutation)
}

#[test]
fn workflow_roles_carry_an_assignment() {
    let workflow = builtin("arche_merge");
    let body = workflow.body().expect("definition body");
    assert_eq!(body.roles.len(), 1);
    for role in &body.roles {
        assert!(!role.assignment.is_empty());
    }
}

#[test]
fn iteration_workflows_wait_for_the_dispatcher_after_creation() {
    for id in [
        "requirements_iteration",
        "interaction_design_iteration",
        "visual_design_iteration",
        "architecture_design_iteration",
        "detailed_design_iteration",
        "design_iteration",
        "development_iteration",
        "test_iteration",
    ] {
        let workflow = builtin(id);
        let state = aggregate(task(id, TaskState::Pending, None), vec![], vec![], vec![]);
        let created = apply(&workflow, state, TaskEvent::Created, now()).unwrap();
        assert_eq!(created.task.state, TaskState::Pending, "{id}");
        assert_eq!(created.task.stage.as_deref(), Some("dispatch"), "{id}");
        assert!(created.task.result.is_none(), "{id}");
    }
}

#[test]
fn iteration_keeps_working_until_no_child_is_active() {
    let workflow = builtin("interaction_design_iteration");
    let iteration = task("interaction_design_iteration", TaskState::Pending, None);
    let task_id = iteration.id;
    let dispatcher = Uuid::now_v7();
    let verifier = Uuid::now_v7();
    let child_id = Uuid::now_v7();
    let state = aggregate(
        iteration,
        vec![
            actor(task_id, "dispatcher", dispatcher, false),
            actor(task_id, "verifier", verifier, false),
        ],
        vec![],
        vec![ChildState {
            task_id: child_id,
            workflow: WorkflowId::new("interaction_design"),
            state: TaskState::Pending,
            result: None,
        }],
    );
    let created = apply(&workflow, state.clone(), TaskEvent::Created, now()).unwrap();
    let state = absorb(state, created);
    let dispatched = operation(&workflow, state.clone(), "dispatch:dispatched", dispatcher);
    let mut state = absorb(state, dispatched);
    assert_eq!(state.task.stage.as_deref(), Some("working"));

    // A child that is still running keeps the iteration in `working`.
    state.children[0].state = TaskState::InProgress;
    let mutation = apply(
        &workflow,
        state.clone(),
        TaskEvent::ChildStateChanged {
            child_id,
            child_workflow: WorkflowId::new("interaction_design"),
            child_state: TaskState::InProgress,
            result: None,
        },
        now(),
    )
    .unwrap();
    let mut state = absorb(state, mutation);
    assert_eq!(state.task.stage.as_deref(), Some("working"));

    // A failed child is no longer active, so the iteration can verify.
    state.children[0].state = TaskState::Failed;
    let mutation = apply(
        &workflow,
        state.clone(),
        TaskEvent::ChildStateChanged {
            child_id,
            child_workflow: WorkflowId::new("interaction_design"),
            child_state: TaskState::Failed,
            result: None,
        },
        now(),
    )
    .unwrap();
    let state = absorb(state, mutation);
    assert_eq!(state.task.stage.as_deref(), Some("verify"));
}

#[test]
fn iteration_with_active_child_reevaluates_to_working() {
    let workflow = builtin("interaction_design_iteration");
    let mut iteration = task(
        "interaction_design_iteration",
        TaskState::InProgress,
        Some("dispatch"),
    );
    iteration
        .stage_variables
        .insert("attempted".to_string(), VariableValue::Bool(false));
    iteration
        .stage_variables
        .insert("no_work".to_string(), VariableValue::Bool(true));
    let task_id = iteration.id;
    let dispatcher = Uuid::now_v7();
    let verifier = Uuid::now_v7();
    let child = ChildState {
        task_id: Uuid::now_v7(),
        workflow: WorkflowId::new("interaction_design"),
        state: TaskState::Pending,
        result: None,
    };
    let state = aggregate(
        iteration,
        vec![
            actor(task_id, "dispatcher", dispatcher, true),
            actor(task_id, "verifier", verifier, false),
        ],
        vec![],
        vec![child],
    );

    // Restarting must not treat a stale `no_work` as permission to wait while a
    // child is still active: the child is the state the stage acts on.
    let mutation = apply(&workflow, state, TaskEvent::Reevaluate, now()).unwrap();
    assert_eq!(mutation.task.stage.as_deref(), Some("working"));
}

#[test]
fn design_iteration_with_active_child_reevaluates_to_working() {
    // `design_iteration` was the only iteration that listed `no_work → waiting` before
    // `count_active_children(...) > 0 → working`. A dispatcher that reported "pool empty"
    // while the previous batch was still running therefore parked the round in `waiting`,
    // which wakes on nothing but `work_arrived`, and the batch it should have verified hung.
    let workflow = builtin("design_iteration");
    let mut iteration = task("design_iteration", TaskState::InProgress, Some("dispatch"));
    iteration
        .stage_variables
        .insert("attempted".to_string(), VariableValue::Bool(false));
    iteration
        .stage_variables
        .insert("no_work".to_string(), VariableValue::Bool(true));
    let task_id = iteration.id;
    let dispatcher = Uuid::now_v7();
    let verifier = Uuid::now_v7();
    let child = ChildState {
        task_id: Uuid::now_v7(),
        workflow: WorkflowId::new("design"),
        state: TaskState::Pending,
        result: None,
    };
    let state = aggregate(
        iteration,
        vec![
            actor(task_id, "dispatcher", dispatcher, true),
            actor(task_id, "verifier", verifier, false),
        ],
        vec![],
        vec![child],
    );

    let mutation = apply(&workflow, state, TaskEvent::Reevaluate, now()).unwrap();
    assert_eq!(mutation.task.stage.as_deref(), Some("working"));
}

#[test]
fn iteration_child_created_moves_to_working_without_an_operation() {
    let workflow = builtin("interaction_design_iteration");
    let mut iteration = task(
        "interaction_design_iteration",
        TaskState::InProgress,
        Some("dispatch"),
    );
    iteration
        .stage_variables
        .insert("attempted".to_string(), VariableValue::Bool(false));
    let task_id = iteration.id;
    let dispatcher = Uuid::now_v7();
    let child_id = Uuid::now_v7();
    let child = ChildState {
        task_id: child_id,
        workflow: WorkflowId::new("interaction_design"),
        state: TaskState::Pending,
        result: None,
    };
    let state = aggregate(
        iteration,
        vec![actor(task_id, "dispatcher", dispatcher, true)],
        vec![],
        vec![child],
    );
    let mutation = apply(
        &workflow,
        state,
        TaskEvent::ChildCreated {
            child_id,
            child_workflow: WorkflowId::new("interaction_design"),
            child_title: "交互设计: 1".to_string(),
        },
        now(),
    )
    .unwrap();
    assert_eq!(mutation.task.stage.as_deref(), Some("working"));
}

#[test]
fn iteration_wake_with_active_child_skips_dispatch() {
    let workflow = builtin("interaction_design_iteration");
    let mut iteration = task(
        "interaction_design_iteration",
        TaskState::InProgress,
        Some("waiting"),
    );
    iteration
        .stage_variables
        .insert("woken".to_string(), VariableValue::Bool(false));
    let task_id = iteration.id;
    let dispatcher = Uuid::now_v7();
    let verifier = Uuid::now_v7();
    let child = ChildState {
        task_id: Uuid::now_v7(),
        workflow: WorkflowId::new("interaction_design"),
        state: TaskState::InProgress,
        result: None,
    };
    let state = aggregate(
        iteration,
        vec![
            actor(task_id, "dispatcher", dispatcher, true),
            actor(task_id, "verifier", verifier, false),
        ],
        vec![],
        vec![child],
    );

    let woken = operation(&workflow, state, "waiting:work_arrived", dispatcher);
    assert_eq!(woken.task.stage.as_deref(), Some("working"));
}

#[test]
fn iteration_waits_for_work_after_the_pool_is_empty() {
    for (workflow_id, child_workflow) in [
        ("design_iteration", "design"),
        ("architecture_design_iteration", "architecture_design"),
        ("detailed_design_iteration", "detailed_design"),
        ("development_iteration", "code_develop"),
        ("requirements_iteration", "requirement_design"),
        ("interaction_design_iteration", "interaction_design"),
        ("visual_design_iteration", "visual_design"),
        ("test_iteration", "integration_test"),
    ] {
        let workflow = builtin(workflow_id);
        let iteration = task(workflow_id, TaskState::Pending, None);
        let task_id = iteration.id;
        let dispatcher = Uuid::now_v7();
        let verifier = Uuid::now_v7();
        let child = ChildState {
            task_id: Uuid::now_v7(),
            workflow: WorkflowId::new(child_workflow),
            state: TaskState::Pending,
            result: None,
        };
        let child_id = child.task_id;
        let state = aggregate(
            iteration,
            vec![
                actor(task_id, "dispatcher", dispatcher, false),
                actor(task_id, "verifier", verifier, false),
            ],
            vec![],
            vec![child],
        );
        let created = apply(&workflow, state.clone(), TaskEvent::Created, now()).unwrap();
        let mut state = absorb(state, created);

        let before = state.clone();
        let dispatched = operation(&workflow, state, "dispatch:dispatched", dispatcher);
        assert_eq!(
            dispatched.task.stage.as_deref(),
            Some("working"),
            "{workflow_id}"
        );
        state = absorb(before, dispatched);

        let (next, mutation) =
            child_changed(&workflow, state, child_id, child_workflow, "completed");
        state = absorb(next, mutation);
        assert_eq!(state.task.stage.as_deref(), Some("verify"), "{workflow_id}");

        let before = state.clone();
        let verified = operation(&workflow, state, "verify:ready", verifier);
        assert_eq!(
            verified.task.stage.as_deref(),
            Some("dispatch"),
            "{workflow_id}"
        );
        state = absorb(before, verified);

        let empty = operation(&workflow, state, "dispatch:nothing", dispatcher);
        assert_eq!(
            empty.task.stage.as_deref(),
            Some("waiting"),
            "{workflow_id}"
        );
        assert_eq!(empty.task.state, TaskState::InProgress, "{workflow_id}");
        assert!(empty.task.result.is_none(), "{workflow_id}");

        let before = aggregate_of(empty);
        let woken = operation(&workflow, before, "waiting:work_arrived", dispatcher);
        assert_eq!(
            woken.task.stage.as_deref(),
            Some("dispatch"),
            "{workflow_id}"
        );
    }
}

#[test]
fn builtin_definitions_parse_validate_and_round_trip() {
    let workflows = builtin_workflows();
    let mut ids: Vec<&str> = workflows.iter().map(|workflow| workflow.id()).collect();
    ids.sort_unstable();
    assert_eq!(
        ids,
        vec![
            "arche_merge",
            "architecture_design",
            "architecture_design_iteration",
            "autonomous_software_development",
            "code_audit",
            "code_develop",
            "code_summary_group",
            "cohesion_inspection",
            "consistency_inspection",
            "daily_check",
            "design",
            "design_audit",
            "design_baseline",
            "design_change",
            "design_consistency_maintenance",
            "design_correction",
            "design_inspection",
            "design_iteration",
            "detailed_design",
            "detailed_design_iteration",
            "development_iteration",
            "empty",
            "feedback_cycle",
            "goal_clarification",
            "integration_test",
            "interaction_design",
            "interaction_design_iteration",
            "issue_triage",
            "iteration",
            "logic_inspection",
            "maintenance_development",
            "product_audit",
            "project",
            "project_review",
            "release",
            "requirement_design",
            "requirements_analysis",
            "requirements_audit",
            "requirements_discovery",
            "requirements_iteration",
            "roadmap",
            "software_development",
            "style_inspection",
            "test_audit",
            "test_execution",
            "test_iteration",
            "test_planning",
            "triage",
            "visual_design",
            "visual_design_iteration",
        ]
    );

    let is_known = |id: &str| ids.contains(&id);
    for workflow in workflows {
        let body = workflow.body_ref();
        let validation = validate(body, &is_known);
        assert!(
            validation.errors.is_empty(),
            "{}: {:?}",
            workflow.id(),
            validation.errors
        );
        let json = serde_json::to_string(body).unwrap();
        let round_trip: WorkflowBody = serde_json::from_str(&json).unwrap();
        assert_eq!(&round_trip, body);
    }
}

#[test]
fn project_root_starts_and_creates_the_first_child() {
    let workflow = builtin("project");
    let root = task("project", TaskState::Pending, None);
    let mutation = apply(
        &workflow,
        aggregate(root, vec![], vec![], vec![]),
        TaskEvent::Created,
        now(),
    )
    .unwrap();

    assert_eq!(mutation.task.state, TaskState::InProgress);
    assert_eq!(mutation.task.stage.as_deref(), Some("goal"));
    assert_eq!(mutation.children.len(), 1);
    assert_eq!(
        mutation.children[0].task.workflow.as_str(),
        "goal_clarification"
    );
    assert_eq!(mutation.children[0].task.parent_id, Some(mutation.task.id));
    assert!(mutation.events.iter().any(|event| {
        event.aggregate_id == mutation.children[0].task.id
            && event.kind == DomainEventKind::TaskCreated
    }));
    assert!(
        mutation
            .events
            .iter()
            .any(|event| event.kind == DomainEventKind::ChildCreated)
    );
}

#[test]
fn leaf_workflow_moves_through_reviews_to_completed() {
    let workflow = builtin("goal_clarification");
    let parent = Uuid::now_v7();
    let mut leaf = task("goal_clarification", TaskState::Pending, None);
    leaf.parent_id = Some(parent);
    let task_id = leaf.id;
    let clarifier = Uuid::now_v7();
    let writer = Uuid::now_v7();
    let style_reviewer = Uuid::now_v7();
    let content_reviewer = Uuid::now_v7();
    let acceptor = Uuid::now_v7();
    let mut state = aggregate(
        leaf,
        vec![
            actor(task_id, "clarifier", clarifier, false),
            actor(task_id, "writer", writer, false),
            actor(task_id, "style_reviewer", style_reviewer, false),
            actor(task_id, "content_reviewer", content_reviewer, false),
            actor(task_id, "acceptor", acceptor, false),
        ],
        vec![],
        vec![],
    );

    let created = apply(&workflow, state, TaskEvent::Created, now()).unwrap();
    assert_eq!(created.task.state, TaskState::Pending);
    assert_eq!(created.task.stage.as_deref(), Some("clarification"));
    assert!(
        created
            .actors
            .iter()
            .any(|a| a.account_id == clarifier && a.active)
    );
    state = aggregate_of(created);

    let started = operation(&workflow, state, "started", clarifier);
    assert_eq!(started.task.state, TaskState::InProgress);
    state = aggregate_of(started);

    let clarified = operation(&workflow, state, "completed", clarifier);
    assert_eq!(clarified.task.stage.as_deref(), Some("writing"));
    assert!(
        clarified
            .actors
            .iter()
            .any(|a| a.account_id == writer && a.active)
    );
    assert!(
        !clarified
            .actors
            .iter()
            .any(|a| a.account_id == clarifier && a.active)
    );
    state = aggregate_of(clarified);

    state = aggregate_of(operation(&workflow, state, "started", writer));
    let written = operation(&workflow, state, "completed", writer);
    assert_eq!(written.task.stage.as_deref(), Some("style_review"));
    assert!(
        written
            .actors
            .iter()
            .any(|a| a.account_id == style_reviewer && a.active)
    );
    assert!(
        !written
            .actors
            .iter()
            .any(|a| a.account_id == writer && a.active)
    );
    state = aggregate_of(written);

    state = aggregate_of(operation(&workflow, state, "approved", style_reviewer));
    assert_eq!(state.task.stage.as_deref(), Some("content_review"));
    assert!(
        state
            .actors
            .iter()
            .any(|a| a.account_id == content_reviewer && a.active)
    );

    state = aggregate_of(operation(&workflow, state, "approved", content_reviewer));
    assert_eq!(state.task.stage.as_deref(), Some("human_review"));
    assert!(
        state
            .actors
            .iter()
            .any(|a| a.account_id == acceptor && a.active)
    );

    let approved = operation(&workflow, state, "merge", acceptor);
    assert_eq!(approved.task.state, TaskState::Completed);
    assert_eq!(approved.task.result, Some(TaskResult::new("approved")));
    assert_eq!(approved.issues.len(), 1);
    assert_eq!(approved.issues[0].pool.as_deref(), Some("requirements"));
    assert_eq!(approved.issues[0].kind, "task_request");
    assert!(approved.actors.iter().all(|a| !a.active));
    assert!(approved.events.iter().any(|event| {
        event.kind == DomainEventKind::ChildStateChanged && event.aggregate_id == parent
    }));
}

#[test]
fn reevaluate_applies_a_pending_transition_from_persisted_variables() {
    let workflow = builtin("goal_clarification");
    let mut leaf = task(
        "goal_clarification",
        TaskState::InProgress,
        Some("clarification"),
    );
    leaf.stage_variables
        .insert("completed".to_string(), VariableValue::Bool(true));
    let task_id = leaf.id;
    let clarifier = Uuid::now_v7();
    let state = aggregate(
        leaf,
        vec![actor(task_id, "clarifier", clarifier, true)],
        vec![],
        vec![],
    );

    let mutation = apply(&workflow, state, TaskEvent::Reevaluate, now()).unwrap();

    assert_eq!(mutation.task.stage.as_deref(), Some("writing"));
    assert!(
        mutation
            .events
            .iter()
            .any(|event| event.kind == DomainEventKind::TaskStageChanged)
    );
}

#[test]
fn stage_entry_bumps_task_updated_at() {
    let workflow = builtin("goal_clarification");
    let mut leaf = task(
        "goal_clarification",
        TaskState::InProgress,
        Some("clarification"),
    );
    leaf.stage_variables
        .insert("completed".to_string(), VariableValue::Bool(true));
    let old = time::OffsetDateTime::now_utc() - time::Duration::seconds(60);
    leaf.updated_at = old;
    let task_id = leaf.id;
    let clarifier = Uuid::now_v7();
    let state = aggregate(
        leaf,
        vec![actor(task_id, "clarifier", clarifier, true)],
        vec![],
        vec![],
    );

    let mutation = apply(&workflow, state, TaskEvent::Reevaluate, now()).unwrap();

    assert_eq!(mutation.task.stage.as_deref(), Some("writing"));
    assert!(mutation.task.updated_at > old);
}

#[test]
fn review_rejection_returns_to_the_writer() {
    let workflow = builtin("goal_clarification");
    let leaf = task(
        "goal_clarification",
        TaskState::InProgress,
        Some("style_review"),
    );
    let task_id = leaf.id;
    let writer = Uuid::now_v7();
    let style_reviewer = Uuid::now_v7();
    let state = aggregate(
        leaf,
        vec![
            actor(task_id, "writer", writer, false),
            actor(task_id, "style_reviewer", style_reviewer, true),
        ],
        vec![],
        vec![],
    );

    let rejected = operation(&workflow, state, "rejected", style_reviewer);
    assert_eq!(rejected.task.stage.as_deref(), Some("writing"));
    assert!(
        rejected
            .actors
            .iter()
            .any(|a| a.account_id == writer && a.active)
    );
    assert!(
        !rejected
            .actors
            .iter()
            .any(|a| a.account_id == style_reviewer && a.active)
    );
}

#[test]
fn acceptance_rejection_returns_to_the_writer() {
    let workflow = builtin("goal_clarification");
    let leaf = task(
        "goal_clarification",
        TaskState::InProgress,
        Some("human_review"),
    );
    let task_id = leaf.id;
    let writer = Uuid::now_v7();
    let acceptor = Uuid::now_v7();
    let state = aggregate(
        leaf,
        vec![
            actor(task_id, "writer", writer, false),
            actor(task_id, "acceptor", acceptor, true),
        ],
        vec![],
        vec![],
    );

    let rejected = operation(&workflow, state, "rejected", acceptor);
    assert_eq!(rejected.task.stage.as_deref(), Some("writing"));
    assert_eq!(rejected.task.state, TaskState::InProgress);
    assert!(
        rejected
            .actors
            .iter()
            .any(|a| a.account_id == writer && a.active)
    );
    assert!(
        !rejected
            .actors
            .iter()
            .any(|a| a.account_id == acceptor && a.active)
    );
}

#[test]
fn platform_rejection_uses_the_stage_reject_target() {
    let workflow = builtin("goal_clarification");
    let leaf = task(
        "goal_clarification",
        TaskState::InProgress,
        Some("human_review"),
    );
    let task_id = leaf.id;
    let writer = Uuid::now_v7();
    let state = aggregate(
        leaf,
        vec![actor(task_id, "writer", writer, false)],
        vec![],
        vec![],
    );

    let rejected = operation(&workflow, state, REJECT_OPERATION, Uuid::now_v7());
    assert_eq!(rejected.task.stage.as_deref(), Some("writing"));
    assert!(
        rejected
            .actors
            .iter()
            .any(|actor| actor.account_id == writer && actor.active)
    );
}

#[test]
fn stage_qualified_operations_only_apply_to_that_stage() {
    let workflow = builtin("goal_clarification");
    let leaf = task(
        "goal_clarification",
        TaskState::InProgress,
        Some("content_review"),
    );
    let task_id = leaf.id;
    let reviewer = Uuid::now_v7();
    let state = aggregate(
        leaf,
        vec![actor(task_id, "content_reviewer", reviewer, true)],
        vec![],
        vec![],
    );

    let approved = operation(&workflow, state, "content_review:approved", reviewer);
    assert_eq!(approved.task.stage.as_deref(), Some("human_review"));

    let stale = operation(
        &workflow,
        aggregate_of(approved),
        "content_review:approved",
        reviewer,
    );
    assert_eq!(stale.task.stage.as_deref(), Some("human_review"));
    assert!(stale.events.is_empty());
}

#[test]
fn human_review_and_rejection_follow_the_writing_flow() {
    let workflow = builtin("goal_clarification");
    let leaf = task(
        "goal_clarification",
        TaskState::InProgress,
        Some("content_review"),
    );
    let task_id = leaf.id;
    let reviewer = Uuid::now_v7();
    let state = aggregate(
        leaf,
        vec![actor(task_id, "content_reviewer", reviewer, true)],
        vec![],
        vec![],
    );

    let approved = operation(&workflow, state, "approved", reviewer);
    assert_eq!(approved.task.stage.as_deref(), Some("human_review"));

    let rejected = operation(
        &workflow,
        aggregate_of(approved),
        REJECT_OPERATION,
        Uuid::now_v7(),
    );
    assert_eq!(rejected.task.stage.as_deref(), Some("writing"));
}

#[test]
fn dependencies_gate_the_start_transition() {
    let workflow = builtin("goal_clarification");
    let leaf = task(
        "goal_clarification",
        TaskState::Pending,
        Some("clarification"),
    );
    let task_id = leaf.id;
    let clarifier = Uuid::now_v7();
    let state = aggregate(
        leaf,
        vec![actor(task_id, "clarifier", clarifier, true)],
        vec![DependencyState {
            task_id: Uuid::now_v7(),
            state: TaskState::Pending,
            result: None,
        }],
        vec![],
    );

    let error = apply(
        &workflow,
        state,
        TaskEvent::Operation {
            operation: OperationName::new("started"),
            actor_id: clarifier,
        },
        now(),
    )
    .unwrap_err();
    assert_eq!(error, TaskError::DependencyBlocked);
}

#[test]
fn a_failed_dependency_still_blocks_the_start_but_not_the_exit() {
    // `failed` is not terminal - it can be retried - so a dependency in that state used to
    // refuse every operation of the dependent task: `started` and the stage operations
    // answered `DependencyBlocked`, `retry` is only offered to a `Failed` task, and `abandon`
    // went through the same gate in `complete()`. A downstream task of a failed one (the
    // groups a failed `code_summary_group` never let start) could neither run nor be closed.
    let workflow = builtin("goal_clarification");
    let leaf = task(
        "goal_clarification",
        TaskState::Pending,
        Some("clarification"),
    );
    let task_id = leaf.id;
    let clarifier = Uuid::now_v7();
    let state = aggregate(
        leaf,
        vec![actor(task_id, "clarifier", clarifier, true)],
        vec![DependencyState {
            task_id: Uuid::now_v7(),
            state: TaskState::Failed,
            result: Some(TaskResult::new("failed")),
        }],
        vec![],
    );

    // Working under a dependency that never delivered is still refused.
    let error = apply(
        &workflow,
        state.clone(),
        TaskEvent::Operation {
            operation: OperationName::new("started"),
            actor_id: clarifier,
        },
        now(),
    )
    .unwrap_err();
    assert_eq!(error, TaskError::DependencyBlocked);

    // Closing it is not: `abandoned` is the exit a human has on a task that cannot proceed,
    // and the reason it cannot proceed is the dependency this exemption covers.
    let abandoned = operation(&workflow, state, "abandon", Uuid::now_v7());
    assert_eq!(abandoned.task.state, TaskState::Completed);
    assert_eq!(
        abandoned.task.result.as_ref().map(TaskResult::as_str),
        Some("abandoned")
    );

    // A dependency that is still work in flight keeps blocking that exit: nothing may report
    // failure or give up on a task whose dependency is still being worked on.
    let running = aggregate(
        task(
            "goal_clarification",
            TaskState::Pending,
            Some("clarification"),
        ),
        vec![],
        vec![DependencyState {
            task_id: Uuid::now_v7(),
            state: TaskState::InProgress,
            result: None,
        }],
        vec![],
    );
    let error = apply(
        &workflow,
        running,
        TaskEvent::Operation {
            operation: OperationName::new("abandon"),
            actor_id: Uuid::now_v7(),
        },
        now(),
    )
    .unwrap_err();
    assert_eq!(error, TaskError::DependencyBlocked);
}

#[test]
fn parent_cannot_complete_above_an_active_child() {
    let workflow = builtin("goal_clarification");
    let leaf = task(
        "goal_clarification",
        TaskState::InProgress,
        Some("human_review"),
    );
    let task_id = leaf.id;
    let acceptor = Uuid::now_v7();
    let state = aggregate(
        leaf,
        vec![actor(task_id, "acceptor", acceptor, true)],
        vec![],
        vec![ChildState {
            task_id: Uuid::now_v7(),
            workflow: WorkflowId::new("iteration"),
            state: TaskState::Pending,
            result: None,
        }],
    );

    let error = apply(
        &workflow,
        state,
        TaskEvent::Operation {
            operation: OperationName::new("merge"),
            actor_id: acceptor,
        },
        now(),
    )
    .unwrap_err();
    assert_eq!(error, TaskError::ChildrenNotCompleted);
}

#[test]
fn unauthorized_operation_is_rejected_before_the_workflow_runs() {
    let workflow = builtin("goal_clarification");
    let leaf = task(
        "goal_clarification",
        TaskState::InProgress,
        Some("clarification"),
    );
    let outsider = Uuid::now_v7();
    let state = aggregate(leaf, vec![], vec![], vec![]);

    let error = apply(
        &workflow,
        state,
        TaskEvent::Operation {
            operation: OperationName::new("completed"),
            actor_id: outsider,
        },
        now(),
    )
    .unwrap_err();
    assert!(matches!(error, TaskError::Unauthorized(_)));
}

#[test]
fn authorization_is_stage_level_and_requires_an_active_actor() {
    let workflow = builtin("goal_clarification");
    let leaf = task(
        "goal_clarification",
        TaskState::Pending,
        Some("clarification"),
    );
    let task_id = leaf.id;
    let clarifier = Uuid::now_v7();
    let acceptor = Uuid::now_v7();
    let state = aggregate(
        leaf,
        vec![
            actor(task_id, "clarifier", clarifier, true),
            actor(task_id, "acceptor", acceptor, false),
        ],
        vec![],
        vec![],
    );

    let error = apply(
        &workflow,
        state,
        TaskEvent::Operation {
            operation: OperationName::new("started"),
            actor_id: acceptor,
        },
        now(),
    )
    .unwrap_err();
    assert!(matches!(error, TaskError::Unauthorized(_)));
}

#[test]
fn undeclared_operation_is_rejected() {
    let workflow = builtin("goal_clarification");
    let leaf = task(
        "goal_clarification",
        TaskState::InProgress,
        Some("clarification"),
    );
    let task_id = leaf.id;
    let clarifier = Uuid::now_v7();
    let state = aggregate(
        leaf,
        vec![actor(task_id, "clarifier", clarifier, true)],
        vec![],
        vec![],
    );

    let error = apply(
        &workflow,
        state,
        TaskEvent::Operation {
            operation: OperationName::new("unknown"),
            actor_id: clarifier,
        },
        now(),
    )
    .unwrap_err();
    assert!(matches!(error, TaskError::InvalidOperation(_)));
}

#[test]
fn architecture_review_flow_round_trips_through_review() {
    let workflow = builtin("architecture_design");
    let leaf = task("architecture_design", TaskState::Pending, None);
    let task_id = leaf.id;
    let worker = Uuid::now_v7();
    let l2 = Uuid::now_v7();
    let l3 = Uuid::now_v7();
    let l4 = Uuid::now_v7();
    let l5 = Uuid::now_v7();
    let finalizer = Uuid::now_v7();
    let mr_creator = Uuid::now_v7();
    let acceptor = Uuid::now_v7();
    let mut state = aggregate(
        leaf,
        vec![
            actor(task_id, "designer", worker, false),
            actor(task_id, "l2_reviewer", l2, false),
            actor(task_id, "l3_reviewer", l3, false),
            actor(task_id, "l4_reviewer", l4, false),
            actor(task_id, "l5_reviewer", l5, false),
            actor(task_id, "finalizer", finalizer, false),
            actor(task_id, "merge_request_creator", mr_creator, false),
            actor(task_id, "acceptor", acceptor, false),
        ],
        vec![],
        vec![],
    );

    state = aggregate_of(apply(&workflow, state, TaskEvent::Created, now()).unwrap());
    assert_eq!(state.task.stage.as_deref(), Some("design"));
    assert!(
        state
            .actors
            .iter()
            .any(|a| a.account_id == worker && a.active)
    );

    state = aggregate_of(operation(&workflow, state, "completed", worker));
    assert_eq!(state.task.stage.as_deref(), Some("review_l2"));
    assert!(state.actors.iter().any(|a| a.account_id == l2 && a.active));

    state = aggregate_of(operation(&workflow, state, "rejected", l2));
    assert_eq!(state.task.stage.as_deref(), Some("design"));
    state = aggregate_of(operation(&workflow, state, "completed", worker));
    state = aggregate_of(operation(&workflow, state, "approved", l2));
    assert_eq!(state.task.stage.as_deref(), Some("review_l3"));

    state = aggregate_of(operation(&workflow, state, "approved", l3));
    assert_eq!(state.task.stage.as_deref(), Some("review_l4"));
    state = aggregate_of(operation(&workflow, state, "approved", l4));
    assert_eq!(state.task.stage.as_deref(), Some("review_l5"));
    state = aggregate_of(operation(&workflow, state, "approved", l5));
    assert_eq!(state.task.stage.as_deref(), Some("merge_request"));
    state = aggregate_of(operation(&workflow, state, "created", mr_creator));
    assert_eq!(state.task.stage.as_deref(), Some("human_review"));
    state = aggregate_of(operation(&workflow, state, "merge", acceptor));
    assert_eq!(state.task.stage.as_deref(), Some("finalize"));

    let completed = operation(&workflow, state, "done", finalizer);
    assert_eq!(completed.task.state, TaskState::Completed);
    assert_eq!(completed.task.result.as_deref(), Some("completed"));
}

#[test]
fn iteration_flow_handles_changes_and_rejection() {
    let workflow = builtin("iteration");
    let leaf = task("iteration", TaskState::Pending, None);
    let task_id = leaf.id;
    let implementer = Uuid::now_v7();
    let reviewer = Uuid::now_v7();
    let acceptor = Uuid::now_v7();
    let mut state = aggregate(
        leaf,
        vec![
            actor(task_id, "implementer", implementer, false),
            actor(task_id, "reviewer", reviewer, false),
            actor(task_id, "acceptor", acceptor, false),
        ],
        vec![],
        vec![],
    );

    state = aggregate_of(apply(&workflow, state, TaskEvent::Created, now()).unwrap());
    state = aggregate_of(operation(&workflow, state, "started", implementer));
    assert!(
        state
            .actors
            .iter()
            .any(|a| a.account_id == implementer && a.active)
    );

    state = aggregate_of(operation(
        &workflow,
        state,
        "implementation_complete",
        implementer,
    ));
    assert_eq!(state.task.stage.as_deref(), Some("review"));

    state = aggregate_of(operation(&workflow, state, "changes_requested", reviewer));
    assert_eq!(state.task.stage.as_deref(), Some("implementation"));

    state = aggregate_of(operation(
        &workflow,
        state,
        "implementation_complete",
        implementer,
    ));
    state = aggregate_of(operation(&workflow, state, "review_approved", reviewer));
    assert_eq!(state.task.stage.as_deref(), Some("acceptance"));

    state = aggregate_of(operation(&workflow, state, "rejected", acceptor));
    assert_eq!(state.task.stage.as_deref(), Some("implementation"));

    state = aggregate_of(operation(
        &workflow,
        state,
        "implementation_complete",
        implementer,
    ));
    state = aggregate_of(operation(&workflow, state, "review_approved", reviewer));
    let completed = operation(&workflow, state, "approved", acceptor);
    assert_eq!(completed.task.state, TaskState::Completed);
    assert_eq!(completed.task.result.as_deref(), Some("approved"));
}

#[test]
fn release_flow_returns_to_candidate_until_healthy() {
    let workflow = builtin("release");
    let leaf = task("release", TaskState::Pending, None);
    let task_id = leaf.id;
    let release_manager = Uuid::now_v7();
    let verifier = Uuid::now_v7();
    let approver = Uuid::now_v7();
    let deployer = Uuid::now_v7();
    let observer = Uuid::now_v7();
    let mut state = aggregate(
        leaf,
        vec![
            actor(task_id, "release_manager", release_manager, false),
            actor(task_id, "verifier", verifier, false),
            actor(task_id, "approver", approver, false),
            actor(task_id, "deployer", deployer, false),
            actor(task_id, "observer", observer, false),
        ],
        vec![],
        vec![],
    );

    state = aggregate_of(apply(&workflow, state, TaskEvent::Created, now()).unwrap());
    state = aggregate_of(operation(&workflow, state, "started", release_manager));
    state = aggregate_of(operation(&workflow, state, "completed", release_manager));
    state = aggregate_of(operation(&workflow, state, "verification_failed", verifier));
    assert_eq!(state.task.stage.as_deref(), Some("candidate"));

    state = aggregate_of(operation(&workflow, state, "completed", release_manager));
    state = aggregate_of(operation(&workflow, state, "verified", verifier));
    state = aggregate_of(operation(&workflow, state, "approved", approver));
    state = aggregate_of(operation(&workflow, state, "deploy_failed", deployer));
    assert_eq!(state.task.stage.as_deref(), Some("candidate"));

    state = aggregate_of(operation(&workflow, state, "completed", release_manager));
    state = aggregate_of(operation(&workflow, state, "verified", verifier));
    state = aggregate_of(operation(&workflow, state, "approved", approver));
    state = aggregate_of(operation(&workflow, state, "deployed", deployer));
    let completed = operation(&workflow, state, "healthy", observer);
    assert_eq!(completed.task.state, TaskState::Completed);
    assert_eq!(completed.task.stage.as_deref(), Some("observation"));
    assert_eq!(completed.task.result.as_deref(), Some("released"));
}

#[test]
fn release_stops_retrying_after_the_round_budget() {
    let workflow = builtin("release");
    let leaf = task("release", TaskState::Pending, None);
    let task_id = leaf.id;
    let release_manager = Uuid::now_v7();
    let verifier = Uuid::now_v7();
    let approver = Uuid::now_v7();
    let deployer = Uuid::now_v7();
    let observer = Uuid::now_v7();
    let mut state = aggregate(
        leaf,
        vec![
            actor(task_id, "release_manager", release_manager, false),
            actor(task_id, "verifier", verifier, false),
            actor(task_id, "approver", approver, false),
            actor(task_id, "deployer", deployer, false),
            actor(task_id, "observer", observer, false),
        ],
        vec![],
        vec![],
    );

    // Two rounds that fail in verification return to the candidate stage; the third one
    // exhausts the budget the definition declares for itself, so the task fails instead of
    // circling `candidate → verification → approval → deployment → observation` forever.
    state = aggregate_of(apply(&workflow, state, TaskEvent::Created, now()).unwrap());
    for _ in 0..2 {
        state = aggregate_of(operation(&workflow, state, "started", release_manager));
        state = aggregate_of(operation(&workflow, state, "completed", release_manager));
        state = aggregate_of(operation(&workflow, state, "verification_failed", verifier));
        assert_eq!(state.task.stage.as_deref(), Some("candidate"));
    }

    state = aggregate_of(operation(&workflow, state, "started", release_manager));
    state = aggregate_of(operation(&workflow, state, "completed", release_manager));
    let exhausted = operation(&workflow, state, "verification_failed", verifier);
    assert_eq!(exhausted.task.state, TaskState::Failed);
    assert_eq!(exhausted.task.stage.as_deref(), Some("failed"));
}

#[test]
fn integration_test_reports_the_levels_that_failed() {
    let workflow = builtin("integration_test");
    let leaf = task("integration_test", TaskState::Pending, None);
    let task_id = leaf.id;
    let l2 = Uuid::now_v7();
    let l3 = Uuid::now_v7();
    let l4 = Uuid::now_v7();
    let l5 = Uuid::now_v7();
    let finalizer = Uuid::now_v7();
    let mut state = aggregate(
        leaf,
        vec![
            actor(task_id, "test_l2", l2, false),
            actor(task_id, "test_l3", l3, false),
            actor(task_id, "test_l4", l4, false),
            actor(task_id, "test_l5", l5, false),
            actor(task_id, "finalizer", finalizer, false),
        ],
        vec![],
        vec![],
    );

    // A level that failed is remembered past its own stage: the task var survives the stage
    // change that throws the stage-local `decision` away, so `finalize` can report it.
    state = aggregate_of(apply(&workflow, state, TaskEvent::Created, now()).unwrap());
    state = aggregate_of(operation(&workflow, state, "failed", l2));
    state = aggregate_of(operation(&workflow, state, "passed", l3));
    state = aggregate_of(operation(&workflow, state, "failed", l4));
    state = aggregate_of(operation(&workflow, state, "passed", l5));
    let completed = operation(&workflow, state, "done", finalizer);
    assert_eq!(completed.task.state, TaskState::Failed);
    assert_eq!(completed.task.stage.as_deref(), Some("failed"));
}

#[test]
fn integration_test_completes_when_every_level_passed() {
    let workflow = builtin("integration_test");
    let leaf = task("integration_test", TaskState::Pending, None);
    let task_id = leaf.id;
    let l2 = Uuid::now_v7();
    let l3 = Uuid::now_v7();
    let l4 = Uuid::now_v7();
    let l5 = Uuid::now_v7();
    let finalizer = Uuid::now_v7();
    let mut state = aggregate(
        leaf,
        vec![
            actor(task_id, "test_l2", l2, false),
            actor(task_id, "test_l3", l3, false),
            actor(task_id, "test_l4", l4, false),
            actor(task_id, "test_l5", l5, false),
            actor(task_id, "finalizer", finalizer, false),
        ],
        vec![],
        vec![],
    );

    state = aggregate_of(apply(&workflow, state, TaskEvent::Created, now()).unwrap());
    for (level, actor_id) in [
        ("test_l2", l2),
        ("test_l3", l3),
        ("test_l4", l4),
        ("test_l5", l5),
    ] {
        assert_eq!(state.task.stage.as_deref(), Some(level));
        state = aggregate_of(operation(&workflow, state, "passed", actor_id));
    }
    let completed = operation(&workflow, state, "done", finalizer);
    assert_eq!(completed.task.state, TaskState::Completed);
    assert_eq!(completed.task.result.as_deref(), Some("completed"));
}

#[test]
fn an_audit_failure_still_reaches_the_synthesis_stage() {
    // `audits` used to gate its only exit on `count_failed_children(...) == 0`. A failed audit
    // is not terminal, so with one of them the round stayed in a stage that declares no active
    // role and no operation: nothing could move it, and the `failed > 0 → result = 'failed'`
    // branch of `synthesis` was dead code. The exit waits for active audits only now, and the
    // `failed` counter the event handler increments decides the result.
    for (workflow_id, audits) in [
        (
            "daily_check",
            vec![
                "requirements_audit",
                "design_audit",
                "code_audit",
                "test_audit",
            ],
        ),
        (
            "feedback_cycle",
            vec![
                "requirements_audit",
                "design_audit",
                "code_audit",
                "test_audit",
                "product_audit",
            ],
        ),
    ] {
        let workflow = builtin(workflow_id);
        let synthesizer = Uuid::now_v7();
        let parent = with_vars(
            &workflow,
            task(workflow_id, TaskState::InProgress, Some("audits")),
        );
        let task_id = parent.id;
        let failed_workflow = audits[0];
        let failed_id = Uuid::now_v7();
        let mut children: Vec<ChildState> = audits[1..]
            .iter()
            .map(|audit| ChildState {
                task_id: Uuid::now_v7(),
                workflow: WorkflowId::new(*audit),
                state: TaskState::Completed,
                result: Some(TaskResult::new("completed")),
            })
            .collect();
        children.push(ChildState {
            task_id: failed_id,
            workflow: WorkflowId::new(failed_workflow),
            state: TaskState::Failed,
            result: None,
        });
        let state = aggregate(
            parent,
            vec![actor(task_id, "synthesizer", synthesizer, false)],
            vec![],
            children,
        );
        let mutation = apply(
            &workflow,
            state.clone(),
            TaskEvent::ChildStateChanged {
                child_id: failed_id,
                child_workflow: WorkflowId::new(failed_workflow),
                child_state: TaskState::Failed,
                result: None,
            },
            now(),
        )
        .unwrap();
        assert_eq!(
            mutation.task.stage.as_deref(),
            Some("synthesis"),
            "{workflow_id}"
        );

        let state = absorb(state, mutation);
        assert_eq!(
            state.task.task_variables.get("failed"),
            Some(&VariableValue::Int(1)),
            "{workflow_id}"
        );
        let ended = operation(&workflow, state, "synthesized", synthesizer);
        assert_eq!(ended.task.state, TaskState::Completed, "{workflow_id}");
        assert_eq!(
            ended.task.result.as_deref(),
            Some("failed"),
            "{workflow_id}"
        );
    }
}

#[test]
fn an_abandoned_audit_is_not_reported_as_a_passed_check() {
    // An abandoned audit is `completed` with `result = 'abandoned'`: neither a success nor a
    // `failed` child, so `count_active_children` no longer sees it. The `audits` event handler
    // counts it as a failed audit (`if result == 'completed' { done } else { failed + 1 }`),
    // so `synthesis` reports `result = 'failed'` for a check nobody performed instead of
    // `completed`.
    let workflow = builtin("daily_check");
    let synthesizer = Uuid::now_v7();
    let parent = with_vars(
        &workflow,
        task("daily_check", TaskState::InProgress, Some("audits")),
    );
    let task_id = parent.id;
    let abandoned_id = Uuid::now_v7();
    let state = aggregate(
        parent,
        vec![actor(task_id, "synthesizer", synthesizer, false)],
        vec![],
        vec![
            ChildState {
                task_id: Uuid::now_v7(),
                workflow: WorkflowId::new("requirements_audit"),
                state: TaskState::Completed,
                result: Some(TaskResult::new("completed")),
            },
            ChildState {
                task_id: abandoned_id,
                workflow: WorkflowId::new("code_audit"),
                state: TaskState::Completed,
                result: Some(TaskResult::new("abandoned")),
            },
        ],
    );
    let mutation = apply(
        &workflow,
        state.clone(),
        TaskEvent::ChildStateChanged {
            child_id: abandoned_id,
            child_workflow: WorkflowId::new("code_audit"),
            child_state: TaskState::Completed,
            result: Some(TaskResult::new("abandoned")),
        },
        now(),
    )
    .unwrap();
    assert_eq!(mutation.task.stage.as_deref(), Some("synthesis"));

    let state = absorb(state, mutation);
    assert_eq!(
        state.task.task_variables.get("failed"),
        Some(&VariableValue::Int(1))
    );
    let ended = operation(&workflow, state, "synthesized", synthesizer);
    assert_eq!(ended.task.state, TaskState::Completed);
    assert_eq!(ended.task.result.as_deref(), Some("failed"));
}

#[test]
fn integration_test_retry_clears_the_failed_levels() {
    // `failed_levels` counts how many levels of *this* round did not pass, but nothing zeroed
    // it on `retry`: after one failed level every later round hit `done and failed_levels > 0`
    // and the task ended `failed` again even when the four tests all passed, so `retry` never
    // bought a second evaluation. It is declared `reset_on_retry`, like the iterations'
    // `blocked_rounds`.
    let workflow = builtin("integration_test");
    let leaf = task("integration_test", TaskState::Pending, None);
    let task_id = leaf.id;
    let l2 = Uuid::now_v7();
    let l3 = Uuid::now_v7();
    let l4 = Uuid::now_v7();
    let l5 = Uuid::now_v7();
    let finalizer = Uuid::now_v7();
    let state = aggregate(
        leaf,
        vec![
            actor(task_id, "test_l2", l2, false),
            actor(task_id, "test_l3", l3, false),
            actor(task_id, "test_l4", l4, false),
            actor(task_id, "test_l5", l5, false),
            actor(task_id, "finalizer", finalizer, false),
        ],
        vec![],
        vec![],
    );

    let mut state = aggregate_of(apply(&workflow, state, TaskEvent::Created, now()).unwrap());
    state = aggregate_of(operation(&workflow, state, "failed", l2));
    state = aggregate_of(operation(&workflow, state, "passed", l3));
    state = aggregate_of(operation(&workflow, state, "passed", l4));
    state = aggregate_of(operation(&workflow, state, "passed", l5));
    let failed = operation(&workflow, state, "done", finalizer);
    assert_eq!(failed.task.state, TaskState::Failed);
    assert_eq!(failed.task.stage.as_deref(), Some("failed"));

    let retried = operation(
        &workflow,
        aggregate_of(failed),
        crate::RETRY_OPERATION,
        Uuid::now_v7(),
    );
    assert_eq!(retried.task.stage.as_deref(), Some("test_l2"));
    assert_eq!(retried.task.state, TaskState::InProgress);
    assert_eq!(
        retried.task.task_variables.get("failed_levels"),
        Some(&VariableValue::Int(0)),
        "the retried round must be evaluated on its own results"
    );

    // The retried round really can end `completed` now.
    let mut state = aggregate_of(retried);
    for (level, actor_id) in [
        ("test_l2", l2),
        ("test_l3", l3),
        ("test_l4", l4),
        ("test_l5", l5),
    ] {
        assert_eq!(state.task.stage.as_deref(), Some(level));
        state = aggregate_of(operation(&workflow, state, "passed", actor_id));
    }
    let completed = operation(&workflow, state, "done", finalizer);
    assert_eq!(completed.task.state, TaskState::Completed);
    assert_eq!(completed.task.result.as_deref(), Some("completed"));
}

#[test]
fn project_walks_lifecycle_and_completes() {
    let workflow = builtin("project");
    let root = task("project", TaskState::Pending, None);
    let mut state = aggregate(root, vec![], vec![], vec![]);

    let mutation = apply(&workflow, state.clone(), TaskEvent::Created, now()).unwrap();
    assert_eq!(mutation.task.stage.as_deref(), Some("goal"));
    assert_eq!(mutation.children[0].task.title, "项目文档撰写");
    state = absorb(state, mutation);

    let steps = [
        ("goal_clarification", "requirements_analysis"),
        ("requirements_analysis", "interaction_design"),
        ("interaction_design", "architecture"),
        ("architecture_design", "detailed_design"),
        ("detailed_design", "test_planning"),
        ("test_planning", "iteration"),
    ];
    for (child_workflow, expected_stage) in steps {
        let child_id = state.children.last().unwrap().task_id;
        let (updated, mutation) =
            child_changed(&workflow, state, child_id, child_workflow, "approved");
        assert_eq!(mutation.task.stage.as_deref(), Some(expected_stage));
        state = absorb(updated, mutation);
    }
    assert_eq!(
        state.children.last().map(|child| child.workflow.as_str()),
        Some("iteration")
    );
    assert_eq!(state.children.last().unwrap().state, TaskState::Pending);
    let iteration = state.children.last().unwrap().task_id;

    let (updated, mutation) = child_changed(&workflow, state, iteration, "iteration", "approved");
    assert_eq!(mutation.task.stage.as_deref(), Some("test_execution"));
    assert_eq!(mutation.children.len(), 1);
    assert_eq!(
        mutation.children[0].task.workflow.as_str(),
        "test_execution"
    );
    state = absorb(updated, mutation);

    let test_execution = state.children.last().unwrap().task_id;
    let (_, mutation) = child_changed(
        &workflow,
        state,
        test_execution,
        "test_execution",
        "approved",
    );
    assert_eq!(mutation.task.state, TaskState::Completed);
    assert_eq!(mutation.task.result.as_deref(), Some("approved"));
}

#[test]
fn human_roles_only_approve() {
    for workflow in builtin_workflows() {
        let human_roles = workflow
            .roles()
            .iter()
            .filter(|role| role.kind == crate::RoleKind::Human)
            .map(|role| role.name.as_str())
            .collect::<std::collections::HashSet<_>>();
        if human_roles.is_empty() {
            continue;
        }
        for stage in workflow.stages() {
            if !stage
                .active_roles
                .iter()
                .any(|role| human_roles.contains(role.as_str()))
            {
                continue;
            }
            for operation in &stage.operations {
                assert!(
                    matches!(
                        operation.name.as_str(),
                        "approved"
                            | "approve"
                            | "review_approved"
                            | "review_rejected"
                            | "rejected"
                            | "merge"
                            | "conflict"
                            | "close"
                    ),
                    "{} stage {} exposes non-approval human operation {}",
                    workflow.id(),
                    stage.name,
                    operation.name
                );
            }
        }
    }
}

#[test]
fn autonomous_root_starts_with_human_goal_clarification() {
    let workflow = builtin("autonomous_software_development");
    let root = task("autonomous_software_development", TaskState::Pending, None);
    let mutation = apply(
        &workflow,
        aggregate(root, vec![], vec![], vec![]),
        TaskEvent::Created,
        now(),
    )
    .unwrap();

    assert_eq!(mutation.task.state, TaskState::InProgress);
    assert_eq!(mutation.task.stage.as_deref(), Some("goal"));
    assert_eq!(mutation.children.len(), 1);
    assert_eq!(
        mutation.children[0].task.workflow.as_str(),
        "goal_clarification"
    );
}

#[test]
fn project_failure_branch_completes_with_failed_result() {
    let workflow = builtin("project");
    let root = task("project", TaskState::InProgress, Some("goal"));
    let child = ChildState {
        task_id: Uuid::now_v7(),
        workflow: WorkflowId::new("goal_clarification"),
        state: TaskState::Failed,
        result: None,
    };
    let child_id = child.task_id;
    // The child that failed is still a child of the task, and `TaskState::Failed` is not a
    // terminal state (`is_terminal` only answers `Completed`). A completion with a failure
    // result is allowed with such a child - it ends *because* of it (`complete`); without that
    // the mutation below rolled back and the failure event was replayed forever.
    let (_, mutation) = child_changed(
        &workflow,
        aggregate(root, vec![], vec![], vec![child]),
        child_id,
        "goal_clarification",
        "failed",
    );
    assert_eq!(mutation.task.stage.as_deref(), Some("goal"));
    assert_eq!(mutation.task.state, TaskState::Completed);
    assert_eq!(mutation.task.result.as_deref(), Some("failed"));
}

#[test]
fn project_treats_an_abandoned_child_as_a_failed_stage() {
    let workflow = builtin("project");
    let root = task("project", TaskState::InProgress, Some("goal"));
    // `abandon` completes the child with `result = 'abandoned'`, which is neither "approved"
    // nor one of the failure results the handlers used to list: `outcome` stayed empty and the
    // task sat in its stage with no transition left to take.
    let (_, mutation) = child_changed(
        &workflow,
        aggregate(root, vec![], vec![], vec![]),
        Uuid::now_v7(),
        "goal_clarification",
        "abandoned",
    );
    assert_eq!(mutation.task.state, TaskState::Completed);
    assert_eq!(mutation.task.result.as_deref(), Some("failed"));
}

#[test]
fn project_abandoned_iteration_fails_the_stage_instead_of_starting_another_round() {
    // `iteration` ended its chain with `else if <failure results> {} else { next = true }`,
    // and `abandoned` - the result `abandon` writes on a completed child - was not in that
    // list, so giving up on a round was read as "nothing more to do": `next` re-entered
    // `iteration` and created another `Iteration` child, once per abandon. The stage now
    // fails on every completed result it does not recognise as success, like the other
    // stages of the lifecycle.
    let workflow = builtin("project");
    let root = task("project", TaskState::InProgress, Some("iteration"));
    let (_, mutation) = child_changed(
        &workflow,
        aggregate(root, vec![], vec![], vec![]),
        Uuid::now_v7(),
        "iteration",
        "abandoned",
    );
    assert_eq!(mutation.task.stage.as_deref(), Some("iteration"));
    assert_eq!(mutation.task.state, TaskState::Completed);
    assert_eq!(mutation.task.result.as_deref(), Some("failed"));
    assert!(
        mutation.children.is_empty(),
        "an abandoned round must not start another iteration"
    );
}

#[test]
fn autonomous_treats_an_abandoned_child_as_a_failed_stage() {
    let workflow = builtin("autonomous_software_development");
    let root = task(
        "autonomous_software_development",
        TaskState::InProgress,
        Some("goal"),
    );
    // Same shape as the `project` flow: `abandon` completes the child with
    // `result = 'abandoned'`, which none of the per-stage result lists name, so each handler
    // has to treat a completed child it does not recognise as a failed round instead of
    // leaving `outcome` empty and the task parked in its stage.
    let (_, mutation) = child_changed(
        &workflow,
        aggregate(root, vec![], vec![], vec![]),
        Uuid::now_v7(),
        "goal_clarification",
        "abandoned",
    );
    assert_eq!(mutation.task.state, TaskState::Completed);
    assert_eq!(mutation.task.result.as_deref(), Some("failed"));
}

#[test]
fn autonomous_abandoned_iteration_fails_the_stage_instead_of_starting_another_round() {
    // `development` ended its chain with `else if <failure results> {} else { next = true }`,
    // and `abandoned` - the result `abandon` writes on a completed child - was not in that
    // list, so giving up on a round was read as "nothing more to do": `next` re-entered
    // `development` and created another `Iteration` child, once per abandon. The stage now
    // fails on every completed result it does not recognise as success, like the others.
    let workflow = builtin("autonomous_software_development");
    let root = task(
        "autonomous_software_development",
        TaskState::InProgress,
        Some("development"),
    );
    let (_, mutation) = child_changed(
        &workflow,
        aggregate(root, vec![], vec![], vec![]),
        Uuid::now_v7(),
        "iteration",
        "abandoned",
    );
    assert_eq!(mutation.task.stage.as_deref(), Some("development"));
    assert_eq!(mutation.task.state, TaskState::Completed);
    assert_eq!(mutation.task.result.as_deref(), Some("failed"));
    assert!(
        mutation.children.is_empty(),
        "an abandoned round must not start another iteration"
    );
}

#[test]
fn autonomous_child_success_advances_to_the_next_stage() {
    // Every stage handler ended its success branch with an extra
    // `if <failure results> {} else { outcome = 'failed' }`, so a child that completed with
    // `completed`/`approved`/`released` was rewritten to `outcome = 'failed'` right after
    // `outcome = 'approved'` and the lifecycle stopped in its first stage. The success branch
    // is the one that has to win, and only a result the stage does not recognise (an
    // `abandoned` one, say) may fall through to `failed`. `development` carried a variant of
    // the same bug: it ended with `else if <failure results> {} else { next = true }`, so an
    // `abandoned` round fell through to `next` and started another iteration instead of
    // failing the stage. It now runs the same single judgement as the other stages (`next`
    // and its self-transition are gone), which makes the success path in this table and the
    // abandoned-iteration test above cover it between them. The table holds the stages whose
    // child succeeds with `completed`/`approved`; `release` is not in it because its child
    // (`release`) succeeds with `released` and has its own test below, and `running` is the
    // last stage, so it has no successor (`next_stage` would panic on it).
    for (stage, child_workflow) in [
        ("goal", "goal_clarification"),
        ("requirements_analysis", "requirements_analysis"),
        ("interaction_design", "interaction_design"),
        ("architecture", "architecture_design"),
        ("detailed_design", "detailed_design"),
        ("test_planning", "test_planning"),
        ("development", "iteration"),
        ("test_execution", "test_execution"),
        ("design_baseline", "design_baseline"),
    ] {
        let workflow = builtin("autonomous_software_development");
        let root = task(
            "autonomous_software_development",
            TaskState::InProgress,
            Some(stage),
        );
        let (_, mutation) = child_changed(
            &workflow,
            aggregate(root, vec![], vec![], vec![]),
            Uuid::now_v7(),
            child_workflow,
            "approved",
        );
        assert_eq!(
            mutation.task.stage.as_deref(),
            Some(next_stage(stage)),
            "{stage}"
        );
        assert_eq!(mutation.task.state, TaskState::InProgress, "{stage}");
        assert!(mutation.task.result.is_none(), "{stage}");
    }
}

#[test]
fn autonomous_release_success_advances_to_running() {
    let workflow = builtin("autonomous_software_development");
    let root = task(
        "autonomous_software_development",
        TaskState::InProgress,
        Some("release"),
    );
    let (_, mutation) = child_changed(
        &workflow,
        aggregate(root, vec![], vec![], vec![]),
        Uuid::now_v7(),
        "release",
        "released",
    );
    assert_eq!(mutation.task.stage.as_deref(), Some(next_stage("release")));
    assert_eq!(mutation.task.state, TaskState::InProgress);
}

#[test]
fn operation_on_a_pending_task_starts_it() {
    let body: WorkflowBody = serde_json::from_str(
        r#"{
            "schema_version": 1,
            "roles": [{"name": "worker", "kind": "agent", "assignment": "custom"}],
            "initial_stage": "work",
            "stages": [{
                "name": "work",
                "active_roles": ["worker"],
                "operations": [{
                    "name": "go",
                    "display_name": "Go",
                    "description": "Start working.",
                    "roles": ["worker"],
                    "action": ""
                }],
                "transitions": []
            }]
        }"#,
    )
    .unwrap();
    let workflow = DefinitionWorkflow::new("custom", body);
    let leaf = task("custom", TaskState::Pending, Some("work"));
    let task_id = leaf.id;
    let worker = Uuid::now_v7();
    let state = aggregate(
        leaf,
        vec![actor(task_id, "worker", worker, true)],
        vec![],
        vec![],
    );

    let mutation = operation(&workflow, state, "go", worker);
    assert_eq!(mutation.task.state, TaskState::InProgress);
    assert_eq!(mutation.task.stage.as_deref(), Some("work"));
}

#[test]
fn platform_start_requires_bound_agent_roles() {
    let body: WorkflowBody = serde_json::from_str(
        r#"{
            "schema_version": 1,
            "roles": [{"name": "worker", "kind": "agent", "assignment": "custom"}],
            "initial_stage": "work",
            "stages": [{
                "name": "work",
                "active_roles": ["worker"],
                "operations": [],
                "transitions": []
            }]
        }"#,
    )
    .unwrap();
    let workflow = DefinitionWorkflow::new("custom", body);
    let leaf = task("custom", TaskState::Pending, Some("work"));
    let task_id = leaf.id;
    let worker = Uuid::now_v7();
    let state = aggregate(leaf, vec![], vec![], vec![]);

    let error = apply(
        &workflow,
        state.clone(),
        TaskEvent::Operation {
            operation: OperationName::new(START_OPERATION),
            actor_id: worker,
        },
        now(),
    )
    .unwrap_err();
    assert!(matches!(error, TaskError::UnboundRoles(_)));

    let mutation = operation(
        &workflow,
        aggregate(
            state.task,
            vec![actor(task_id, "worker", worker, true)],
            vec![],
            vec![],
        ),
        START_OPERATION,
        worker,
    );
    assert_eq!(mutation.task.state, TaskState::InProgress);
}

#[test]
fn platform_accept_completes_with_approved_result() {
    let workflow = builtin("goal_clarification");
    let leaf = task(
        "goal_clarification",
        TaskState::InProgress,
        Some("clarification"),
    );
    let state = aggregate(leaf, vec![], vec![], vec![]);

    let mutation = operation(&workflow, state, ACCEPT_OPERATION, Uuid::now_v7());

    assert_eq!(mutation.task.state, TaskState::Completed);
    assert_eq!(mutation.task.result, Some(TaskResult::new("approved")));
    assert!(
        mutation
            .events
            .iter()
            .any(|event| event.kind == DomainEventKind::TaskCompleted)
    );
}

#[test]
fn stage_entry_resets_variables() {
    let body: WorkflowBody = serde_json::from_str(
        r#"{
            "schema_version": 1,
            "roles": [
                {"name": "worker", "kind": "agent", "assignment": "custom"},
                {"name": "reviewer", "kind": "agent", "assignment": "custom"}
            ],
            "initial_stage": "work",
            "stages": [
                {
                    "name": "work",
                    "active_roles": ["worker"],
                    "vars": {"completed": {"type": "bool", "display_name": "Completed"}},
                    "operations": [{
                        "name": "finish",
                        "display_name": "Finish",
                        "description": "Finish the work.",
                        "roles": ["worker"],
                        "action": "completed = true"
                    }],
                    "transitions": [{"on": "completed", "to": "review"}]
                },
                {
                    "name": "review",
                    "active_roles": ["reviewer"],
                    "vars": {"approved": {"type": "bool", "display_name": "Approved"}},
                    "operations": [{
                        "name": "approve",
                        "display_name": "Approve",
                        "description": "Approve the work.",
                        "roles": ["reviewer"],
                        "action": "approved = true"
                    }],
                    "transitions": [
                        {"on": "approved", "to": "review"},
                        {"on": "not approved", "to": "work"}
                    ]
                }
            ]
        }"#,
    )
    .unwrap();
    let workflow = DefinitionWorkflow::new("reset", body);
    let mut leaf = task("reset", TaskState::InProgress, Some("work"));
    leaf.stage_variables.insert(
        "leftover".to_string(),
        VariableValue::String("stale".to_string()),
    );
    let task_id = leaf.id;
    let worker = Uuid::now_v7();
    let reviewer = Uuid::now_v7();
    let state = aggregate(
        leaf,
        vec![
            actor(task_id, "worker", worker, true),
            actor(task_id, "reviewer", reviewer, true),
        ],
        vec![],
        vec![],
    );

    let mutation = operation(&workflow, state, "finish", worker);
    assert_eq!(mutation.task.stage.as_deref(), Some("review"));
    assert_eq!(mutation.task.stage_variables.len(), 1);
    assert_eq!(
        mutation.task.stage_variables.get("approved"),
        Some(&VariableValue::Bool(false))
    );

    let mutation = apply(
        &workflow,
        aggregate_of(mutation),
        TaskEvent::Operation {
            operation: OperationName::new("approve"),
            actor_id: reviewer,
        },
        now(),
    )
    .unwrap();
    assert_eq!(mutation.task.stage.as_deref(), Some("review"));
    assert_eq!(
        mutation.task.stage_variables.get("approved"),
        Some(&VariableValue::Bool(false))
    );
}

#[test]
fn actor_bound_only_reactivates_roles_of_the_current_stage() {
    let workflow = builtin("goal_clarification");
    let leaf = task(
        "goal_clarification",
        TaskState::InProgress,
        Some("clarification"),
    );
    let task_id = leaf.id;
    let clarifier = Uuid::now_v7();
    let acceptor = Uuid::now_v7();
    let state = aggregate(
        leaf,
        vec![
            actor(task_id, "clarifier", clarifier, true),
            actor(task_id, "acceptor", acceptor, false),
        ],
        vec![],
        vec![],
    );

    let mutation = apply(
        &workflow,
        state,
        TaskEvent::ActorBound {
            role: RoleKey::new("acceptor"),
            account_id: acceptor,
        },
        now(),
    )
    .unwrap();
    assert!(
        !mutation
            .actors
            .iter()
            .any(|actor| actor.account_id == acceptor && actor.active)
    );
}

#[test]
fn title_template_renders_fields_and_iteration_numbers() {
    let template =
        crate::TitleTemplate::parse("Iteration {count_children('iteration') + 1}").unwrap();
    let children = vec![
        ChildState {
            task_id: Uuid::now_v7(),
            workflow: WorkflowId::new("iteration"),
            state: TaskState::Completed,
            result: None,
        },
        ChildState {
            task_id: Uuid::now_v7(),
            workflow: WorkflowId::new("iteration"),
            state: TaskState::Completed,
            result: None,
        },
    ];
    let title = template
        .render(&crate::TitleContext {
            task_id: Uuid::now_v7(),
            task_title: "Root",
            stored_children: &children,
            created_children: &[],
        })
        .unwrap();
    assert_eq!(title, "Iteration 3");

    // The children this mutation created are numbered too, and they are the ones no table holds
    // yet: a stage whose titles count counts the child it created a moment ago.
    let created = [ChildState {
        task_id: Uuid::now_v7(),
        workflow: WorkflowId::new("iteration"),
        state: TaskState::Pending,
        result: None,
    }];
    let title = template
        .render(&crate::TitleContext {
            task_id: Uuid::now_v7(),
            task_title: "Root",
            stored_children: &children[..1],
            created_children: &created,
        })
        .unwrap();
    assert_eq!(title, "Iteration 3");
    let title = template
        .render(&crate::TitleContext {
            task_id: Uuid::now_v7(),
            task_title: "Root",
            stored_children: &[],
            created_children: &created,
        })
        .unwrap();
    assert_eq!(title, "Iteration 2");

    let template = crate::TitleTemplate::parse("{{literal}} {task.title}").unwrap();
    let title = template
        .render(&crate::TitleContext {
            task_id: Uuid::now_v7(),
            task_title: "Root",
            stored_children: &[],
            created_children: &[],
        })
        .unwrap();
    assert_eq!(title, "{literal} Root");
}

#[test]
fn validator_rejects_unknown_references() {
    let body: WorkflowBody = serde_json::from_str(
        r#"{
            "schema_version": 1,
            "roles": [],
            "initial_stage": "work",
            "stages": [{
                "name": "work",
                "created": [{"create_child": {"workflow": "missing", "title": "x"}}],
                "transitions": [{"on": "true", "to": "nowhere"}]
            }]
        }"#,
    )
    .unwrap();
    let validation = validate(&body, &|_| false);
    let codes: Vec<&str> = validation
        .errors
        .iter()
        .map(|issue| issue.code.as_str())
        .collect();
    assert!(codes.contains(&"unknown_child_workflow"));
    assert!(codes.contains(&"unknown_stage"));
}

#[test]
fn validator_rejects_a_title_template_that_cannot_render() {
    let body = |title: &str| -> WorkflowBody {
        serde_json::from_str(&format!(
            r#"{{
                "schema_version": 1,
                "roles": [],
                "initial_stage": "work",
                "stages": [{{
                    "name": "work",
                    "created": [{{"create_child": {{"workflow": "child", "title": {title:?}}}}}],
                    "transitions": []
                }}]
            }}"#
        ))
        .unwrap()
    };
    let path = |validation: &super::definition::Validation| -> Vec<(String, String)> {
        validation
            .errors
            .iter()
            .filter(|issue| issue.path.ends_with("create_child.title"))
            .map(|issue| (issue.path.clone(), issue.code.clone()))
            .collect()
    };

    // `build` refuses an empty title, and no count or `{task.title}` can fill these in.
    for title in ["", "   "] {
        let codes = path(&validate(&body(title), &|_| true));
        assert_eq!(
            codes,
            vec![(
                "stages[0].created[0].create_child.title".to_string(),
                "empty_title".to_string()
            )],
            "template {title:?} renders an empty title every time"
        );
    }
    let codes = path(&validate(&body("{task.title}"), &|_| true));
    assert!(codes.is_empty(), "{codes:?}");
    let codes = path(&validate(&body("{count_children('child') + 1}"), &|_| true));
    assert!(codes.is_empty(), "{codes:?}");

    // Fixed text longer than the render limit decides the rendered title on its own.
    let long = "x".repeat(crate::MAX_GENERATED_TITLE_LEN + 1);
    let codes = path(&validate(&body(&long), &|_| true));
    assert_eq!(
        codes,
        vec![(
            "stages[0].created[0].create_child.title".to_string(),
            "title_too_long".to_string()
        )],
        "text that is longer than the render limit cannot be shortened by a count"
    );
    let fits = "x".repeat(crate::MAX_GENERATED_TITLE_LEN);
    let codes = path(&validate(&body(&fits), &|_| true));
    assert!(codes.is_empty(), "{codes:?}");
}

#[test]
fn validator_requires_a_role_assignment() {
    let body: WorkflowBody = serde_json::from_str(
        r#"{
            "schema_version": 1,
            "roles": [{"name": "worker", "kind": "agent", "assignment": ""}],
            "initial_stage": "work",
            "stages": [{
                "name": "work",
                "active_roles": ["worker"],
                "operations": [],
                "transitions": []
            }]
        }"#,
    )
    .unwrap();
    let validation = validate(&body, &|_| true);
    assert!(
        validation
            .errors
            .iter()
            .any(|issue| issue.code == "missing_assignment")
    );
}

#[test]
fn validator_rejects_operations_with_inactive_roles() {
    let body: WorkflowBody = serde_json::from_str(
        r#"{
            "schema_version": 1,
            "roles": [{"name": "worker", "kind": "agent", "assignment": "custom"}],
            "initial_stage": "work",
            "stages": [{
                "name": "work",
                "active_roles": [],
                "operations": [{
                    "name": "go",
                    "display_name": "Go",
                    "description": "Start working.",
                    "roles": ["worker"],
                    "action": ""
                }]
            }]
        }"#,
    )
    .unwrap();
    let validation = validate(&body, &|_| true);
    let codes: Vec<&str> = validation
        .errors
        .iter()
        .map(|issue| issue.code.as_str())
        .collect();
    assert!(codes.contains(&"operation_role_not_active"));
    assert!(
        validation
            .warnings
            .iter()
            .any(|issue| issue.code == "operations_without_actors")
    );
}

#[test]
fn validator_reports_script_errors() {
    let body: WorkflowBody = serde_json::from_str(
        r#"{
            "schema_version": 1,
            "roles": [],
            "initial_stage": "work",
            "stages": [{
                "name": "work",
                "operations": [{
                    "name": "go",
                    "display_name": "Go",
                    "description": "Start working.",
                    "roles": [],
                    "action": "missing = true"
                }]
            }]
        }"#,
    )
    .unwrap();
    let validation = validate(&body, &|_| true);
    assert!(
        validation
            .errors
            .iter()
            .any(|issue| issue.code == "script_unknown_variable")
    );
}

#[test]
fn validator_rejects_an_issue_title_template_that_cannot_render() {
    let body = |title: &str| -> WorkflowBody {
        // The template is a script string literal, so it is written the way the script parser
        // reads it: single quotes around the template source.
        serde_json::from_str(&format!(
            r#"{{
                "schema_version": 1,
                "roles": [{{"name": "actor", "kind": "agent", "assignment": "custom"}}],
                "initial_stage": "work",
                "stages": [{{
                    "name": "work",
                    "operations": [{{
                        "name": "go",
                        "display_name": "Go",
                        "description": "Start working.",
                        "roles": ["actor"],
                        "action": "create_issue(kind = 'bug', title = '{title}')"
                    }}]
                }}]
            }}"#
        ))
        .unwrap()
    };
    for title in ["", "   "] {
        let validation = validate(&body(title), &|_| true);
        assert!(
            validation
                .errors
                .iter()
                .any(|issue| issue.code == "script_invalid_title"),
            "create_issue template {title:?} renders an empty title at run time: {:?}",
            validation.errors
        );
    }
    let validation = validate(&body("Problem: {task.title}"), &|_| true);
    assert!(
        !validation
            .errors
            .iter()
            .any(|issue| issue.code == "script_invalid_title")
    );
}

#[test]
fn validator_rejects_an_issue_title_template_that_counts_an_unknown_workflow() {
    // A `create_issue` title is a script string literal, so the body keeps it as text and the
    // template's `count_children` ids are only seen by the script checker - the one publish step
    // that still knows the workflow directory. An unknown id does not fail at run time
    // (`render_async` counts rows and finds none), it renders 0 forever, so publish has to
    // refuse it; the same id inside an expression already is `script_unknown_workflow`.
    let body = |action: &str| -> WorkflowBody {
        serde_json::from_value(serde_json::json!({
            "schema_version": 1,
            "roles": [{"name": "actor", "kind": "agent", "assignment": "custom"}],
            "initial_stage": "work",
            "stages": [{
                "name": "work",
                "operations": [{
                    "name": "go",
                    "display_name": "Go",
                    "description": "Start working.",
                    "roles": ["actor"],
                    "action": action
                }]
            }]
        }))
        .unwrap()
    };
    let known = &|workflow: &str| workflow == "iteration";
    for action in [
        // Unknown id in `title`.
        r"create_issue(kind = 'bug', title = 'Iteration {count_children(\'iteration_x\') + 1}')",
        // Unknown id in `task_title`, with a known `task_workflow`.
        r"create_issue(kind = 'bug', title = 'Bug', task_workflow = 'iteration', task_title = 'Iteration {count_children(\'iteration_x\') + 1}')",
    ] {
        let validation = validate(&body(action), known);
        assert!(
            validation
                .errors
                .iter()
                .any(|issue| issue.code == "script_unknown_workflow"),
            "create_issue template counts an unknown workflow: {action}: {:?}",
            validation.errors
        );
    }
    let validation = validate(
        &body(
            r"create_issue(kind = 'bug', title = 'Iteration {count_children(\'iteration\') + 1}', task_workflow = 'iteration', task_title = 'Iteration {count_children(\'iteration\') + 1}')",
        ),
        known,
    );
    assert!(
        !validation
            .errors
            .iter()
            .any(|issue| issue.code == "script_unknown_workflow"),
        "known count ids publish: {:?}",
        validation.errors
    );
}

#[test]
fn validator_rejects_deeply_nested_expressions() {
    // The parser builds `+`/`and`/`or` chains iteratively, so it cannot bound them while parsing:
    // the finished tree is measured after parsing instead (`script::limits::check_program`), which
    // is what the checker and the evaluator later rely on - see
    // `validator_counts_statement_nesting_and_expression_depth_together`.
    let chain = std::iter::repeat_n("1", crate::task::script::MAX_DEPTH + 8)
        .collect::<Vec<_>>()
        .join(" + ");
    let body: WorkflowBody = serde_json::from_str(&format!(
        r#"{{
            "schema_version": 1,
            "roles": [],
            "initial_stage": "work",
            "stages": [{{
                "name": "work",
                "transitions": [{{
                    "to": "work",
                    "on": "{chain} == {chain}"
                }}]
            }}]
        }}"#
    ))
    .unwrap();
    let validation = validate(&body, &|_| true);
    assert!(
        validation
            .errors
            .iter()
            .any(|issue| issue.code == "script_too_deep"),
        "expected script_too_deep, got {:?}",
        validation.errors
    );
}

#[test]
fn validator_rejects_a_chain_of_prefix_operators() {
    // `-` and `not ` are the cheapest tokens the source limit allows (`-` x 16000 + `1` is still
    // inside 16 KiB), so a prefix run is the cheapest way to build depth: the parser collects the
    // run in a loop (no frame per operator) and each operator still becomes one node, which the
    // finished-tree check refuses. Also see
    // `validator_counts_statement_nesting_and_expression_depth_together`.
    let deep = crate::task::script::MAX_DEPTH + 8;
    let body = |on: &str| -> WorkflowBody {
        serde_json::from_str(&format!(
            r#"{{
                "schema_version": 1,
                "roles": [],
                "initial_stage": "work",
                "stages": [{{ "name": "work", "transitions": [{{ "to": "work", "on": "{on}" }}] }}]
            }}"#
        ))
        .unwrap()
    };
    for on in [
        format!("{}1", "-".repeat(deep)),
        format!("{}true", "not ".repeat(deep)),
        // The same chain at the size `MAX_SOURCE_BYTES` still allows: refused while parsing, not
        // by the stack running out (which aborts the process where this test is run).
        format!("{}1", "-".repeat(16_000)),
    ] {
        let validation = validate(&body(&on), &|_| true);
        assert!(
            validation
                .errors
                .iter()
                .any(|issue| issue.code == "script_too_deep"),
            "expected script_too_deep for a chain of {} characters, got {:?}",
            on.len(),
            validation.errors
        );
    }
    // The budget is the same one `()`/`{}` nesting pays, so a chain just inside it still parses.
    let shallow = "not ".repeat(crate::task::script::MAX_DEPTH - 2) + "true";
    let validation = validate(&body(&shallow), &|_| true);
    assert!(
        !validation
            .errors
            .iter()
            .any(|issue| issue.code == "script_too_deep"),
        "{shallow} is inside MAX_DEPTH: {:?}",
        validation.errors
    );
}

#[test]
fn validator_rejects_a_chain_of_else_if_branches() {
    // `if …{} else if …{}` is one more statement per link (`else if true{}` is 14 bytes, i.e.
    // ~1100 links inside `MAX_SOURCE_BYTES`): it goes back through `Parser::statement`, the single
    // place that pays the budget, so the chain is refused instead of spending one parser frame -
    // and one frame in every later walk of the tree - per link.
    let deep = crate::task::script::MAX_DEPTH + 8;
    let body = |action: &str| -> WorkflowBody {
        serde_json::from_value(serde_json::json!({
            "schema_version": 1,
            "roles": [],
            "initial_stage": "work",
            "stages": [{
                "name": "work",
                "events": [{"event": "task.created", "action": action}]
            }]
        }))
        .unwrap()
    };
    for action in [
        format!("if true {{}}{}", "else if true{}".repeat(deep)),
        // The same chain at the size `MAX_SOURCE_BYTES` still allows: refused while parsing, not
        // by the stack running out (which aborts the process where this test is run).
        format!("if true {{}}{}", "else if true{}".repeat(1_100)),
    ] {
        let validation = validate(&body(&action), &|_| true);
        assert!(
            validation
                .errors
                .iter()
                .any(|issue| issue.code == "script_too_deep"),
            "expected script_too_deep for a chain of {} characters, got {:?}",
            action.len(),
            validation.errors
        );
    }
    // The budget is the one `{}` nesting pays too, so a chain just inside it still parses.
    let depth = crate::task::script::MAX_DEPTH - 2;
    let shallow = format!("if true {{}}{}", "else if true{}".repeat(depth));
    let validation = validate(&body(&shallow), &|_| true);
    assert!(
        !validation
            .errors
            .iter()
            .any(|issue| issue.code == "script_too_deep"),
        "an else-if chain {depth} deep is inside MAX_DEPTH: {:?}",
        validation.errors
    );
}

#[test]
fn validator_counts_statement_nesting_and_expression_depth_together() {
    // One budget, one owner: the depth of a script is the nesting of its statements *and* of the
    // expressions inside them, because both the checker and the evaluator recurse over that one
    // shape. Twenty nested blocks and a twenty-deep `not` chain are each inside `MAX_DEPTH` on
    // their own; together they are not.
    let half = crate::task::script::MAX_DEPTH / 2 + 4;
    let body = |action: &str| -> WorkflowBody {
        serde_json::from_value(serde_json::json!({
            "schema_version": 1,
            "roles": [],
            "initial_stage": "work",
            "stages": [{
                "name": "work",
                "vars": {"x": {"type": "bool", "display_name": "X"}},
                "events": [{"event": "task.created", "action": action}]
            }]
        }))
        .unwrap()
    };
    let nested = |blocks: usize, nots: usize| -> String {
        format!(
            "{}x = {}true{}",
            "{".repeat(blocks),
            "not ".repeat(nots),
            "}".repeat(blocks)
        )
    };
    for (blocks, nots) in [(half, 0), (0, half)] {
        let action = nested(blocks, nots);
        let validation = validate(&body(&action), &|_| true);
        assert!(
            !validation
                .errors
                .iter()
                .any(|issue| issue.code == "script_too_deep"),
            "{blocks} blocks and {nots} `not`s are each inside MAX_DEPTH: {:?}",
            validation.errors
        );
    }
    let action = nested(half, half);
    let validation = validate(&body(&action), &|_| true);
    assert!(
        validation
            .errors
            .iter()
            .any(|issue| issue.code == "script_too_deep"),
        "expected script_too_deep for {half} blocks around a {half}-deep expression, got {:?}",
        validation.errors
    );
}

#[test]
fn validator_reports_never_triggered_transitions() {
    let body: WorkflowBody = serde_json::from_str(
        r#"{
            "schema_version": 1,
            "roles": [],
            "initial_stage": "work",
            "stages": [
                {
                    "name": "work",
                    "vars": {"done": {"type": "bool", "display_name": "Done"}},
                    "transitions": [{"on": "done", "to": "ended"}]
                }
            ]
        }"#,
    )
    .unwrap();
    let validation = validate(&body, &|_| true);
    assert!(
        validation
            .warnings
            .iter()
            .any(|issue| issue.code == "transition_never_triggered")
    );
}

#[test]
fn pending_task_without_dependencies_can_complete_directly() {
    let body: WorkflowBody = serde_json::from_str(
        r#"{
            "schema_version": 1,
            "initial_stage": "only",
            "stages": [{
                "name": "only",
                "transitions": [
                    {"on": "true", "action": "result = 'completed'", "to": "ended"}
                ]
            }]
        }"#,
    )
    .unwrap();
    let workflow = DefinitionWorkflow::new("immediate", body);
    let leaf = task("immediate", TaskState::Pending, None);
    let mutation = apply(
        &workflow,
        aggregate(leaf, vec![], vec![], vec![]),
        TaskEvent::Created,
        now(),
    )
    .unwrap();
    assert_eq!(mutation.task.state, TaskState::Completed);
    assert_eq!(mutation.task.result.as_deref(), Some("completed"));
    assert_eq!(mutation.task.stage.as_deref(), Some("only"));
}

#[test]
fn empty_builtin_completes_immediately() {
    let workflow = builtin("empty");
    let leaf = task("empty", TaskState::Pending, None);
    let mutation = apply(
        &workflow,
        aggregate(leaf, vec![], vec![], vec![]),
        TaskEvent::Created,
        now(),
    )
    .unwrap();
    assert_eq!(mutation.task.state, TaskState::Completed);
    assert_eq!(mutation.task.result.as_deref(), Some("completed"));
}

struct BadOrder;

#[async_trait::async_trait]
impl TaskWorkflow for BadOrder {
    fn id(&self) -> &str {
        "bad-order"
    }

    async fn on_event(
        &self,
        ctx: &mut WorkflowContext<'_>,
        _event: TaskEvent,
        _conn: Option<&mut sqlx::PgConnection>,
    ) -> Result<(), TaskError> {
        ctx.complete_task(None)?;
        ctx.set_state(TaskState::InProgress)
    }
}

#[test]
fn effects_after_complete_are_rejected() {
    let leaf = task("bad-order", TaskState::Pending, None);
    let error = apply(
        &BadOrder,
        aggregate(leaf, vec![], vec![], vec![]),
        TaskEvent::Created,
        now(),
    )
    .unwrap_err();
    assert!(matches!(error, TaskError::InvalidEffect(_)));
}

#[test]
fn unknown_role_binding_is_rejected() {
    let workflow = builtin("goal_clarification");
    let leaf = task(
        "goal_clarification",
        TaskState::Pending,
        Some("clarification"),
    );
    let state = aggregate(leaf, vec![], vec![], vec![]);
    let error = apply(
        &workflow,
        state,
        TaskEvent::ActorBound {
            role: RoleKey::new("nonexistent"),
            account_id: Uuid::now_v7(),
        },
        now(),
    )
    .unwrap_err();
    assert!(matches!(error, TaskError::UnknownRole(_)));
}

#[test]
fn activation_requires_a_bound_account() {
    let workflow = builtin("goal_clarification");
    let leaf = task(
        "goal_clarification",
        TaskState::Pending,
        Some("clarification"),
    );
    let state = aggregate(leaf, vec![], vec![], vec![]);
    let error = apply(
        &workflow,
        state,
        TaskEvent::Operation {
            operation: OperationName::new("started"),
            actor_id: Uuid::now_v7(),
        },
        now(),
    )
    .unwrap_err();
    assert!(matches!(error, TaskError::Unauthorized(_)));
}

#[test]
fn create_issue_action_emits_issue_create() {
    let body: WorkflowBody = serde_json::from_str(
        r#"{
            "schema_version": 1,
            "roles": [],
            "initial_stage": "clarify",
            "stages": [{
                "name": "clarify",
                "events": [{
                    "event": "task.created",
                    "action": "create_issue(kind = 'question', title = 'Project clarification: {task.title}', description = 'Discuss the project.', relation = 'clarifies', pool = 'requirements', task_workflow = 'goal_clarification', task_title = '项目文档撰写')"
                }]
            }]
        }"#,
    )
    .unwrap();
    let workflow = DefinitionWorkflow::new("clarification", body);
    let mutation = apply(
        &workflow,
        aggregate(
            task("clarification", TaskState::Pending, None),
            vec![],
            vec![],
            vec![],
        ),
        TaskEvent::Created,
        now(),
    )
    .unwrap();
    assert_eq!(mutation.issues.len(), 1);
    let issue = &mutation.issues[0];
    assert_eq!(issue.kind, "question");
    assert_eq!(issue.title, "Project clarification: Task");
    assert_eq!(issue.description, "Discuss the project.");
    assert_eq!(issue.relation, "clarifies");
    assert_eq!(issue.pool.as_deref(), Some("requirements"));
    assert_eq!(mutation.children.len(), 1);
    let child = &mutation.children[0].task;
    assert_eq!(child.workflow.as_str(), "goal_clarification");
    assert_eq!(child.title, "项目文档撰写");
    assert_eq!(issue.link_task_id, Some(child.id));
}

#[test]
fn an_action_counts_the_children_it_creates_while_it_runs() {
    // `create_issue(task_workflow = ...)` creates its child where the statement runs, so a count or
    // a title later in the same action sees it. The child used to be created after the whole
    // action: both titles below rendered "Iteration 1" (nothing counted the first child), and
    // `first` was `false` although the transition condition that runs right after the action saw
    // one child - one expression, two answers in one trigger.
    let action = "create_issue(kind = 'task_request', title = 'Plan 1', task_workflow = 'iteration', task_title = 'Iteration {count_children(\\'iteration\\') + 1}')\n\
                  first = count_children('iteration') == 1\n\
                  create_issue(kind = 'task_request', title = 'Plan 2', task_workflow = 'iteration', task_title = 'Iteration {count_children(\\'iteration\\') + 1}')";
    let body: WorkflowBody = serde_json::from_value(serde_json::json!({
        "schema_version": 1,
        "roles": [],
        "initial_stage": "plan",
        "stages": [{
            "name": "plan",
            "vars": {"first": {"type": "bool", "display_name": "First"}},
            "events": [{"event": "task.created", "action": action}]
        }]
    }))
    .unwrap();
    let workflow = DefinitionWorkflow::new("plan", body);
    let mutation = apply(
        &workflow,
        aggregate(
            task("plan", TaskState::Pending, None),
            vec![],
            vec![],
            vec![],
        ),
        TaskEvent::Created,
        now(),
    )
    .unwrap();

    assert_eq!(mutation.issues.len(), 2);
    let child_titles: Vec<&str> = mutation
        .children
        .iter()
        .map(|child| child.task.title.as_str())
        .collect();
    assert_eq!(child_titles, vec!["Iteration 1", "Iteration 2"]);
    // The child each Issue links to is the child the action created and counted, not a second one.
    for (issue, child) in mutation.issues.iter().zip(&mutation.children) {
        assert_eq!(issue.link_task_id, Some(child.task.id));
    }
    assert_eq!(
        mutation.task.stage_variables.get("first"),
        Some(&VariableValue::Bool(true))
    );
}

#[test]
fn group_conflict_resolution_reruns_summary() {
    let workflow = builtin("code_summary_group");
    let task = task(
        "code_summary_group",
        TaskState::InProgress,
        Some("conflict_resolution"),
    );
    let task_id = task.id;
    let resolver = Uuid::now_v7();
    let state = aggregate(
        task,
        vec![actor(task_id, "conflict_resolver", resolver, true)],
        vec![],
        vec![],
    );
    let resolved = operation(&workflow, state, "conflict_resolution:resolved", resolver);
    assert_eq!(resolved.task.stage.as_deref(), Some("summary"));
    assert_eq!(resolved.task.state, TaskState::InProgress);
}

#[test]
fn group_merge_deletes_its_branch_before_completing() {
    let workflow = builtin("code_summary_group");
    let task = task("code_summary_group", TaskState::InProgress, Some("merge"));
    let task_id = task.id;
    let merger = Uuid::now_v7();
    let state = aggregate(
        task,
        vec![actor(task_id, "merger", merger, true)],
        vec![],
        vec![],
    );
    let merged = operation(&workflow, state, "merge:merge", merger);
    assert_eq!(merged.task.stage.as_deref(), Some("cleanup"));
    assert_eq!(merged.task.state, TaskState::InProgress);

    let cleaned = operation(&workflow, aggregate_of(merged), "cleanup:cleaned", merger);
    assert_eq!(cleaned.task.state, TaskState::Completed);
    assert_eq!(
        cleaned.task.result.as_ref().map(TaskResult::as_str),
        Some("merged")
    );
}

#[test]
fn code_develop_runs_through_review_test_and_merge() {
    let workflow = builtin("code_develop");
    let task = task("code_develop", TaskState::Pending, None);
    let task_id = task.id;
    let developer = Uuid::now_v7();
    let tester = Uuid::now_v7();
    let creator = Uuid::now_v7();
    let l2 = Uuid::now_v7();
    let l3 = Uuid::now_v7();
    let l4 = Uuid::now_v7();
    let l5 = Uuid::now_v7();
    let acceptor = Uuid::now_v7();
    let merger = Uuid::now_v7();
    let finalizer = Uuid::now_v7();
    let state = aggregate(
        task,
        vec![
            actor(task_id, "developer", developer, false),
            actor(task_id, "tester", tester, false),
            actor(task_id, "merge_request_creator", creator, false),
            actor(task_id, "l2_reviewer", l2, false),
            actor(task_id, "l3_reviewer", l3, false),
            actor(task_id, "l4_reviewer", l4, false),
            actor(task_id, "l5_reviewer", l5, false),
            actor(task_id, "acceptor", acceptor, false),
            actor(task_id, "merger", merger, false),
            actor(task_id, "finalizer", finalizer, false),
        ],
        vec![],
        vec![],
    );
    let mut state = aggregate_of(apply(&workflow, state, TaskEvent::Created, now()).unwrap());
    assert_eq!(state.task.stage.as_deref(), Some("develop"));

    state = aggregate_of(operation(&workflow, state, "develop:completed", developer));
    assert_eq!(state.task.stage.as_deref(), Some("test"));
    state = aggregate_of(operation(&workflow, state, "test:passed", tester));
    assert_eq!(state.task.stage.as_deref(), Some("merge_request"));
    state = aggregate_of(operation(
        &workflow,
        state,
        "merge_request:created",
        creator,
    ));
    assert_eq!(state.task.stage.as_deref(), Some("review_l2"));
    state = aggregate_of(operation(&workflow, state, "review_l2:approved", l2));
    assert_eq!(state.task.stage.as_deref(), Some("review_l3"));
    state = aggregate_of(operation(&workflow, state, "review_l3:approved", l3));
    assert_eq!(state.task.stage.as_deref(), Some("review_l4"));
    state = aggregate_of(operation(&workflow, state, "review_l4:approved", l4));
    assert_eq!(state.task.stage.as_deref(), Some("review_l5"));
    state = aggregate_of(operation(&workflow, state, "review_l5:approved", l5));
    assert_eq!(state.task.stage.as_deref(), Some("human_review"));
    state = aggregate_of(operation(
        &workflow,
        state,
        "human_review:approved",
        acceptor,
    ));
    assert_eq!(state.task.stage.as_deref(), Some("merge"));
    state = aggregate_of(operation(&workflow, state, "merge:merged", merger));
    assert_eq!(state.task.stage.as_deref(), Some("finalize"));
    state = aggregate_of(operation(&workflow, state, "finalize:done", finalizer));
    assert_eq!(state.task.stage.as_deref(), Some("cleanup"));
    let mutation = operation(&workflow, state, "cleanup:cleaned", merger);
    assert_eq!(mutation.task.state, TaskState::Completed);
    assert_eq!(
        mutation.task.result.as_ref().map(TaskResult::as_str),
        Some("completed")
    );
}

#[test]
fn design_change_runs_through_analysis_design_and_review() {
    let workflow = builtin("design_change");
    let task = task("design_change", TaskState::Pending, None);
    let task_id = task.id;
    let designer = Uuid::now_v7();
    let reviewer = Uuid::now_v7();
    let acceptor = Uuid::now_v7();
    let state = aggregate(
        task,
        vec![
            actor(task_id, "designer", designer, false),
            actor(task_id, "design_reviewer", reviewer, false),
            actor(task_id, "acceptor", acceptor, false),
        ],
        vec![],
        vec![],
    );
    let mut state = aggregate_of(apply(&workflow, state, TaskEvent::Created, now()).unwrap());
    state = aggregate_of(operation(&workflow, state, "analysis:analyzed", designer));
    assert_eq!(state.task.stage.as_deref(), Some("design"));
    state = aggregate_of(operation(&workflow, state, "design:designed", designer));
    assert_eq!(state.task.stage.as_deref(), Some("design_review"));
    state = aggregate_of(operation(
        &workflow,
        state,
        "design_review:approved",
        reviewer,
    ));
    assert_eq!(state.task.stage.as_deref(), Some("human_review"));
    state = aggregate_of(operation(&workflow, state, "human_review:merge", acceptor));
    assert_eq!(state.task.stage.as_deref(), Some("cleanup"));
    let mutation = operation(&workflow, state, "cleanup:cleaned", reviewer);
    assert_eq!(mutation.task.state, TaskState::Completed);
    assert_eq!(
        mutation.task.result.as_ref().map(TaskResult::as_str),
        Some("approved")
    );
}

#[test]
fn design_baseline_runs_through_review_human_and_merge() {
    let workflow = builtin("design_baseline");
    let task = task("design_baseline", TaskState::Pending, None);
    let task_id = task.id;
    let architect = Uuid::now_v7();
    let style_reviewer = Uuid::now_v7();
    let content_reviewer = Uuid::now_v7();
    let integrator = Uuid::now_v7();
    let acceptor = Uuid::now_v7();
    let state = aggregate(
        task,
        vec![
            actor(task_id, "architect", architect, false),
            actor(task_id, "style_reviewer", style_reviewer, false),
            actor(task_id, "content_reviewer", content_reviewer, false),
            actor(task_id, "integrator", integrator, false),
            actor(task_id, "acceptor", acceptor, false),
        ],
        vec![],
        vec![],
    );
    let mut state = aggregate_of(apply(&workflow, state, TaskEvent::Created, now()).unwrap());
    assert_eq!(state.task.stage.as_deref(), Some("baseline"));
    state = aggregate_of(operation(&workflow, state, "baseline:baselined", architect));
    assert_eq!(state.task.stage.as_deref(), Some("style_review"));
    state = aggregate_of(operation(
        &workflow,
        state,
        "style_review:rejected",
        style_reviewer,
    ));
    assert_eq!(state.task.stage.as_deref(), Some("fix"));
    state = aggregate_of(operation(&workflow, state, "fix:fixed", architect));
    assert_eq!(state.task.stage.as_deref(), Some("style_review"));
    state = aggregate_of(operation(
        &workflow,
        state,
        "style_review:approved",
        style_reviewer,
    ));
    assert_eq!(state.task.stage.as_deref(), Some("content_review"));
    state = aggregate_of(operation(
        &workflow,
        state,
        "content_review:rejected",
        content_reviewer,
    ));
    assert_eq!(state.task.stage.as_deref(), Some("fix"));
    state = aggregate_of(operation(&workflow, state, "fix:fixed", architect));
    state = aggregate_of(operation(
        &workflow,
        state,
        "style_review:approved",
        style_reviewer,
    ));
    state = aggregate_of(operation(
        &workflow,
        state,
        "content_review:approved",
        content_reviewer,
    ));
    assert_eq!(state.task.stage.as_deref(), Some("human_review"));
    state = aggregate_of(operation(&workflow, state, "human_review:merge", acceptor));
    assert_eq!(state.task.stage.as_deref(), Some("cleanup"));
    let mutation = operation(&workflow, state, "cleanup:cleaned", integrator);
    assert_eq!(mutation.task.state, TaskState::Completed);
    assert_eq!(
        mutation.task.result.as_ref().map(TaskResult::as_str),
        Some("completed")
    );
}

#[test]
fn design_baseline_failure_keeps_the_stage_and_retry_resumes_it() {
    let workflow = builtin("design_baseline");
    let task = task(
        "design_baseline",
        TaskState::InProgress,
        Some("style_review"),
    );
    let task_id = task.id;
    let reviewer = Uuid::now_v7();
    let state = aggregate(
        task,
        vec![actor(task_id, "style_reviewer", reviewer, true)],
        vec![],
        vec![],
    );
    let failed = operation(&workflow, state, "style_review:failed", reviewer);
    assert_eq!(failed.task.state, TaskState::Failed);
    assert_eq!(failed.task.stage.as_deref(), Some("style_review"));

    let retried = operation(&workflow, aggregate_of(failed), "retry", Uuid::now_v7());
    assert_eq!(retried.task.state, TaskState::InProgress);
    assert_eq!(retried.task.stage.as_deref(), Some("style_review"));

    let abandoned = operation(&workflow, aggregate_of(retried), "abandon", Uuid::now_v7());
    assert_eq!(abandoned.task.state, TaskState::Completed);
    assert_eq!(
        abandoned.task.result.as_ref().map(TaskResult::as_str),
        Some("abandoned")
    );
}

#[test]
fn abandon_refuses_a_child_that_is_still_running() {
    // `abandoned` is exempt from the "children are terminal" gate only because a `failed`
    // child is not terminal and can never become terminal on its own. A child that is still
    // `pending` or `in_progress` is work in flight: the console offers "放弃任务" on every
    // non-terminal task, so completing the parent would leave that child - and the agent
    // running it - under a task that already has no allowed operations.
    let workflow = builtin("design_consistency_maintenance");
    let task = task(
        "design_consistency_maintenance",
        TaskState::InProgress,
        Some("waiting"),
    );
    let state = aggregate(
        task,
        vec![],
        vec![],
        vec![ChildState {
            task_id: Uuid::now_v7(),
            workflow: WorkflowId::new("code_summary_group"),
            state: TaskState::InProgress,
            result: None,
        }],
    );
    let error = apply(
        &workflow,
        state,
        TaskEvent::Operation {
            operation: OperationName::new("abandon"),
            actor_id: Uuid::now_v7(),
        },
        now(),
    )
    .unwrap_err();
    assert_eq!(error, TaskError::ChildrenNotCompleted);
}

#[test]
fn abandon_closes_a_task_whose_child_failed() {
    let workflow = builtin("design_consistency_maintenance");
    let task = task(
        "design_consistency_maintenance",
        TaskState::InProgress,
        Some("waiting"),
    );
    let state = aggregate(
        task,
        vec![],
        vec![],
        vec![ChildState {
            task_id: Uuid::now_v7(),
            workflow: WorkflowId::new("code_summary_group"),
            state: TaskState::Failed,
            result: Some(TaskResult::new("failed")),
        }],
    );
    let abandoned = operation(&workflow, state, "abandon", Uuid::now_v7());
    assert_eq!(abandoned.task.state, TaskState::Completed);
    assert_eq!(
        abandoned.task.result.as_ref().map(TaskResult::as_str),
        Some("abandoned")
    );
}

#[test]
fn development_iteration_gives_up_after_three_blocked_rounds() {
    // `blocked` sends the round back to `waiting`, and the dispatcher there wakes on any
    // pooled Issue - including the ones the verifier just returned - so the same batch was
    // dispatched again and again. Nothing in the workflow bounded that loop and the task was
    // never `failed`, so it never escalated to a human. Three blocked rounds land in the
    // `failed` stage, whose `retry_to` keeps the round retryable.
    let workflow = builtin("development_iteration");
    let verifier = Uuid::now_v7();
    let mut parent = with_vars(
        &workflow,
        task(
            "development_iteration",
            TaskState::InProgress,
            Some("verify"),
        ),
    );
    parent
        .task_variables
        .insert("blocked_rounds".to_string(), VariableValue::Int(2));
    let task_id = parent.id;
    let state = aggregate(
        parent,
        vec![actor(task_id, "verifier", verifier, true)],
        vec![],
        vec![],
    );
    let mutation = operation(&workflow, state, "blocked", verifier);
    assert_eq!(mutation.task.stage.as_deref(), Some("failed"));

    // The first two rounds still go back to the pool; only the third gives up.
    let parent = with_vars(
        &workflow,
        task(
            "development_iteration",
            TaskState::InProgress,
            Some("verify"),
        ),
    );
    let task_id = parent.id;
    let state = aggregate(
        parent,
        vec![actor(task_id, "verifier", verifier, true)],
        vec![],
        vec![],
    );
    let mutation = operation(&workflow, state, "blocked", verifier);
    assert_eq!(mutation.task.stage.as_deref(), Some("waiting"));
}

/// The stage `autonomous_software_development` enters when `stage`'s child succeeds:
/// `test_planning` hands the lifecycle to `development`, `release` to `running`, and `running`
/// is the last stage, so it has no successor.
fn next_stage(stage: &str) -> &'static str {
    match stage {
        "goal" => "requirements_analysis",
        "requirements_analysis" => "interaction_design",
        "interaction_design" => "architecture",
        "architecture" => "detailed_design",
        "detailed_design" => "test_planning",
        "test_planning" => "development",
        "development" => "test_execution",
        "test_execution" => "design_baseline",
        "design_baseline" => "release",
        "release" => "running",
        other => panic!("`{other}` is not a stage with a success successor"),
    }
}

/// `task` with its variables as a running task has them: the `created` event initializes the
/// task variables and `enter_stage` the stage variables, and an action that reads one
/// (`finished = finished + 1`, `ready` in a transition) needs that default value.
fn with_vars(workflow: &DefinitionWorkflow, mut task: TaskDAO) -> TaskDAO {
    task.task_variables = workflow
        .body_ref()
        .vars
        .iter()
        .map(|(name, spec)| (name.clone(), spec.initial_value()))
        .collect();
    // `init_task_variables` also reserves `result` with an empty value, and a stage's first
    // transition may read it (`design_consistency_maintenance.dispatch` decides a failed scan
    // before the exits that ignore it).
    task.task_variables.insert(
        crate::RESULT_VARIABLE.to_string(),
        VariableValue::String(String::new()),
    );
    let stage = task.stage.clone();
    if let Some(spec) =
        workflow.body_ref().stages.iter().find(|stage_spec| {
            Some(stage_spec.name.as_str()) == stage.as_ref().map(|key| key.as_str())
        })
    {
        task.stage_variables = spec
            .vars
            .iter()
            .map(|(name, var)| (name.clone(), var.initial_value()))
            .collect();
    }
    task
}

/// A `code_summary_group` child of `design_consistency_maintenance` in `state`.
///
/// Only a round pinned to an older definition has these children: the current `dispatch`
/// declares no `create_child`, and `task_spawn_children` rejects `code_summary_group` because
/// it is in `DISABLED_WORKFLOWS`. Every test that builds one pins its round to that shape.
fn group(task_id: Uuid, state: TaskState, result: &str) -> ChildState {
    ChildState {
        task_id,
        workflow: WorkflowId::new("code_summary_group"),
        state,
        result: Some(TaskResult::new(result)),
    }
}

#[test]
fn a_pinned_round_that_already_spawned_its_groups_still_advances() {
    // A round pinned to an older definition, i.e. one that already carries the
    // `code_summary_group` children that version spawned.
    //
    // `dispatch:groups_created` is sent *after* the children were spawned, and the comment
    // before it can fail; the round then has its group children but never recorded a reason to
    // leave `dispatch`, so nothing but a second scan (which spawned a second batch of the same
    // groups) moved it. A round with groups still in flight leaves `dispatch` without a second
    // scan: a retry re-enters the stage and enters `waiting` from the active children.
    let workflow = builtin("design_consistency_maintenance");
    let state = aggregate(
        with_vars(
            &workflow,
            task(
                "design_consistency_maintenance",
                TaskState::InProgress,
                Some("dispatch"),
            ),
        ),
        vec![],
        vec![],
        vec![group(Uuid::now_v7(), TaskState::Pending, "")],
    );

    let advanced = apply(&workflow, state, TaskEvent::Reevaluate, now()).unwrap();

    assert_eq!(advanced.task.stage.as_deref(), Some("waiting"));
}

#[test]
fn a_scanned_round_without_groups_reaches_the_structure_survey() {
    // `dispatch` used to exit only on `count_children('code_summary_group') > 0` while no
    // stage of the definition ever created such a child - and `code_summary_group` is in
    // `DISABLED_WORKFLOWS`, so the scanner could not spawn one either. The round could only
    // end as `no_changes` or `dispatch_failed`. The scanner's report is the exit now: with
    // group children the round waits for them, without any it goes straight to
    // `structure_survey` instead of parking in `waiting`, which has no role and no operation.
    let workflow = builtin("design_consistency_maintenance");
    let scanner = Uuid::now_v7();

    // Nothing leaves `dispatch` before the scanner reports.
    let fresh = aggregate(
        task("design_consistency_maintenance", TaskState::Pending, None),
        vec![],
        vec![],
        vec![],
    );
    let created = apply(&workflow, fresh, TaskEvent::Created, now()).unwrap();
    assert_eq!(created.task.stage.as_deref(), Some("dispatch"));

    let parent = with_vars(
        &workflow,
        task(
            "design_consistency_maintenance",
            TaskState::InProgress,
            Some("dispatch"),
        ),
    );
    let task_id = parent.id;
    let state = aggregate(
        parent,
        vec![actor(task_id, "scanner", scanner, true)],
        vec![],
        vec![],
    );
    let advanced = operation(&workflow, state, "groups_created", scanner);
    assert_eq!(advanced.task.stage.as_deref(), Some("structure_survey"));
    assert_eq!(advanced.task.state, TaskState::InProgress);
    assert!(advanced.task.result.is_none());
}

#[test]
fn a_scanned_pinned_round_with_groups_in_flight_waits_for_them() {
    // Only a round pinned to an older definition still has group children in flight when the
    // scan reports; a round created by this version never spawns one.
    let workflow = builtin("design_consistency_maintenance");
    let scanner = Uuid::now_v7();
    let parent = with_vars(
        &workflow,
        task(
            "design_consistency_maintenance",
            TaskState::InProgress,
            Some("dispatch"),
        ),
    );
    let task_id = parent.id;
    let child_id = Uuid::now_v7();
    let state = aggregate(
        parent,
        vec![actor(task_id, "scanner", scanner, true)],
        vec![],
        vec![group(child_id, TaskState::Pending, "")],
    );
    let advanced = operation(&workflow, state, "groups_created", scanner);
    assert_eq!(advanced.task.stage.as_deref(), Some("waiting"));
    assert_eq!(advanced.task.state, TaskState::InProgress);
}

#[test]
fn a_failed_scan_with_groups_in_flight_still_reaches_the_failure_stage() {
    // The round is pinned to an older definition; the current one never spawns group children.
    //
    // `dispatch:failed` writes `result = 'failed'` and then the transitions are evaluated, so
    // the failure exit has to come before the in-flight exit: with an active group child the
    // old order (`count_active_children('code_summary_group') > 0 → waiting` first) sent the
    // round to `waiting` instead, a stage whose transitions never read `result` and which is
    // only re-evaluated on a later `child.state_changed`. The groups then landed normally and
    // the round went through the survey, the reviews and the merge, where `cleanup:cleaned`
    // overwrote the failed scan with `result = 'completed'`. A failed scan now ends the round
    // in `dispatch_failed` (`retry_to: dispatch`), whose `retry` clears the result, whatever
    // the state of the group children.
    let workflow = builtin("design_consistency_maintenance");
    let scanner = Uuid::now_v7();
    let parent = with_vars(
        &workflow,
        task(
            "design_consistency_maintenance",
            TaskState::InProgress,
            Some("dispatch"),
        ),
    );
    let task_id = parent.id;
    let state = aggregate(
        parent,
        vec![actor(task_id, "scanner", scanner, true)],
        vec![],
        vec![group(Uuid::now_v7(), TaskState::Pending, "")],
    );
    let failed = operation(&workflow, state, "failed", scanner);
    assert_eq!(failed.task.stage.as_deref(), Some("dispatch_failed"));
    assert_eq!(failed.task.state, TaskState::Failed);
    assert_eq!(
        failed.task.task_variables.get(crate::RESULT_VARIABLE),
        Some(&VariableValue::String("failed".to_string()))
    );
}

#[test]
fn a_scanned_pinned_round_whose_groups_already_finished_reaches_the_structure_survey() {
    // The round is pinned to an older definition; the current one never spawns group children.
    //
    // A group that already finished is no reason to wait. Base `dispatch` moved every round
    // with a group child to `waiting` (`count_children('code_summary_group') > 0`, whatever the
    // state of those children), and `waiting` is only re-evaluated on a later
    // `child.state_changed`: a batch that had already completed never sends one, so the round
    // parked in a stage with no role and no operation. Only a group still in flight is a reason
    // to wait now, and the scan decides a finished batch on the spot.
    let workflow = builtin("design_consistency_maintenance");
    let scanner = Uuid::now_v7();
    let parent = with_vars(
        &workflow,
        task(
            "design_consistency_maintenance",
            TaskState::InProgress,
            Some("dispatch"),
        ),
    );
    let task_id = parent.id;
    let state = aggregate(
        parent,
        vec![actor(task_id, "scanner", scanner, true)],
        vec![],
        vec![
            group(Uuid::now_v7(), TaskState::Completed, "merged"),
            group(Uuid::now_v7(), TaskState::Completed, "merged"),
        ],
    );
    let advanced = operation(&workflow, state, "groups_created", scanner);
    assert_eq!(advanced.task.stage.as_deref(), Some("structure_survey"));
    assert_eq!(advanced.task.state, TaskState::InProgress);
    assert!(advanced.task.result.is_none());
}

#[test]
fn a_scanned_pinned_round_whose_group_ended_badly_stops_in_its_failure_stage() {
    // The round is pinned to an older definition; the current one never spawns group children.
    //
    // The same shape from the other side: with every group finished, `dispatch` used to send
    // the round to `waiting` as well, where the failure exit was never evaluated because no
    // further `child.state_changed` arrives. The scan is the last event of the stage, so it
    // routes the bad endings itself - a failed or abandoned group is a round that cannot
    // report success, and it stops in `waiting_failed` (`retry_to: waiting`), where the
    // maintainer sees the round is retryable instead of a stage nobody can operate.
    let workflow = builtin("design_consistency_maintenance");
    let scanner = Uuid::now_v7();
    for ending in [
        (TaskState::Failed, "failed"),
        (TaskState::Completed, "abandoned"),
    ] {
        let parent = with_vars(
            &workflow,
            task(
                "design_consistency_maintenance",
                TaskState::InProgress,
                Some("dispatch"),
            ),
        );
        let task_id = parent.id;
        let state = aggregate(
            parent,
            vec![actor(task_id, "scanner", scanner, true)],
            vec![],
            vec![
                group(Uuid::now_v7(), TaskState::Completed, "merged"),
                group(Uuid::now_v7(), ending.0, ending.1),
            ],
        );
        let advanced = operation(&workflow, state, "groups_created", scanner);
        assert_eq!(
            advanced.task.stage.as_deref(),
            Some("waiting_failed"),
            "{ending:?} should stop the round in its failure stage"
        );
        assert_eq!(advanced.task.state, TaskState::Failed);
        // `waiting`'s own failure exit writes the result the round reports; the scan takes the
        // same exit, so the failed batch is recorded and `retry` clears it (`result` is only
        // projected onto the task when a round reaches `ended`).
        assert_eq!(
            advanced.task.task_variables.get(crate::RESULT_VARIABLE),
            Some(&VariableValue::String("failed".to_string()))
        );
    }
}

#[test]
fn a_no_changes_pinned_round_whose_group_was_abandoned_stops_in_its_failure_stage() {
    // The round is pinned to an older definition; the current one never spawns group children.
    //
    // Base `dispatch` had no failure guard: every round with a group child went to `waiting`,
    // whatever the state of that group, and `no_changes` only applied to rounds without any
    // group children. Now that `dispatch` decides a finished batch itself (only an in-flight
    // group is handed to `waiting`), the bad-ending check `waiting` used to receive has to
    // happen here, before both exits that report a finished round (`scanned` and `no_changes`).
    // The guard comes first, so a round whose group was abandoned stops in `waiting_failed`
    // (`retry_to: waiting`) instead of taking the entries below it: `no_changes and
    // count_children('code_summary_group') > 0 → structure_survey` (an abandoned group is
    // `completed`, so it is not active) would let the round go through the survey, the reviews
    // and the merge and report success, although that group's design never landed.
    let workflow = builtin("design_consistency_maintenance");
    let scanner = Uuid::now_v7();
    let parent = with_vars(
        &workflow,
        task(
            "design_consistency_maintenance",
            TaskState::InProgress,
            Some("dispatch"),
        ),
    );
    let task_id = parent.id;
    let state = aggregate(
        parent,
        vec![actor(task_id, "scanner", scanner, true)],
        vec![],
        vec![group(Uuid::now_v7(), TaskState::Completed, "abandoned")],
    );
    let advanced = operation(&workflow, state, "no_changes", scanner);
    assert_eq!(advanced.task.stage.as_deref(), Some("waiting_failed"));
    assert_eq!(advanced.task.state, TaskState::Failed);
    assert_eq!(
        advanced.task.task_variables.get(crate::RESULT_VARIABLE),
        Some(&VariableValue::String("failed".to_string()))
    );
}

#[test]
fn a_no_changes_pinned_round_whose_group_failed_stops_in_its_failure_stage() {
    // The round is pinned to an older definition; the current one never spawns group children.
    //
    // The same hole from the other side: a `failed` group is not an active child either, so
    // without the guard the round would take `no_changes and count_children(...) > 0 →
    // structure_survey` and go through the survey, the reviews and the merge; only the
    // completion gate at the very end would refuse it, because a `failed` child is not
    // terminal - a full trip through the round for a batch that cannot succeed. The guard
    // decides before that entry, so the round stops where the failed group can be retried.
    let workflow = builtin("design_consistency_maintenance");
    let scanner = Uuid::now_v7();
    let parent = with_vars(
        &workflow,
        task(
            "design_consistency_maintenance",
            TaskState::InProgress,
            Some("dispatch"),
        ),
    );
    let task_id = parent.id;
    let state = aggregate(
        parent,
        vec![actor(task_id, "scanner", scanner, true)],
        vec![],
        vec![group(Uuid::now_v7(), TaskState::Failed, "failed")],
    );
    let advanced = operation(&workflow, state, "no_changes", scanner);
    assert_eq!(advanced.task.stage.as_deref(), Some("waiting_failed"));
    assert_eq!(advanced.task.state, TaskState::Failed);
}

#[test]
fn a_no_changes_pinned_round_with_clean_groups_reaches_the_structure_survey() {
    // The round is pinned to an older definition; the current one never spawns group children.
    //
    // A round whose groups all merged is not a round with nothing to do: the groups merge into
    // the integration branch, and the integration branch only reaches the design-space branch
    // through `integration_review` -> `human_review` -> `merge`. Letting the scan end the round
    // as `no_changes` would drop that branch for good, so a round with group children continues
    // to the structure survey whatever the scanner reports - `no_changes` only ends a round
    // that never had groups (the shape of every round created by this version).
    let workflow = builtin("design_consistency_maintenance");
    let scanner = Uuid::now_v7();
    let parent = with_vars(
        &workflow,
        task(
            "design_consistency_maintenance",
            TaskState::InProgress,
            Some("dispatch"),
        ),
    );
    let task_id = parent.id;
    let state = aggregate(
        parent,
        vec![actor(task_id, "scanner", scanner, true)],
        vec![],
        vec![
            group(Uuid::now_v7(), TaskState::Completed, "merged"),
            group(Uuid::now_v7(), TaskState::Completed, "merged"),
        ],
    );
    let advanced = operation(&workflow, state, "no_changes", scanner);
    assert_eq!(advanced.task.stage.as_deref(), Some("structure_survey"));
    assert_eq!(advanced.task.state, TaskState::InProgress);
    assert!(advanced.task.result.is_none());
}

fn group_reported(
    workflow: &dyn TaskWorkflow,
    state: TaskAggregate,
    child_id: Uuid,
    child_state: TaskState,
    result: &str,
) -> TaskMutation {
    apply(
        workflow,
        state,
        TaskEvent::ChildStateChanged {
            child_id,
            child_workflow: WorkflowId::new("code_summary_group"),
            child_state,
            result: Some(TaskResult::new(result)),
        },
        now(),
    )
    .unwrap()
}

#[test]
fn code_summary_group_gives_up_after_two_resubmissions_of_the_same_content() {
    // `resubmitted` is the round that submitted a branch the review stages had already
    // reviewed: a rejection the summariser answers with "nothing to change" re-entered
    // `summary` with the same head, ran the whole LLM graph again, and came back with the
    // same content - for as long as the task existed, with the maintenance task above
    // waiting on it. Two rounds in a row land the group in `failed` instead, which is visible
    // and retryable (`retry_to: summary`); any round that submits new content resets the
    // count.
    let workflow = builtin("code_summary_group");
    let summarizer = Uuid::now_v7();
    let mut parent = with_vars(
        &workflow,
        task("code_summary_group", TaskState::InProgress, Some("summary")),
    );
    parent
        .task_variables
        .insert("resubmit_rounds".to_string(), VariableValue::Int(1));
    let task_id = parent.id;
    let state = aggregate(
        parent,
        vec![actor(task_id, "summarizer", summarizer, true)],
        vec![],
        vec![],
    );
    let mutation = operation(&workflow, state, "resubmitted", summarizer);
    assert_eq!(mutation.task.stage.as_deref(), Some("failed"));

    // The first resubmission still goes back to the reviews.
    let parent = with_vars(
        &workflow,
        task("code_summary_group", TaskState::InProgress, Some("summary")),
    );
    let task_id = parent.id;
    let state = aggregate(
        parent,
        vec![actor(task_id, "summarizer", summarizer, true)],
        vec![],
        vec![],
    );
    let mutation = operation(&workflow, state, "resubmitted", summarizer);
    assert_eq!(mutation.task.stage.as_deref(), Some("style_review"));
}

#[test]
fn design_consistency_maintenance_fails_when_a_group_is_abandoned() {
    // An abandoned group is `completed` with `result = 'abandoned'`: `count_children` counts
    // it as a finished group and `count_failed_children` does not see it, so the "all groups
    // finished" exit moved on to `structure_survey` and reported success for a group whose
    // design never landed. The event-time counter had the same hole from the other side: an
    // abandon that arrives while the parent is in another stage is dropped, because only the
    // current stage's event handler runs.
    let workflow = builtin("design_consistency_maintenance");
    let merged = Uuid::now_v7();
    let abandoned = Uuid::now_v7();
    let state = aggregate(
        with_vars(
            &workflow,
            task(
                "design_consistency_maintenance",
                TaskState::InProgress,
                Some("waiting"),
            ),
        ),
        vec![],
        vec![],
        vec![
            group(merged, TaskState::Completed, "merged"),
            group(abandoned, TaskState::Completed, "abandoned"),
        ],
    );
    let mutation = group_reported(
        &workflow,
        state,
        abandoned,
        TaskState::Completed,
        "abandoned",
    );
    // A group that never landed is not a round that ended: the round goes to its failure
    // stage instead of `ended`, so `retry` re-enters `waiting` after the group has been dealt
    // with and the remaining stages (integration, human review, cleanup) still run. Ending
    // the round here left the integration branch - and the groups behind the failed one -
    // with no stage left to collect them.
    // The round stops in a retryable failure stage, not in `ended`: its state is `Failed`
    // (so `retry` is offered) and the stage says where the retry re-enters.
    assert_eq!(mutation.task.stage.as_deref(), Some("waiting_failed"));
    assert_eq!(mutation.task.state, TaskState::Failed);
}

#[test]
fn a_round_stopped_by_a_failed_group_retries_back_into_waiting() {
    // The failure stage declares `retry_to: waiting`, so the round a failed group stopped is
    // not over: once the maintainer has retried the group (the documented recovery - it reuses
    // the same Task and the same merge request), retrying the round re-enters `waiting`, the
    // groups behind the failed one start, and the integration branch the round already
    // produced is still reviewed, merged and cleaned up by the stages after it.
    let workflow = builtin("design_consistency_maintenance");
    let failed = Uuid::now_v7();
    let state = aggregate(
        with_vars(
            &workflow,
            task(
                "design_consistency_maintenance",
                TaskState::InProgress,
                Some("waiting"),
            ),
        ),
        vec![],
        vec![],
        vec![group(failed, TaskState::Failed, "failed")],
    );
    let stopped = group_reported(&workflow, state, failed, TaskState::Failed, "failed");
    assert_eq!(stopped.task.stage.as_deref(), Some("waiting_failed"));

    // A round retried while its group is still `failed` is decided by `waiting` itself: the
    // retry re-enters the stage and evaluates its conditions there, so the round stops in
    // its failure stage again. Nothing else would ever evaluate `waiting`: it wakes on
    // `child.state_changed`, and the failure stage drops every event that could have woken
    // it - leaving the task `in_progress` in a stage with no role and no operation.
    let bounced = operation(
        &workflow,
        aggregate(
            stopped.task,
            stopped.actors,
            stopped.dependencies,
            vec![group(failed, TaskState::Failed, "failed")],
        ),
        crate::RETRY_OPERATION,
        Uuid::now_v7(),
    );
    assert_eq!(bounced.task.stage.as_deref(), Some("waiting_failed"));
    assert_eq!(bounced.task.state, TaskState::Failed);

    // The documented order is the other way round: the failed group is retried first, then
    // this round. Its group is `completed` by now, and the event that would have woken the
    // round was dropped in `waiting_failed`, so the re-entered `waiting` has to decide from
    // the group's current state on its own - it moves on to `structure_survey` without
    // another event ever arriving.
    let resumed = aggregate(
        bounced.task,
        bounced.actors,
        bounced.dependencies,
        vec![group(failed, TaskState::Completed, "merged")],
    );
    let retried = operation(&workflow, resumed, crate::RETRY_OPERATION, Uuid::now_v7());
    assert_eq!(retried.task.stage.as_deref(), Some("structure_survey"));
    assert_eq!(retried.task.state, TaskState::InProgress);
}

#[test]
fn retrying_a_stage_clears_the_result_of_the_failed_attempt() {
    // `dispatch` leaves for `dispatch_failed` on `result == 'failed'`, and the `failed`
    // operation writes that into the task variables. Keeping it across the retry sent the
    // re-entered `dispatch` straight back to `dispatch_failed` before the scanner could send
    // a single operation, which made `dispatch_failed.retry_to` worthless.
    let workflow = builtin("design_consistency_maintenance");
    let mut parent = with_vars(
        &workflow,
        task(
            "design_consistency_maintenance",
            TaskState::Failed,
            Some("dispatch_failed"),
        ),
    );
    parent.task_variables.insert(
        crate::RESULT_VARIABLE.to_string(),
        VariableValue::String("failed".to_string()),
    );
    let retried = operation(
        &workflow,
        aggregate(parent, vec![], vec![], vec![]),
        crate::RETRY_OPERATION,
        Uuid::now_v7(),
    );
    assert_eq!(retried.task.stage.as_deref(), Some("dispatch"));
    assert_eq!(retried.task.state, TaskState::InProgress);
}

#[test]
fn retrying_an_iteration_restores_its_blocked_round_budget() {
    // `verify` leaves for `failed` on `blocked_rounds >= 3`, and only `verify:ready` zeroes
    // that task-level counter. A retried round therefore inherited the budget it had already
    // spent: `retry` re-entered `dispatch`, and the first `verify:blocked` of the new attempt
    // (3 + 1) went straight back to `failed`, so the round `retry_to` bought ended after one
    // blocked round with the same symptom and no hint that the budget was gone.
    let workflow = builtin("test_iteration");
    let mut parent = with_vars(
        &workflow,
        task("test_iteration", TaskState::Failed, Some("failed")),
    );
    parent
        .task_variables
        .insert("blocked_rounds".to_string(), VariableValue::Int(3));
    let retried = operation(
        &workflow,
        aggregate(parent, vec![], vec![], vec![]),
        crate::RETRY_OPERATION,
        Uuid::now_v7(),
    );
    assert_eq!(retried.task.stage.as_deref(), Some("dispatch"));
    assert_eq!(retried.task.state, TaskState::InProgress);
    assert_eq!(
        retried.task.task_variables.get("blocked_rounds"),
        Some(&VariableValue::Int(0)),
        "the retried round must start with its whole budget, not the spent one"
    );
}

#[test]
fn retrying_a_group_restores_its_resubmit_budget() {
    // `summary` leaves for `failed` on `resubmit_rounds >= 2` and only `summary:submitted`
    // zeroes the counter, so a group that was retried after two unchanged resubmissions went
    // straight back to `failed` whenever the new round again had nothing new to submit -
    // `failed.retry_to` pointed at `summary`, but that round could never reach `style_review`.
    let workflow = builtin("code_summary_group");
    let summarizer = Uuid::now_v7();
    let mut parent = with_vars(
        &workflow,
        task("code_summary_group", TaskState::Failed, Some("failed")),
    );
    parent
        .task_variables
        .insert("resubmit_rounds".to_string(), VariableValue::Int(2));
    let retried = operation(
        &workflow,
        aggregate(
            parent,
            vec![actor(Uuid::now_v7(), "summarizer", summarizer, true)],
            vec![],
            vec![],
        ),
        crate::RETRY_OPERATION,
        Uuid::now_v7(),
    );
    assert_eq!(retried.task.stage.as_deref(), Some("summary"));
    assert_eq!(
        retried.task.task_variables.get("resubmit_rounds"),
        Some(&VariableValue::Int(0))
    );

    // The retried round is still allowed to be a round without new content: it is
    // resubmitted (counter back to 1) and continues to the style review instead of ending in
    // the failure stage it was just retried out of.
    let resubmitted = operation(&workflow, aggregate_of(retried), "resubmitted", summarizer);
    assert_eq!(resubmitted.task.stage.as_deref(), Some("style_review"));
    assert_eq!(resubmitted.task.state, TaskState::InProgress);
}

#[test]
fn validator_rejects_reset_on_retry_on_a_stage_variable() {
    let body: WorkflowBody = serde_json::from_str(
        r#"{
            "schema_version": 1,
            "roles": [],
            "initial_stage": "work",
            "stages": [{
                "name": "work",
                "vars": {"attempts": {"type": "int", "display_name": "尝试次数", "reset_on_retry": true}},
                "transitions": []
            }]
        }"#,
    )
    .unwrap();
    let validation = validate(&body, &|_| true);
    assert!(
        validation
            .errors
            .iter()
            .any(|issue| issue.code == "reset_on_retry_on_stage_variable"),
        "{:?}",
        validation.errors
    );
}

#[test]
fn retrying_a_platform_failure_resumes_a_clean_stage_and_evaluates_it() {
    // A platform `failed` keeps the stage, so `retry` has no stage to re-enter: it only set
    // the state back to `in_progress`. Two things were therefore missing for exactly the
    // stages that fail this way. The stage variables were still the failed attempt's
    // (`outcome`, `blocked`, the round's own counters), so the first trigger of the new round
    // judged from residue; and nothing evaluated the stage again, so a stage whose exit was
    // already decidable from the state the task resumed with - the group retried in the
    // meantime is `completed`, `count_active_children(...) == 0` - had no operation to send
    // and no event to wait for: the events that would have woken it were dropped while the
    // task sat `failed`. The re-entered branch does both, so this branch does too.
    let body: WorkflowBody = serde_json::from_str(
        r#"{
            "schema_version": 1,
            "roles": [],
            "initial_stage": "verify",
            "stages": [
                {
                    "name": "verify",
                    "vars": {"outcome": {"type": "string", "display_name": "Outcome"}},
                    "transitions": [{"on": "count_active_children('group') == 0", "to": "work"}]
                },
                {"name": "work"}
            ]
        }"#,
    )
    .unwrap();
    let workflow = DefinitionWorkflow::new("custom", body);
    let failed_attempt = || {
        let mut parent = with_vars(&workflow, task("custom", TaskState::Failed, Some("verify")));
        parent.stage_variables.insert(
            "outcome".to_string(),
            VariableValue::String("blocked".to_string()),
        );
        parent
    };

    // The group finished while the task was `failed`: the retried round has nothing left to
    // wait for and moves on from the stage it resumed in.
    let resumed = operation(
        &workflow,
        aggregate(failed_attempt(), vec![], vec![], vec![]),
        crate::RETRY_OPERATION,
        Uuid::now_v7(),
    );
    assert_eq!(resumed.task.state, TaskState::InProgress);
    assert_eq!(resumed.task.stage.as_deref(), Some("work"));

    // A group still running keeps the stage - but the failed attempt's `outcome` must not be
    // there to be read by the first trigger of the new round.
    let retried = operation(
        &workflow,
        aggregate(
            failed_attempt(),
            vec![],
            vec![],
            vec![ChildState {
                task_id: Uuid::now_v7(),
                workflow: WorkflowId::new("group"),
                state: TaskState::InProgress,
                result: None,
            }],
        ),
        crate::RETRY_OPERATION,
        Uuid::now_v7(),
    );
    assert_eq!(retried.task.stage.as_deref(), Some("verify"));
    assert_eq!(retried.task.state, TaskState::InProgress);
    assert_eq!(
        retried.task.stage_variables.get("outcome"),
        Some(&VariableValue::String(String::new())),
        "the retried round must not resume with the failed attempt's stage variables"
    );
}

#[test]
fn retrying_into_a_failure_stage_leaves_the_task_failed() {
    // `retry` used to set the task `in_progress` after `enter_stage` no matter what the entry
    // had decided. A failure stage is entered `Failed` (`enter_stage` sets it), so a `retry_to`
    // that points at one left the task `in_progress` in a stage with no role, no operation and
    // no transition and no event that could wake it: `retry` then answered "only a failed task
    // can be retried", `authorize_operation` had no stage operation to allow, and the only exit
    // was `abandon` - while the `notify_parent(Failed)` the entry had already written said the
    // opposite of the state. Publishing such a `retry_to` is now refused, but a definition
    // published earlier can still be pinned, so the answer the entry gave has to be kept.
    let body: WorkflowBody = serde_json::from_str(
        r#"{
            "schema_version": 1,
            "roles": [],
            "initial_stage": "work",
            "stages": [
                {"name": "work", "retry_to": "failed"},
                {"name": "failed", "retry_to": "work"}
            ]
        }"#,
    )
    .unwrap();
    let workflow = DefinitionWorkflow::new("custom", body);
    let failed_once = operation(
        &workflow,
        aggregate(
            task("custom", TaskState::Failed, Some("work")),
            vec![],
            vec![],
            vec![],
        ),
        crate::RETRY_OPERATION,
        Uuid::now_v7(),
    );
    assert_eq!(failed_once.task.stage.as_deref(), Some("failed"));
    assert_eq!(failed_once.task.state, TaskState::Failed);

    // The task is still `failed`, so the decision the maintainer has to make (`retry` after
    // the cause is gone, or `abandon`) is still available: the first retry did not consume it.
    let second = operation(
        &workflow,
        aggregate_of(failed_once),
        crate::RETRY_OPERATION,
        Uuid::now_v7(),
    );
    assert_eq!(second.task.stage.as_deref(), Some("work"));
    assert_eq!(second.task.state, TaskState::Failed);
}

#[test]
fn validator_rejects_a_retry_into_a_failure_stage() {
    // Nothing is gained by publishing this: the retried round would be parked in a stage that
    // offers nothing, with the task `Failed` instead of continuing where it failed. Both the
    // `retry_to: failed` and the self-referential `failed.retry_to: failed` shape are refused.
    let body: WorkflowBody = serde_json::from_str(
        r#"{
            "schema_version": 1,
            "roles": [],
            "initial_stage": "work",
            "stages": [
                {"name": "work", "retry_to": "failed"},
                {"name": "failed", "retry_to": "failed"}
            ]
        }"#,
    )
    .unwrap();
    let validation = validate(&body, &|_| true);
    let paths: Vec<&str> = validation
        .errors
        .iter()
        .filter(|issue| issue.code == "retry_to_failure_stage")
        .map(|issue| issue.path.as_str())
        .collect();
    assert_eq!(paths, vec!["stages[0].retry_to", "stages[1].retry_to"]);
}

#[test]
fn validator_rejects_a_retry_into_a_stage_whose_entry_fails() {
    // The two spellings of "this entry is the failure" are the same outcome for the task:
    // `enter_stage` sets `Failed` for a failure stage and runs `created`, whose
    // `{"set_state": "failed"}` does the same. Judging only the first shape let the second
    // one publish with a `retry_to`, and the retry was then swallowed by the entry: the task
    // stayed `Failed` in a stage the maintainer had just asked it to leave, so the first
    // retry looked like it did nothing. The check asks the runtime's question.
    let body: WorkflowBody = serde_json::from_str(
        r#"{
            "schema_version": 1,
            "roles": [{"name": "worker", "kind": "agent", "assignment": "worker"}],
            "initial_stage": "work",
            "stages": [
                {"name": "work", "retry_to": "again"},
                {
                    "name": "again",
                    "active_roles": ["worker"],
                    "operations": [{
                        "name": "go",
                        "display_name": "继续",
                        "description": "继续上一轮",
                        "roles": ["worker"]
                    }],
                    "created": [{"set_state": "failed"}]
                }
            ]
        }"#,
    )
    .unwrap();
    let validation = validate(&body, &|_| true);
    let paths: Vec<&str> = validation
        .errors
        .iter()
        .filter(|issue| issue.code == "retry_to_failure_stage")
        .map(|issue| issue.path.as_str())
        .collect();
    assert_eq!(paths, vec!["stages[0].retry_to"], "{:?}", validation.errors);
}

#[test]
fn validator_counts_retry_and_reject_targets_as_reachable() {
    // A stage is entered from three places and the definition declares all three: a
    // transition's `to`, a stage's `reject_to` and a stage's `retry_to` (`runtime` calls
    // `enter_stage` for the last two as well). Counting only `transitions[].to` reported the
    // rework stages a failure exit sends the task back to as `unreachable_stage`, and the
    // publish warnings are the only feedback an author gets about a stage being wired up.
    let body: WorkflowBody = serde_json::from_str(
        r#"{
            "schema_version": 1,
            "roles": [],
            "initial_stage": "work",
            "stages": [
                {
                    "name": "work",
                    "reject_to": "rejected",
                    "transitions": [{"on": "false", "to": "failed"}]
                },
                {"name": "failed", "retry_to": "rework"},
                {"name": "rework"},
                {"name": "rejected"},
                {"name": "orphan"}
            ]
        }"#,
    )
    .unwrap();
    let validation = validate(&body, &|_| true);
    let unreachable: Vec<&str> = validation
        .warnings
        .iter()
        .filter(|issue| issue.code == "unreachable_stage")
        .map(|issue| issue.message.as_str())
        .collect();
    assert_eq!(
        unreachable,
        vec!["stage \"orphan\" is not reachable from initial_stage"],
        "{:?}",
        validation.warnings
    );
}

#[test]
fn a_failed_result_still_refuses_a_child_that_is_still_running() {
    // A failing result exempts the child that *already failed* - the exit happens because of
    // it - but not the children that are still on their way: a `pending` child is a group
    // waiting for its dependency, and an `in_progress` one is an agent still working on the
    // same project. Completing the parent under it leaves that agent editing code and opening
    // merge requests for a task that is already `Completed`, which is exactly what `abandon`
    // refuses.
    let workflow = builtin("project");
    let running = Uuid::now_v7();
    let state = aggregate(
        task("project", TaskState::InProgress, Some("goal")),
        vec![],
        vec![],
        vec![
            ChildState {
                task_id: Uuid::now_v7(),
                workflow: WorkflowId::new("goal_clarification"),
                state: TaskState::Failed,
                result: None,
            },
            ChildState {
                task_id: running,
                workflow: WorkflowId::new("goal_clarification"),
                state: TaskState::InProgress,
                result: None,
            },
        ],
    );
    let error = apply(
        &workflow,
        state,
        TaskEvent::ChildStateChanged {
            child_id: Uuid::now_v7(),
            child_workflow: WorkflowId::new("goal_clarification"),
            child_state: TaskState::Failed,
            result: Some(TaskResult::new("failed")),
        },
        now(),
    )
    .unwrap_err();
    assert_eq!(error, TaskError::ChildrenNotCompleted);
}

#[test]
fn design_consistency_maintenance_fails_on_a_failed_group_before_later_groups_start() {
    // Groups are created with `sequential: true`, so the groups behind a failed one stay
    // `pending`: their dependency is not terminal and never becomes terminal on its own.
    // Waiting for `count_active_children(...) == 0` therefore never held for a failure in the
    // middle of the run - and with every group already reported, no further event arrived to
    // re-evaluate the stage, so the round sat in `waiting` for ever.
    let workflow = builtin("design_consistency_maintenance");
    let failed = Uuid::now_v7();
    let state = aggregate(
        with_vars(
            &workflow,
            task(
                "design_consistency_maintenance",
                TaskState::InProgress,
                Some("waiting"),
            ),
        ),
        vec![],
        vec![],
        vec![
            group(failed, TaskState::Failed, "failed"),
            group(Uuid::now_v7(), TaskState::Pending, ""),
        ],
    );
    let mutation = group_reported(&workflow, state, failed, TaskState::Failed, "failed");
    // The round stops in the `waiting_failed` stage rather than `ended`: the group behind the
    // failed one is still `pending`, and a `Completed` parent has no operation left that
    // could retry it, abandon it or merge the integration branch the round already produced.
    // From here `retry` (after the group is retried) re-enters `waiting` and the round
    // finishes the same run.
    // The round stops in a retryable failure stage, not in `ended`: its state is `Failed`
    // (so `retry` is offered) and the stage says where the retry re-enters.
    assert_eq!(mutation.task.stage.as_deref(), Some("waiting_failed"));
    assert_eq!(mutation.task.state, TaskState::Failed);
}

#[test]
fn disabled_workflows_stay_resolvable_but_are_marked_disabled() {
    let ids = builtin_workflows()
        .iter()
        .map(|workflow| workflow.id().to_string())
        .collect::<Vec<_>>();
    for id in DISABLED_WORKFLOWS {
        assert!(
            ids.contains(&id.to_string()),
            "{id} is still in the catalog"
        );
        assert!(is_disabled_workflow(id));
    }
    assert!(!is_disabled_workflow("design_baseline"));
}

#[test]
fn maintenance_development_starts_in_running() {
    let workflow = builtin("maintenance_development");
    let task = task("maintenance_development", TaskState::Pending, None);
    let task_id = task.id;
    let state = aggregate(task, vec![], vec![], vec![]);
    let created = apply(&workflow, state, TaskEvent::Created, now()).unwrap();
    assert_eq!(created.task.stage.as_deref(), Some("running"));
    // A long-lived root stage enters `in_progress` when it is created, like the
    // other root workflows (`software_development`, `project`): it has no
    // operation that could start it, so leaving it `pending` would only make it
    // depend on the dispatcher's no-role `start` to become the task the project
    // page shows.
    assert_eq!(created.task.state, TaskState::InProgress);
    let _ = task_id;
}

#[test]
fn software_development_creates_direct_children() {
    let workflow = builtin("software_development");
    let parent = task("software_development", TaskState::Pending, None);
    let state = aggregate(parent, vec![], vec![], vec![]);
    let created = apply(&workflow, state, TaskEvent::Created, now()).unwrap();
    assert_eq!(created.task.stage.as_deref(), Some("running"));
    assert_eq!(created.task.state, TaskState::InProgress);
    assert_eq!(created.issues.len(), 1);
    let children = created
        .children
        .iter()
        .map(|child| child.task.workflow.as_str())
        .collect::<Vec<_>>();
    for workflow in [
        "goal_clarification",
        "requirements_iteration",
        "interaction_design_iteration",
        "visual_design_iteration",
        "architecture_design_iteration",
        "detailed_design_iteration",
        "development_iteration",
        "test_iteration",
        "triage",
    ] {
        assert!(
            children.contains(&workflow),
            "missing direct child {workflow}: {children:?}"
        );
    }
}

#[test]
fn requirements_analysis_runs_format_content_style_and_merge_request() {
    let workflow = builtin("requirements_analysis");
    let task = task("requirements_analysis", TaskState::Pending, None);
    let task_id = task.id;
    let analyst = Uuid::now_v7();
    let definition_reviewer = Uuid::now_v7();
    let content_reviewer = Uuid::now_v7();
    let style_reviewer = Uuid::now_v7();
    let mr_creator = Uuid::now_v7();
    let state = aggregate(
        task,
        vec![
            actor(task_id, "analyst", analyst, false),
            actor(task_id, "definition_reviewer", definition_reviewer, false),
            actor(task_id, "content_reviewer", content_reviewer, false),
            actor(task_id, "style_reviewer", style_reviewer, false),
            actor(task_id, "merge_request_creator", mr_creator, false),
        ],
        vec![],
        vec![],
    );
    let mut state = aggregate_of(apply(&workflow, state, TaskEvent::Created, now()).unwrap());

    state = aggregate_of(operation(&workflow, state, "completed", analyst));
    assert_eq!(state.task.stage.as_deref(), Some("definition_review"));
    state = aggregate_of(operation(&workflow, state, "rejected", definition_reviewer));
    assert_eq!(state.task.stage.as_deref(), Some("work"));
    state = aggregate_of(operation(&workflow, state, "started", analyst));
    assert_eq!(state.task.stage.as_deref(), Some("work"));

    state = aggregate_of(operation(&workflow, state, "completed", analyst));
    state = aggregate_of(operation(&workflow, state, "approved", definition_reviewer));
    assert_eq!(state.task.stage.as_deref(), Some("content_review"));
    state = aggregate_of(operation(&workflow, state, "rejected", content_reviewer));
    assert_eq!(state.task.stage.as_deref(), Some("work"));

    state = aggregate_of(operation(&workflow, state, "completed", analyst));
    state = aggregate_of(operation(&workflow, state, "approved", definition_reviewer));
    state = aggregate_of(operation(&workflow, state, "approved", content_reviewer));
    assert_eq!(state.task.stage.as_deref(), Some("style_review"));
    state = aggregate_of(operation(&workflow, state, "rejected", style_reviewer));
    assert_eq!(state.task.stage.as_deref(), Some("work"));

    state = aggregate_of(operation(&workflow, state, "completed", analyst));
    state = aggregate_of(operation(&workflow, state, "approved", definition_reviewer));
    state = aggregate_of(operation(&workflow, state, "approved", content_reviewer));
    state = aggregate_of(operation(&workflow, state, "approved", style_reviewer));
    assert_eq!(state.task.stage.as_deref(), Some("merge_request"));
    let completed = operation(&workflow, state, "created", mr_creator);
    assert_eq!(completed.task.state, TaskState::Completed);
    assert_eq!(
        completed.task.result.as_ref().map(TaskResult::as_str),
        Some("completed")
    );
}

#[test]
fn interaction_design_runs_quality_reviews_and_merge_request() {
    let workflow = builtin("interaction_design");
    let task = task("interaction_design", TaskState::Pending, None);
    let task_id = task.id;
    let worker = Uuid::now_v7();
    let l2 = Uuid::now_v7();
    let l3 = Uuid::now_v7();
    let l4 = Uuid::now_v7();
    let l5 = Uuid::now_v7();
    let finalizer = Uuid::now_v7();
    let mr_creator = Uuid::now_v7();
    let acceptor = Uuid::now_v7();
    let state = aggregate(
        task,
        vec![
            actor(task_id, "designer", worker, false),
            actor(task_id, "l2_reviewer", l2, false),
            actor(task_id, "l3_reviewer", l3, false),
            actor(task_id, "l4_reviewer", l4, false),
            actor(task_id, "l5_reviewer", l5, false),
            actor(task_id, "finalizer", finalizer, false),
            actor(task_id, "merge_request_creator", mr_creator, false),
            actor(task_id, "acceptor", acceptor, false),
        ],
        vec![],
        vec![],
    );
    let mut state = aggregate_of(apply(&workflow, state, TaskEvent::Created, now()).unwrap());

    state = aggregate_of(operation(&workflow, state, "completed", worker));
    assert_eq!(state.task.stage.as_deref(), Some("review_l2"));
    state = aggregate_of(operation(&workflow, state, "rejected", l2));
    assert_eq!(state.task.stage.as_deref(), Some("design"));
    state = aggregate_of(operation(&workflow, state, "started", worker));
    assert_eq!(state.task.stage.as_deref(), Some("design"));

    state = aggregate_of(operation(&workflow, state, "completed", worker));
    state = aggregate_of(operation(&workflow, state, "approved", l2));
    assert_eq!(state.task.stage.as_deref(), Some("review_l3"));
    state = aggregate_of(operation(&workflow, state, "rejected", l3));
    assert_eq!(state.task.stage.as_deref(), Some("design"));

    state = aggregate_of(operation(&workflow, state, "completed", worker));
    state = aggregate_of(operation(&workflow, state, "approved", l2));
    state = aggregate_of(operation(&workflow, state, "approved", l3));
    state = aggregate_of(operation(&workflow, state, "approved", l4));
    state = aggregate_of(operation(&workflow, state, "approved", l5));
    assert_eq!(state.task.stage.as_deref(), Some("merge_request"));
    state = aggregate_of(operation(&workflow, state, "created", mr_creator));
    assert_eq!(state.task.stage.as_deref(), Some("human_review"));
    state = aggregate_of(operation(&workflow, state, "merge", acceptor));
    assert_eq!(state.task.stage.as_deref(), Some("finalize"));
    let completed = operation(&workflow, state, "done", finalizer);
    assert_eq!(completed.task.state, TaskState::Completed);
    assert_eq!(
        completed.task.result.as_ref().map(TaskResult::as_str),
        Some("completed")
    );
}

#[test]
fn daily_check_runs_every_audit_in_parallel_then_synthesizes() {
    let workflow = builtin("daily_check");
    let daily = task("daily_check", TaskState::Pending, None);
    let task_id = daily.id;
    let synthesizer = Uuid::now_v7();
    let state = aggregate(
        daily,
        vec![actor(task_id, "synthesizer", synthesizer, true)],
        vec![],
        vec![],
    );
    let created = apply(&workflow, state, TaskEvent::Created, now()).unwrap();
    let mut workflows = created
        .children
        .iter()
        .map(|child| child.task.workflow.to_string())
        .collect::<Vec<_>>();
    workflows.sort();
    assert_eq!(
        workflows,
        vec![
            "code_audit",
            "design_audit",
            "requirements_audit",
            "test_audit",
        ]
    );

    let mut state = absorb(
        aggregate(
            task("daily_check", TaskState::Pending, Some("audits")),
            vec![actor(task_id, "synthesizer", synthesizer, true)],
            vec![],
            vec![],
        ),
        created,
    );
    let children = state
        .children
        .iter()
        .map(|child| (child.task_id, child.workflow.to_string()))
        .collect::<Vec<_>>();
    for (child_id, child_workflow) in children {
        let (next, mutation) =
            child_changed(&workflow, state, child_id, &child_workflow, "completed");
        state = absorb(next, mutation);
    }
    assert_eq!(state.task.stage.as_deref(), Some("synthesis"));

    let synthesized = operation(&workflow, state, "synthesis:synthesized", synthesizer);
    assert_eq!(synthesized.task.state, TaskState::Completed);
    assert_eq!(
        synthesized.task.result.as_ref().map(TaskResult::as_str),
        Some("completed")
    );
}

#[test]
fn daily_check_reports_a_failed_audit_through_synthesis() {
    // A failed audit used to park the round in `audits`: the only exit required
    // `count_failed_children(...) == 0`, and `Failed` is not a terminal state, so the guard
    // stayed false until a human retried or abandoned the child. The exit waits for active
    // audits only now, and the round ends *because* of the failed audit: `complete` exempts a
    // `failed` child when the result ends in failure (`FAILURE_RESULTS`), so `synthesis` can
    // report `result = 'failed'` with the child still in the failure state.
    let workflow = builtin("daily_check");
    let daily = task("daily_check", TaskState::Pending, None);
    let task_id = daily.id;
    let synthesizer = Uuid::now_v7();
    let state = aggregate(
        daily,
        vec![actor(task_id, "synthesizer", synthesizer, true)],
        vec![],
        vec![],
    );
    let created = apply(&workflow, state, TaskEvent::Created, now()).unwrap();
    let mut state = absorb(
        aggregate(
            task("daily_check", TaskState::Pending, Some("audits")),
            vec![actor(task_id, "synthesizer", synthesizer, true)],
            vec![],
            vec![],
        ),
        created,
    );
    let children = state
        .children
        .iter()
        .map(|child| (child.task_id, child.workflow.to_string()))
        .collect::<Vec<_>>();
    let (failed_id, failed_workflow) = children[0].clone();
    for (child_id, child_workflow) in &children[1..] {
        let (next, mutation) =
            child_changed(&workflow, state, *child_id, child_workflow, "completed");
        state = absorb(next, mutation);
    }
    if let Some(child) = state
        .children
        .iter_mut()
        .find(|child| child.task_id == failed_id)
    {
        child.state = TaskState::Failed;
    }
    let mutation = apply(
        &workflow,
        state.clone(),
        TaskEvent::ChildStateChanged {
            child_id: failed_id,
            child_workflow: WorkflowId::new(&failed_workflow),
            child_state: TaskState::Failed,
            result: None,
        },
        now(),
    )
    .unwrap();
    state = absorb(state, mutation);
    assert_eq!(
        state.task.stage.as_deref(),
        Some("synthesis"),
        "a failed audit must reach the stage that records the failure"
    );
    let synthesized = operation(&workflow, state, "synthesis:synthesized", synthesizer);
    assert_eq!(synthesized.task.state, TaskState::Completed);
    assert_eq!(
        synthesized.task.result.as_ref().map(TaskResult::as_str),
        Some("failed")
    );
}

#[test]
fn a_retried_audit_does_not_park_the_synthesized_round() {
    // `audits` lets a failed audit reach `synthesis` (`Failed` is neither terminal nor active),
    // and the platform offers `retry` exactly for a `Failed` child: a maintainer seeing the
    // failed audit in the round may use it before the round ends. The child is `in_progress`
    // then, and the completion gate refuses to end a parent under a running child, so an exit
    // that is the `synthesized` operation itself tried to complete in the same mutation the
    // operation ran and answered `ChildrenNotCompleted`: the whole mutation rolled back, the
    // stage stayed `synthesis` - an active synthesizer, but no event could move it again - and
    // its `child.state_changed` was dropped for want of a handler. `synthesis` declares that
    // handler now and its exit also requires the audits to be finished, so `synthesized` only
    // records the summary and the retried audit's ending moves the round.
    for (workflow_id, audits) in [
        (
            "daily_check",
            vec![
                "requirements_audit",
                "design_audit",
                "code_audit",
                "test_audit",
            ],
        ),
        (
            "feedback_cycle",
            vec![
                "requirements_audit",
                "design_audit",
                "code_audit",
                "test_audit",
                "product_audit",
            ],
        ),
    ] {
        let workflow = builtin(workflow_id);
        let synthesizer = Uuid::now_v7();
        let completed_id = Uuid::now_v7();
        let retried_id = Uuid::now_v7();
        let mut parent = with_vars(
            &workflow,
            task(workflow_id, TaskState::InProgress, Some("synthesis")),
        );
        // The `audits` stage recorded the failure before the maintainer retried the audit.
        parent
            .task_variables
            .insert("failed".to_string(), VariableValue::Int(1));
        let task_id = parent.id;
        let state = aggregate(
            parent,
            vec![actor(task_id, "synthesizer", synthesizer, true)],
            vec![],
            vec![
                ChildState {
                    task_id: completed_id,
                    workflow: WorkflowId::new(audits[0]),
                    state: TaskState::Completed,
                    result: Some(TaskResult::new("completed")),
                },
                ChildState {
                    task_id: retried_id,
                    workflow: WorkflowId::new(audits[1]),
                    state: TaskState::InProgress,
                    result: None,
                },
            ],
        );

        // The summary is done, but the retried audit is still running: the round records the
        // summary and waits instead of completing under a running child.
        let waiting = operation(
            &workflow,
            state.clone(),
            "synthesis:synthesized",
            synthesizer,
        );
        assert_eq!(
            waiting.task.stage.as_deref(),
            Some("synthesis"),
            "{workflow_id}"
        );
        assert_eq!(waiting.task.state, TaskState::InProgress, "{workflow_id}");
        assert!(waiting.task.result.is_none(), "{workflow_id}");
        assert_eq!(
            waiting.task.stage_variables.get("synthesized"),
            Some(&VariableValue::Bool(true)),
            "{workflow_id}"
        );

        // The audit ends: its state change moves the round, not another `synthesized`.
        let mut state = absorb(state, waiting);
        for child in &mut state.children {
            if child.task_id == retried_id {
                child.state = TaskState::Completed;
                child.result = Some(TaskResult::new("completed"));
            }
        }
        let ended = apply(
            &workflow,
            state,
            TaskEvent::ChildStateChanged {
                child_id: retried_id,
                child_workflow: WorkflowId::new(audits[1]),
                child_state: TaskState::Completed,
                result: Some(TaskResult::new("completed")),
            },
            now(),
        )
        .unwrap();
        assert_eq!(ended.task.state, TaskState::Completed, "{workflow_id}");
        assert_eq!(
            ended.task.result.as_deref(),
            Some("failed"),
            "{workflow_id}"
        );
    }
}

#[test]
fn a_failed_audit_is_left_for_the_maintainer_after_the_round() {
    // The `audits` exit lets a failed audit reach `synthesis` with the child still `Failed`
    // (`complete` exempts exactly that child because the result ends in failure), and nothing
    // in the definition disposes of it. `Failed` is not terminal, so the child stays in the
    // task list after the round is `Completed`; a later retry of it produces a
    // `child.state_changed` that the runtime drops on a completed task, and the trigger does
    // not look at the child either. This pins the documented contract: the maintainer has to
    // `abandon` the failed audit after the round.
    for (workflow_id, failed_workflow) in [
        ("daily_check", "requirements_audit"),
        ("feedback_cycle", "requirements_audit"),
    ] {
        let workflow = builtin(workflow_id);
        let synthesizer = Uuid::now_v7();
        let failed_id = Uuid::now_v7();
        let parent = with_vars(
            &workflow,
            task(workflow_id, TaskState::InProgress, Some("audits")),
        );
        let task_id = parent.id;
        let state = aggregate(
            parent,
            vec![actor(task_id, "synthesizer", synthesizer, false)],
            vec![],
            vec![ChildState {
                task_id: failed_id,
                workflow: WorkflowId::new(failed_workflow),
                state: TaskState::Failed,
                result: None,
            }],
        );
        let mutation = apply(
            &workflow,
            state.clone(),
            TaskEvent::ChildStateChanged {
                child_id: failed_id,
                child_workflow: WorkflowId::new(failed_workflow),
                child_state: TaskState::Failed,
                result: None,
            },
            now(),
        )
        .unwrap();
        assert_eq!(
            mutation.task.stage.as_deref(),
            Some("synthesis"),
            "{workflow_id}"
        );

        let in_synthesis = absorb(state, mutation);
        let ended = operation(
            &workflow,
            in_synthesis.clone(),
            "synthesis:synthesized",
            synthesizer,
        );
        assert_eq!(ended.task.state, TaskState::Completed, "{workflow_id}");
        assert_eq!(
            ended.task.result.as_deref(),
            Some("failed"),
            "{workflow_id}"
        );

        // The child that failed the round is still there, still `Failed`, and still the
        // maintainer's to abandon.
        let finished = absorb(in_synthesis, ended);
        let child = finished
            .children
            .iter()
            .find(|child| child.task_id == failed_id)
            .expect("the failed audit child is not dropped by the round");
        assert_eq!(child.state, TaskState::Failed, "{workflow_id}");
        assert_eq!(child.result, None, "{workflow_id}");

        // Retrying it now reports a state change nobody reads: the round is finished.
        let ignored = apply(
            &workflow,
            finished,
            TaskEvent::ChildStateChanged {
                child_id: failed_id,
                child_workflow: WorkflowId::new(failed_workflow),
                child_state: TaskState::Completed,
                result: Some(TaskResult::new("completed")),
            },
            now(),
        )
        .unwrap();
        assert_eq!(ignored.task.state, TaskState::Completed, "{workflow_id}");
        assert_eq!(
            ignored.task.result.as_deref(),
            Some("failed"),
            "{workflow_id}"
        );
        assert!(ignored.children.is_empty(), "{workflow_id}");
        assert!(ignored.events.is_empty(), "{workflow_id}");
    }
}

#[test]
fn a_lua_workflow_moves_with_enter_and_runs_lua_actions() {
    let source = r#"
        workflow lua_flow {
          initial work
          role worker agent custom

          var done: bool "Done"

          stage work {
            active worker

            operation reject "Reject" "Start the work" by worker {
              vars.done = true
            }

            action vars.done == true {
              enter("finish")
            }
          }

          stage finish {
            active worker

            operation complete "Complete" "Finish the task" by worker {
              vars.result = "completed"
              enter("ended")
            }
          }
        }
    "#;
    let parsed = parse_workflow(source).expect("parse lua workflow");
    let workflow = DefinitionWorkflow::new("lua_flow", parsed.body);
    let worker = Uuid::now_v7();
    let task = task("lua_flow", TaskState::Pending, None);
    let task_id = task.id;
    let state = aggregate(
        task,
        vec![actor(task_id, "worker", worker, true)],
        vec![],
        vec![],
    );

    let created = apply(&workflow, state, TaskEvent::Created, now()).expect("create task");
    assert_eq!(created.task.stage.as_deref(), Some("work"));

    let started = apply(
        &workflow,
        aggregate_of(created),
        TaskEvent::Operation {
            operation: OperationName::new("work:reject"),
            actor_id: worker,
        },
        now(),
    )
    .expect("send reject");
    assert_eq!(started.task.stage.as_deref(), Some("finish"));

    let completed = apply(
        &workflow,
        aggregate_of(started),
        TaskEvent::Operation {
            operation: OperationName::new("finish:complete"),
            actor_id: worker,
        },
        now(),
    )
    .expect("send complete");
    assert_eq!(completed.task.state, TaskState::Completed);
    assert_eq!(
        completed.task.result.as_ref().map(TaskResult::as_str),
        Some("completed")
    );
}

#[test]
fn a_wait_stage_runs_after_its_children_finish() {
    let source = r#"
        workflow wait_flow {
          initial dispatch
          role coordinator agent custom

          stage dispatch {
            active coordinator

            created {
              set_state in_progress
              create_child child_flow "Child work"
            }

            action true {
              enter("waiting")
            }
          }

          stage waiting {
            wait_for_children {
              if count_failed_children("child_flow") > 0 then
                enter("failed")
              else
                vars.result = "completed"
                enter("ended")
              end
            }
          }

          stage failed {
            wait_for_children {
              vars.result = "failed"
              enter("ended")
            }
          }
        }
    "#;
    let parsed = parse_workflow(source).expect("parse wait workflow");
    let validation = validate(&parsed.body, &|_| true);
    assert!(
        validation.is_valid(),
        "validation errors: {:?}",
        validation.errors
    );
    let workflow = DefinitionWorkflow::new("wait_flow", parsed.body);
    let coordinator = Uuid::now_v7();
    let task = task("wait_flow", TaskState::Pending, None);
    let task_id = task.id;
    let state = aggregate(
        task,
        vec![actor(task_id, "coordinator", coordinator, true)],
        vec![],
        vec![],
    );

    let created = apply(&workflow, state, TaskEvent::Created, now()).expect("create");
    assert_eq!(created.task.stage.as_deref(), Some("waiting"));
    assert_eq!(created.children.len(), 1);
    let child_id = created.children[0].task.id;

    let (_, completed) = child_changed(
        &workflow,
        aggregate_of(created),
        child_id,
        "child_flow",
        "completed",
    );
    assert_eq!(completed.task.state, TaskState::Completed);
    assert_eq!(
        completed.task.result.as_ref().map(TaskResult::as_str),
        Some("completed")
    );
}

#[test]
fn daily_check_fails_when_an_audit_is_abandoned() {
    let workflow = builtin("daily_check");
    let daily = task("daily_check", TaskState::Pending, None);
    let task_id = daily.id;
    let synthesizer = Uuid::now_v7();
    let state = aggregate(
        daily,
        vec![actor(task_id, "synthesizer", synthesizer, true)],
        vec![],
        vec![],
    );
    let created = apply(&workflow, state, TaskEvent::Created, now()).unwrap();
    let mut state = absorb(
        aggregate(
            task("daily_check", TaskState::Pending, Some("audits")),
            vec![actor(task_id, "synthesizer", synthesizer, true)],
            vec![],
            vec![],
        ),
        created,
    );
    let children = state
        .children
        .iter()
        .map(|child| (child.task_id, child.workflow.to_string()))
        .collect::<Vec<_>>();
    for (index, (child_id, child_workflow)) in children.into_iter().enumerate() {
        let result = if index == 0 { "abandoned" } else { "completed" };
        let (next, mutation) = child_changed(&workflow, state, child_id, &child_workflow, result);
        state = absorb(next, mutation);
    }
    assert_eq!(state.task.stage.as_deref(), Some("synthesis"));

    let synthesized = operation(&workflow, state, "synthesis:synthesized", synthesizer);
    assert_eq!(synthesized.task.state, TaskState::Completed);
    assert_eq!(
        synthesized.task.result.as_ref().map(TaskResult::as_str),
        Some("failed")
    );
}
