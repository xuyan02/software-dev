use crate::task::definition::LUA_SCHEMA_VERSION;
use crate::{
    ABANDON_OPERATION, ACCEPT_OPERATION, ChildState, DependencyState, FAILED_OPERATION,
    OperationName, REJECT_OPERATION, RETRY_OPERATION, START_OPERATION, TaskActorDAO, TaskDAO,
    TaskError, TaskEvent, TaskMutation, TaskResult, TaskState, TaskWorkflow, WorkflowContext,
    reborrow_conn,
};
use time::OffsetDateTime;
use uuid::Uuid;

#[derive(Clone)]
pub struct TaskAggregate {
    pub task: TaskDAO,
    pub actors: Vec<TaskActorDAO>,
    pub dependencies: Vec<DependencyState>,
    pub children: Vec<ChildState>,
}

/// Apply one trigger event to a Task aggregate.
///
/// The caller persists the returned mutation, the child tasks it created and
/// the appended events in one transaction. `mutation.children` holds only the
/// children this event created; the aggregate's own children stay the caller's,
/// so a caller that keeps the aggregate across a batch of events appends them
/// (`TaskMutation::children`). `pool` is available to workflow
/// functions that need live database state. Pass the connection that holds the
/// caller's transaction so workflow queries observe uncommitted rows.
pub async fn apply(
    workflow: &dyn TaskWorkflow,
    aggregate: TaskAggregate,
    event: TaskEvent,
    mut conn: Option<&mut sqlx::PgConnection>,
    now: OffsetDateTime,
) -> Result<TaskMutation, TaskError> {
    let TaskAggregate {
        task,
        actors,
        dependencies,
        children,
    } = aggregate;

    // A trigger event that arrives after completion is a no-op. The command
    // path rejects direct commands on a completed task before reaching here.
    if task.state.is_terminal() {
        return Ok(unchanged(task, actors, dependencies));
    }

    // Operations may carry the stage they were issued for as `stage:operation`.
    // A task never accepts an operation for a different stage.
    let event = match event {
        TaskEvent::Operation {
            operation,
            actor_id,
        } => {
            let (stage, operation) = split_stage_operation(operation.as_str())?;
            if let Some(stage) = stage
                && task.stage.as_deref() != Some(stage)
            {
                return Ok(unchanged(task, actors, dependencies));
            }
            TaskEvent::Operation {
                operation: OperationName::new(operation),
                actor_id,
            }
        }
        event => event,
    };

    // Lua workflows own every stage operation, including names the old
    // platform reserved (`approve`, `reject`, `retry`). Only `start` remains a
    // task lifecycle command for them.
    let lua_workflow = workflow
        .body()
        .is_some_and(|body| body.schema_version == LUA_SCHEMA_VERSION);

    match &event {
        TaskEvent::Operation { operation, .. } if operation.as_str() == START_OPERATION => {
            // Platform-level start: no workflow operation, no role check. The
            // API restricts this operation to administrators.
            let mut ctx = WorkflowContext::new(workflow, task, actors, dependencies, children, now);
            ctx.set_state(TaskState::InProgress)?;
            return Ok(ctx.into_mutation());
        }
        TaskEvent::Operation { operation, .. }
            if !lua_workflow && operation.as_str() == ACCEPT_OPERATION =>
        {
            // Platform-level acceptance: requirements document project-layer
            // approval is the human acceptance, so close the linked
            // clarification task with result `approved` without requiring a
            // task-actor binding.
            let mut ctx = WorkflowContext::new(workflow, task, actors, dependencies, children, now);
            ctx.complete_task(Some(TaskResult::new("approved")))?;
            return Ok(ctx.into_mutation());
        }
        TaskEvent::Operation {
            operation,
            actor_id,
        } if !lua_workflow
            && operation.as_str() == FAILED_OPERATION
            && !declares_failed_operation(workflow, &task) =>
        {
            // Failure is a task state, not a workflow stage. The stage stays
            // unchanged so a retry resumes exactly where the work stopped.
            let allowed = actors
                .iter()
                .any(|actor| actor.account_id == *actor_id && actor.active);
            if !allowed {
                return Err(TaskError::Unauthorized(format!(
                    "actor {actor_id} is not an active actor for failure"
                )));
            }
            let mut ctx = WorkflowContext::new(workflow, task, actors, dependencies, children, now);
            ctx.set_state(TaskState::Failed)?;
            return Ok(ctx.into_mutation());
        }
        TaskEvent::Operation { operation, .. }
            if !lua_workflow && operation.as_str() == RETRY_OPERATION =>
        {
            // A retry is the answer to a failed task, and `retry_to` is what makes it mean
            // something: the stage the task goes back to. It used to work the other way round
            // - a failed task only had its state set back to `in_progress` (and kept the
            // stage it failed in, so `retry_to` was never read), while a *running* task was
            // moved straight into `retry_to`, throwing away the progress of the stage it was
            // in. `retry` is also offered to maintainers on a running task, so the second half
            // was reachable from the API.
            if task.state != TaskState::Failed {
                return Err(TaskError::InvalidOperation(
                    "only a failed task can be retried".to_string(),
                ));
            }
            let target = workflow
                .body()
                .and_then(|body| body.retry_target(task.stage.as_deref()))
                .map(str::to_owned);
            let mut ctx = WorkflowContext::new(workflow, task, actors, dependencies, children, now);
            // Nothing of the attempt that failed survives into the new round: the result it
            // wrote, and the task-level progress counters declared `reset_on_retry` that a
            // stage's failure exit reads. Both are decided here, before the stage is
            // re-entered, so the branch without a `retry_to` (a platform failure keeps its
            // stage) starts from the same clean round.
            ctx.begin_retried_round();
            let Some(target) = target else {
                // A platform `failed` keeps the stage, so nothing is re-entered here and
                // `enter_stage` does not run either of its two other jobs: the stage variables
                // are still the failed attempt's (`outcome`, `blocked`, the round's own
                // counters), and no transition is evaluated for the stage the task resumes in.
                // Both matter: the first trigger of the new round judged from the residue
                // (`verify` re-entered with `outcome == 'ready'` already on record), and a
                // stage whose exit is decidable from the state it resumes with - the group
                // that was retried in the meantime is `completed` while the task sat
                // `failed`, so `count_active_children(...) == 0` - had no operation to send
                // and no event to wait for, and every event that would have woken it was
                // dropped during the failure. The retried round therefore starts exactly like
                // the re-entered one, only without a stage change: fresh stage variables, and
                // one evaluation of the stage it resumed in.
                ctx.reset_stage_variables();
                ctx.set_state(TaskState::InProgress)?;
                workflow
                    .on_event(&mut ctx, TaskEvent::Reevaluate, reborrow_conn(&mut conn))
                    .await?;
                return Ok(ctx.into_mutation());
            };
            // Whether this entry is itself what failed the task is a property of the target
            // stage, asked before entering it: the task is already `Failed` here, so its state
            // afterwards cannot tell the two apart.
            let entry_fails = workflow
                .body()
                .and_then(|body| body.stage(&target))
                .is_some_and(|stage| stage.fails_on_entry());
            ctx.enter_stage(&target, reborrow_conn(&mut conn)).await?;
            // Entering the stage decides the state as well, and `retry` used to overwrite it
            // unconditionally. A `retry_to` that points at a failure stage then left the task
            // `in_progress` in a stage with no role, no operation, no transition and no event
            // that could wake it - `retry` answered "only a failed task can be retried" (the
            // state was no longer `Failed`), the only remaining exit was `abandon`, and the
            // `notify_parent(Failed)` the entry had already written said the opposite of the
            // state. Publishing such a `retry_to` is refused (`retry_to_failure_stage`), but a
            // definition published before that check can still be pinned by a task, so the
            // answer the entry gave is the one kept.
            if entry_fails {
                return Ok(ctx.into_mutation());
            }
            ctx.set_state(TaskState::InProgress)?;
            // Re-entering the stage is not enough on its own. A retried stage whose exit
            // conditions are already decidable from the state it re-enters with - the group
            // that was retried in the meantime is `completed`, or is still `failed`, and
            // `count_active_children(...)` answers from the child rows - has no operation a
            // role could send and no event to wait for: `waiting` wakes on
            // `child.state_changed`, and every event that would have woken it was dropped
            // while the task sat in its failure stage (`waiting_failed` declares no events at
            // all). Leaving it there parked the task `in_progress` in a stage that would never
            // be evaluated again. The state change back to `in_progress` is the trigger that
            // asks the workflow to evaluate the stage it just re-entered.
            workflow
                .on_event(&mut ctx, TaskEvent::Reevaluate, reborrow_conn(&mut conn))
                .await?;
            return Ok(ctx.into_mutation());
        }
        TaskEvent::Operation { operation, .. }
            if !lua_workflow && operation.as_str() == ABANDON_OPERATION =>
        {
            let mut ctx = WorkflowContext::new(workflow, task, actors, dependencies, children, now);
            ctx.complete_task(Some(TaskResult::new("abandoned")))?;
            return Ok(ctx.into_mutation());
        }
        TaskEvent::Operation { operation, .. }
            if !lua_workflow && operation.as_str() == REJECT_OPERATION =>
        {
            // Platform-level rejection from a human review: return to the
            // workflow's initial stage (the drafting stage). Annotations carry
            // the concrete revision feedback.
            // The definition owns stage navigation: the stage's `reject_to`, or the
            // workflow's initial stage. A body that declares neither (a definition pinned
            // before `initial_stage` became required) has no stage to return to, and saying
            // so beats entering a stage name the body never declared.
            let Some(target) = workflow
                .body()
                .and_then(|body| body.reject_target(task.stage.as_deref()))
            else {
                return Err(TaskError::Workflow(
                    "this workflow declares no stage to reject to".to_string(),
                ));
            };
            let target = target.to_string();
            let mut ctx = WorkflowContext::new(workflow, task, actors, dependencies, children, now);
            ctx.enter_stage(&target, reborrow_conn(&mut conn)).await?;
            return Ok(ctx.into_mutation());
        }
        TaskEvent::Operation {
            operation,
            actor_id,
        } => authorize_operation(workflow, &task, &actors, operation, *actor_id)?,
        TaskEvent::ActorBound { role, .. } => {
            if workflow
                .roles()
                .iter()
                .all(|spec| spec.name != role.as_str())
            {
                return Err(TaskError::UnknownRole(role.to_string()));
            }
        }
        _ => {}
    }

    let mut ctx = WorkflowContext::new(workflow, task, actors, dependencies, children, now);
    workflow.on_event(&mut ctx, event, conn).await?;
    Ok(ctx.into_mutation())
}

fn unchanged(
    task: TaskDAO,
    actors: Vec<TaskActorDAO>,
    dependencies: Vec<DependencyState>,
) -> TaskMutation {
    TaskMutation {
        task,
        actors,
        dependencies,
        children: Vec::new(),
        issues: Vec::new(),
        events: Vec::new(),
    }
}

/// Split `stage:operation` into the stage and operation name. Operations
/// without a stage keep working for platform commands such as `start`.
fn split_stage_operation(operation: &str) -> Result<(Option<&str>, &str), TaskError> {
    match operation.split_once(':') {
        Some((stage, name)) if !stage.is_empty() && !name.is_empty() && !name.contains(':') => {
            Ok((Some(stage), name))
        }
        Some(_) => Err(TaskError::InvalidOperation(operation.to_string())),
        None => Ok((None, operation)),
    }
}

fn declares_failed_operation(workflow: &dyn TaskWorkflow, task: &TaskDAO) -> bool {
    task.stage
        .as_ref()
        .is_some_and(|stage| workflow.has_operation(stage.as_str(), FAILED_OPERATION))
}

fn authorize_operation(
    workflow: &dyn TaskWorkflow,
    task: &TaskDAO,
    actors: &[TaskActorDAO],
    operation: &OperationName,
    actor_id: Uuid,
) -> Result<(), TaskError> {
    if task.state == TaskState::Failed {
        return Err(TaskError::InvalidOperation(
            "task is failed; retry or abandon it".to_string(),
        ));
    }
    let stage = task
        .stage
        .as_ref()
        .map(|stage| stage.as_str())
        .unwrap_or("");
    let Some(spec) = workflow.operation(stage, operation.as_str()) else {
        return Err(TaskError::InvalidOperation(operation.to_string()));
    };

    let allowed = actors.iter().any(|actor| {
        actor.account_id == actor_id
            && actor.active
            && spec
                .roles
                .iter()
                .any(|role| role == actor.role_key.as_str())
    });
    if allowed {
        Ok(())
    } else {
        Err(TaskError::Unauthorized(format!(
            "actor {actor_id} is not an active actor for operation {operation:?}"
        )))
    }
}
