use super::definition::{
    CreatedEffect, OperationSpec, RESULT_VARIABLE, TitleContext, VarSpec, WorkflowBody,
    WorkflowStage,
};
use crate::script::VariableValue;
use crate::{
    ChildState, DependencyState, DomainEvent, DomainEventKind, OperationName, RoleKey, StageKey,
    TaskActorDAO, TaskChild, TaskDAO, TaskError, TaskMutation, TaskResult, TaskState, WorkflowId,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use time::OffsetDateTime;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoleKind {
    Human,
    Agent,
}

/// A role declared by a workflow definition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoleSpec {
    /// Local role name. Unique within one workflow.
    pub name: String,
    pub kind: RoleKind,
    /// For agent roles, the workflow whose agent implementation is required.
    /// For human roles, the human identity required by this role.
    pub assignment: String,
}

impl RoleSpec {
    pub fn new(name: impl Into<String>, kind: RoleKind, assignment: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            kind,
            assignment: assignment.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskEvent {
    Created,
    ActorBound {
        role: RoleKey,
        account_id: Uuid,
    },
    Operation {
        operation: OperationName,
        actor_id: Uuid,
    },
    TaskStateChanged {
        state: TaskState,
    },
    ChildCreated {
        child_id: Uuid,
        child_workflow: WorkflowId,
        child_title: String,
    },
    ChildStateChanged {
        child_id: Uuid,
        child_workflow: WorkflowId,
        child_state: TaskState,
        result: Option<TaskResult>,
    },
    DispatchRequested,
    /// Re-evaluate the current stage's transitions from persisted state. Used
    /// by the startup recovery pass; it runs no event action.
    Reevaluate,
}

impl TaskEvent {
    /// Decode a stored event payload into the workflow's trigger language.
    ///
    /// The payload schema is owned by [`crate::apply`] and the runtime; every
    /// consumer reads it through this function.
    pub fn from_domain(event: &DomainEvent) -> Result<Self, TaskError> {
        Self::from_parts(event.kind, &event.payload)
    }

    pub fn from_parts(kind: DomainEventKind, payload: &Value) -> Result<Self, TaskError> {
        let text = |key: &str| {
            payload
                .get(key)
                .and_then(Value::as_str)
                .ok_or_else(|| TaskError::Workflow(format!("{key} must be a string")))
        };
        let id = |key: &str| {
            text(key)?
                .parse::<Uuid>()
                .map_err(|error| TaskError::Workflow(format!("invalid {key}: {error}")))
        };
        let state = |key: &str| text(key)?.parse::<TaskState>().map_err(TaskError::Workflow);
        Ok(match kind {
            DomainEventKind::TaskCreated => Self::Created,
            DomainEventKind::OperationReceived => Self::Operation {
                operation: OperationName::new(text("operation")?),
                actor_id: id("actor_id")?,
            },
            DomainEventKind::ActorBound => Self::ActorBound {
                role: RoleKey::new(text("role")?),
                account_id: id("account_id")?,
            },
            DomainEventKind::TaskStateChanged => Self::TaskStateChanged {
                state: state("to")?,
            },
            DomainEventKind::ChildCreated => Self::ChildCreated {
                child_id: id("child_id")?,
                child_workflow: WorkflowId::new(text("workflow")?),
                child_title: text("title")?.to_string(),
            },
            DomainEventKind::ChildStateChanged => Self::ChildStateChanged {
                child_id: id("child_id")?,
                child_workflow: WorkflowId::new(text("child_workflow")?),
                child_state: state("child_state")?,
                result: payload
                    .get("result")
                    .and_then(Value::as_str)
                    .map(TaskResult::new),
            },
            DomainEventKind::DispatchRequested => Self::DispatchRequested,
            DomainEventKind::TaskReevaluated => Self::Reevaluate,
            other => {
                return Err(TaskError::Workflow(format!(
                    "{other:?} is not a task trigger event"
                )));
            }
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveActor {
    pub role: RoleKey,
    pub account_id: Uuid,
    pub work: Option<String>,
}

/// The workflow aggregate while one trigger is being applied.
///
/// It owns the task, actors and children so stage entry can update variables,
/// active actors and children coherently. The interpreter only mutates state
/// through these methods; child-count functions may read the caller's
/// transaction connection.
pub struct WorkflowContext<'a> {
    workflow: &'a dyn TaskWorkflow,
    task: TaskDAO,
    actors: Vec<TaskActorDAO>,
    dependencies: Vec<DependencyState>,
    /// Every child of this task: the ones storage already held, followed by the ones this
    /// mutation created (`create_child` appends).
    children: Vec<ChildState>,
    /// How many of `children` storage held when this mutation read them.
    ///
    /// The boundary is what tells a count which children the `tasks` table can answer for: the
    /// stored ones are the table's, the rest are this mutation's and are not in it yet.
    stored_children: usize,
    created_children: Vec<TaskChild>,
    created_issues: Vec<crate::TaskIssueCreate>,
    events: Vec<DomainEvent>,
    now: OffsetDateTime,
}

impl<'a> WorkflowContext<'a> {
    pub fn new(
        workflow: &'a dyn TaskWorkflow,
        task: TaskDAO,
        actors: Vec<TaskActorDAO>,
        dependencies: Vec<DependencyState>,
        children: Vec<ChildState>,
        now: OffsetDateTime,
    ) -> Self {
        let stored_children = children.len();
        Self {
            workflow,
            task,
            actors,
            dependencies,
            children,
            stored_children,
            created_children: Vec::new(),
            created_issues: Vec::new(),
            events: Vec::new(),
            now,
        }
    }

    pub fn workflow(&self) -> &'a dyn TaskWorkflow {
        self.workflow
    }

    pub fn task(&self) -> &TaskDAO {
        &self.task
    }

    pub fn actors(&self) -> &[TaskActorDAO] {
        &self.actors
    }

    pub fn dependencies(&self) -> &[DependencyState] {
        &self.dependencies
    }

    /// Every child of this task: the stored ones followed by the ones this mutation created.
    ///
    /// This is what the completion gate reads (a child in flight keeps the parent open, whether
    /// the table already holds it or not). A count is a different question: it takes the stored
    /// half from the table and only `created_children` from here (`script::child_count`).
    pub fn children(&self) -> &[ChildState] {
        &self.children
    }

    /// The children storage already held when this mutation read them.
    ///
    /// Their rows in the `tasks` table are newer than these states: the events this mutation
    /// applies are read after the children snapshot, so a child that changed state in between
    /// is counted here as it was before. A count that has a connection therefore asks the table
    /// for them and never falls back to this slice (see `script::child_count`).
    pub fn stored_children(&self) -> &[ChildState] {
        &self.children[..self.stored_children]
    }

    /// The children this mutation created; the `tasks` table does not hold them yet.
    pub fn created_children(&self) -> &[ChildState] {
        &self.children[self.stored_children..]
    }

    pub fn active_actors(&self, role: &str) -> BTreeSet<Uuid> {
        self.actors
            .iter()
            .filter(|actor| actor.active && actor.role_key.as_str() == role)
            .map(|actor| actor.account_id)
            .collect()
    }

    pub fn stage_variables(&self) -> &std::collections::BTreeMap<String, VariableValue> {
        &self.task.stage_variables
    }

    pub fn stage_variables_mut(
        &mut self,
    ) -> &mut std::collections::BTreeMap<String, VariableValue> {
        &mut self.task.stage_variables
    }

    pub fn task_variables(&self) -> &std::collections::BTreeMap<String, VariableValue> {
        &self.task.task_variables
    }

    pub fn task_variables_mut(&mut self) -> &mut std::collections::BTreeMap<String, VariableValue> {
        &mut self.task.task_variables
    }

    /// Initialize task variables from their declared initial values and the
    /// reserved `result` variable. Called once, when the task is created.
    pub fn init_task_variables(&mut self, vars: &std::collections::BTreeMap<String, VarSpec>) {
        self.task.task_variables = vars
            .iter()
            .map(|(name, spec)| (name.clone(), spec.initial_value()))
            .collect();
        self.task.task_variables.insert(
            RESULT_VARIABLE.to_string(),
            VariableValue::String(String::new()),
        );
    }

    /// `retry` starts a new round, so nothing that belonged to the attempt that failed may
    /// survive into it.
    ///
    /// The `result` of that attempt is not this task's answer any more: leaving it set made a
    /// retried stage whose exit conditions read it end again before it did anything
    /// (`design_consistency_maintenance.dispatch` leaves for `dispatch_failed` on
    /// `result == 'failed'`).
    ///
    /// Task variables declared `reset_on_retry` go back to their declared initial value.
    /// They are the per-round progress budgets a failure exit reads, and those exits only
    /// reset them on the success path (`verify:ready` zeroes `blocked_rounds`,
    /// `summary:submitted` zeroes `resubmit_rounds`), so a retried round used to inherit the
    /// budget it had already spent: `test_iteration`/`design_iteration`/
    /// `development_iteration` left `verify` for `failed` again on the first blocked round of
    /// the new attempt (`blocked_rounds` was still 3), and a retried `code_summary_group`
    /// that still had nothing new to submit went straight back to `failed` on
    /// `resubmit_rounds >= 2` without ever reaching `style_review`.
    pub fn begin_retried_round(&mut self) {
        self.task.task_variables.insert(
            RESULT_VARIABLE.to_string(),
            VariableValue::String(String::new()),
        );
        let workflow = self.workflow;
        let Some(body) = workflow.body() else {
            return;
        };
        let reset: Vec<(String, VariableValue)> = body
            .vars
            .iter()
            .filter(|(_, spec)| spec.reset_on_retry)
            .map(|(name, spec)| (name.clone(), spec.initial_value()))
            .collect();
        for (name, value) in reset {
            self.task.task_variables.insert(name, value);
        }
    }

    /// Rebuild the current stage's variables from their declared initial values, without
    /// entering the stage: no role activation, no `created`, no stage change.
    ///
    /// `enter_stage` does this as part of an entry paragraph, and `retry` needs the same clean
    /// slate on the branch that keeps its stage (a platform `failed` operation leaves the stage
    /// as it was, so nothing is re-entered). Stage variables are per-round state - `outcome`,
    /// `blocked`, the round's own counters - and the failed attempt's values used to survive
    /// into the retried round, so its first trigger could judge from the previous attempt's
    /// residue.
    pub fn reset_stage_variables(&mut self) {
        let Some(name) = self.task.stage.as_ref().map(|stage| stage.to_string()) else {
            return;
        };
        let workflow = self.workflow;
        let Some(stage) = workflow.stage(&name) else {
            return;
        };
        self.task.stage_variables = stage
            .vars
            .iter()
            .map(|(name, spec)| (name.clone(), spec.initial_value()))
            .collect();
    }

    /// Recompute the current stage's active actors without touching variables,
    /// `created` effects or transitions. Used for `ActorBound`.
    pub fn refresh_active_actors(&mut self) -> Result<(), TaskError> {
        let Some(name) = self.task.stage.as_ref().map(|stage| stage.to_string()) else {
            return Ok(());
        };
        let workflow = self.workflow;
        let Some(stage) = workflow.stage(&name) else {
            return Ok(());
        };
        let roles = stage.active_roles.clone();
        self.activate_roles(&roles)
    }

    pub fn set_state(&mut self, state: TaskState) -> Result<(), TaskError> {
        if state.is_terminal() {
            return Err(TaskError::InvalidEffect(
                "set_state cannot set completed; use a transition to ended".to_string(),
            ));
        }
        match (self.task.state, state) {
            (TaskState::Pending, TaskState::Pending)
            | (TaskState::InProgress, TaskState::InProgress)
            | (TaskState::Failed, TaskState::Failed) => return Ok(()),
            (TaskState::Pending, TaskState::InProgress) => {
                if !self
                    .dependencies
                    .iter()
                    .all(|dependency| dependency.state.is_terminal())
                {
                    return Err(TaskError::DependencyBlocked);
                }
                self.require_bound_roles()?;
            }
            (TaskState::Pending, TaskState::Failed)
            | (TaskState::InProgress, TaskState::Failed)
            | (TaskState::Failed, TaskState::InProgress) => {}
            _ => {
                return Err(TaskError::InvalidEffect(format!(
                    "cannot move from {:?} to {:?}",
                    self.task.state, state
                )));
            }
        }

        let from = self.task.state;
        self.task.state = state;
        self.task.updated_at = self.now;
        self.events.push(system_event(
            DomainEventKind::TaskStateChanged,
            self.task.id,
            self.now,
            json!({ "from": from, "to": state }),
        ));
        self.notify_parent(state, None);
        Ok(())
    }

    /// A task may enter `in_progress` only after every role has exactly one
    /// actor bound. Later-stage roles are bound before the task starts, so this
    /// check applies to the whole workflow, not just the initial stage.
    fn require_bound_roles(&self) -> Result<(), TaskError> {
        let mut unbound = Vec::new();
        for spec in self.workflow.roles() {
            let bound = self
                .actors
                .iter()
                .filter(|actor| actor.role_key.as_str() == spec.name)
                .count();
            if bound != 1 {
                unbound.push(spec.name.clone());
            }
        }
        if unbound.is_empty() {
            Ok(())
        } else {
            Err(TaskError::UnboundRoles(unbound.join(", ")))
        }
    }

    /// Enter a stage by name, running its entry semantics.
    ///
    /// It rebuilds stage variables from their initial values, reactivates the
    /// stage's roles and runs its `created` effects. Entering the current stage
    /// is a valid self-transition. Task variables are left untouched.
    pub async fn enter_stage(
        &mut self,
        name: &str,
        mut conn: Option<&mut sqlx::PgConnection>,
    ) -> Result<(), TaskError> {
        let workflow = self.workflow;
        let Some(stage) = workflow.stages().iter().find(|stage| stage.name == name) else {
            return Err(TaskError::UnknownStage(name.to_string()));
        };

        self.set_stage(name);
        self.task.updated_at = self.now;
        self.task.stage_variables = stage
            .vars
            .iter()
            .map(|(name, spec)| (name.clone(), spec.initial_value()))
            .collect();
        self.activate_roles(&stage.active_roles)?;

        // A stage that declares `retry_to` and offers nothing to do is the workflow's
        // failure stage: no role to activate, no operation to send. Entering it left the task
        // `in_progress` with an empty stage, so `retry` answered "only a failed task can be
        // retried" (its `retry_to` was unreachable), the platform-level `failed` operation
        // answered `Unauthorized` (no active actor), and `TaskDispatchState` still said
        // Running - a task stuck between failed and running, visible only as an empty stage.
        let failure_stage = stage.is_failure_stage();
        let created = stage.created.clone();
        for effect in created {
            match effect {
                CreatedEffect::SetState(state) => self.set_state(state)?,
                CreatedEffect::CreateChild(spec) => {
                    let context = TitleContext {
                        task_id: self.task.id,
                        task_title: &self.task.title,
                        stored_children: self.stored_children(),
                        created_children: self.created_children(),
                    };
                    let title = spec
                        .title
                        .render_async(&context, reborrow_conn(&mut conn))
                        .await?;
                    self.create_child(spec.workflow.as_str(), title);
                }
            }
        }
        if failure_stage && !self.task.state.is_terminal() && self.task.state != TaskState::Failed {
            self.set_state(TaskState::Failed)?;
        }
        Ok(())
    }

    fn set_stage(&mut self, name: &str) {
        let target = StageKey::new(name);
        if self.task.stage.as_ref() == Some(&target) {
            return;
        }
        let from = self.task.stage.replace(target.clone());
        self.events.push(system_event(
            DomainEventKind::TaskStageChanged,
            self.task.id,
            self.now,
            json!({ "from": from, "to": target }),
        ));
    }

    fn activate_roles(&mut self, roles: &[String]) -> Result<(), TaskError> {
        let previous: Vec<TaskActorDAO> = self.actors.clone();
        for actor in self.actors.iter_mut() {
            actor.active = false;
            actor.work = None;
        }
        for actor in self.actors.iter_mut() {
            if roles.iter().any(|role| role == actor.role_key.as_str()) {
                actor.active = true;
            }
        }

        for (before, after) in previous.iter().zip(self.actors.iter()) {
            if before.active == after.active && before.work == after.work {
                continue;
            }
            let kind = if after.active {
                DomainEventKind::ActorActivated
            } else {
                DomainEventKind::ActorDeactivated
            };
            self.events.push(system_event(
                kind,
                after.task_id,
                self.now,
                json!({
                    "role": after.role_key,
                    "account_id": after.account_id,
                    "work": after.work,
                }),
            ));
        }
        Ok(())
    }

    /// Complete the task through the virtual `ended` stage.
    pub fn complete_task(&mut self, result: Option<TaskResult>) -> Result<(), TaskError> {
        self.complete(result)
    }

    fn complete(&mut self, result: Option<TaskResult>) -> Result<(), TaskError> {
        // A dependency that stopped in `failed` is not terminal (it can be retried), so it
        // used to refuse *every* exit of this task: `start` and the stage operations answered
        // `DependencyBlocked`, `retry` is only offered to a `Failed` task, and `abandon` - the
        // one operation a human has on a task that is stuck - goes through this same gate.
        // The dependent was left with no usable operation at all, and a chain of sequential
        // children (a `failed` group, the groups behind it) stayed `pending` for ever.
        //
        // The exits below that end the task *because* of what its dependencies are - the
        // failing results and `abandoned` - are exempt here, the same way the child gate is:
        // the dependent reports the failure or is closed. It still cannot start on a
        // dependency that never delivered: `set_state(Pending -> InProgress)` keeps refusing
        // that, because working under a failed dependency is the one thing that must not
        // happen.
        let ends_because_of_what_is_not_there = result.as_ref().is_some_and(|result| {
            matches!(
                result.as_str(),
                "failed" | "infeasible" | "obsolete" | "abandoned"
            )
        });
        let dependency_finished = |dependency: &DependencyState| {
            dependency.state.is_terminal()
                || (ends_because_of_what_is_not_there && dependency.state == TaskState::Failed)
        };
        if !self.dependencies.iter().all(dependency_finished) {
            return Err(TaskError::DependencyBlocked);
        }
        // A task that ends as a failure ends *because* of what its children are: the stage
        // that delegated the work and found the child failed completes with
        // `result = 'failed'`, and `TaskState::Failed` is not terminal (it can be retried), so
        // requiring every child to be terminal made that exit impossible - the mutation rolled
        // back and the same failure event was replayed for as long as the task existed.
        // `abandoned` is the give-up exit (`docs/domain/state-machines.md`: `failed` ->
        // `abandon` completes the task with `abandoned`), and it is the only way to close a
        // task whose child is `Failed`.
        //
        // Both exemptions cover a child that *already failed*, and nothing else: a `Pending`
        // or `InProgress` child is work in flight, and completing the parent under it would
        // leave an agent editing code, opening merge requests or merging them under a task
        // that is already `Completed` (nothing cascades to the children). The exit is granted
        // because of the failure that already happened, not as a way out from under the
        // children that are still running - so the gate keeps refusing those, exactly like
        // the dependency gate above only exempts a dependency that is `failed`.
        let ends_because_of_a_failed_child = result.as_ref().is_some_and(|result| {
            matches!(
                result.as_str(),
                "failed" | "infeasible" | "obsolete" | "abandoned"
            )
        });
        let child_finished = |child: &ChildState| {
            child.state.is_terminal()
                || (ends_because_of_a_failed_child && child.state == TaskState::Failed)
        };
        if !self.children.iter().all(child_finished) {
            return Err(TaskError::ChildrenNotCompleted);
        }

        for actor in self.actors.iter_mut().filter(|actor| actor.active) {
            actor.active = false;
            actor.work = None;
            self.events.push(system_event(
                DomainEventKind::ActorDeactivated,
                self.task.id,
                self.now,
                json!({
                    "role": actor.role_key,
                    "account_id": actor.account_id,
                    "work": Value::Null,
                }),
            ));
        }

        self.task.state = TaskState::Completed;
        self.task.result = result.clone();
        self.task.completed_at = Some(self.now);
        // `set_state` and `enter_stage` bump this the same way: a task that is complete was
        // updated, and a view whose "last updated" stops before its completion contradicts
        // `completed_at`.
        self.task.updated_at = self.now;

        self.events.push(system_event(
            DomainEventKind::TaskCompleted,
            self.task.id,
            self.now,
            json!({ "result": self.task.result }),
        ));
        self.notify_parent(TaskState::Completed, result);
        Ok(())
    }

    fn create_child(&mut self, workflow: &str, title: String) -> Uuid {
        self.create_child_at(Uuid::now_v7(), workflow, title)
    }

    /// Create a child under the id the caller already named.
    ///
    /// A `create_issue` statement with a `task_workflow` creates its child where the statement
    /// runs, so the counts and titles after it in the same action see it; the id is decided there
    /// and adopted here, which is what makes the child the action counted and the child this
    /// mutation persists the same one.
    fn create_child_at(&mut self, id: Uuid, workflow: &str, title: String) -> Uuid {
        let child = TaskDAO {
            id,
            project_id: self.task.project_id,
            parent_id: Some(self.task.id),
            workflow: WorkflowId::new(workflow),
            // The adapter pins the child's published version before persisting.
            workflow_version: 0,
            title: title.clone(),
            description: String::new(),
            state: TaskState::Pending,
            stage: None,
            result: None,
            stage_variables: Default::default(),
            task_variables: Default::default(),
            input: serde_json::Value::Null,
            created_at: self.now,
            updated_at: self.now,
            completed_at: None,
        };

        self.events.push(system_event(
            DomainEventKind::TaskCreated,
            id,
            self.now,
            json!({
                "workflow": workflow,
                "title": title,
                "parent_id": self.task.id,
                "dependencies": [],
            }),
        ));
        self.events.push(system_event(
            DomainEventKind::ChildCreated,
            self.task.id,
            self.now,
            json!({
                "child_id": id,
                "workflow": workflow,
                "title": title,
            }),
        ));

        self.children.push(ChildState {
            task_id: id,
            workflow: WorkflowId::new(workflow),
            state: TaskState::Pending,
            result: None,
        });
        self.created_children.push(TaskChild {
            task: child,
            dependencies: Vec::new(),
        });
        id
    }

    /// Adopt the child a `create_issue` statement created while the action ran.
    ///
    /// The statement creates the child itself (`script::Statement::CreateIssue`), so the counts
    /// and titles after it in the same action already saw it; here the mutation takes it under the
    /// same id, which is what makes "the child a count saw" and "the child storage gets" one
    /// child rather than two.
    pub(crate) fn create_issue(
        &mut self,
        mut issue: crate::TaskIssueCreate,
    ) -> Result<(), TaskError> {
        let link_task_id = if let Some(task) = issue.task.take() {
            self.create_child_at(task.id, task.workflow.as_str(), task.title)
        } else {
            self.task.id
        };
        issue.link_task_id = Some(link_task_id);
        self.created_issues.push(issue);
        Ok(())
    }

    fn notify_parent(&mut self, state: TaskState, result: Option<TaskResult>) {
        let Some(parent_id) = self.task.parent_id else {
            return;
        };
        self.events.push(system_event(
            DomainEventKind::ChildStateChanged,
            parent_id,
            self.now,
            json!({
                "child_id": self.task.id,
                "child_workflow": self.task.workflow,
                "child_state": state,
                "result": result,
            }),
        ));
    }

    pub fn emit(&mut self, event: DomainEvent) {
        self.events.push(event);
    }

    pub(crate) fn into_mutation(self) -> TaskMutation {
        TaskMutation {
            task: self.task,
            actors: self.actors,
            dependencies: self.dependencies,
            children: self.created_children,
            issues: self.created_issues,
            events: self.events,
        }
    }
}

/// Lend a connection to one call without consuming the caller's option.
pub(crate) fn reborrow_conn<'a>(
    conn: &'a mut Option<&mut sqlx::PgConnection>,
) -> Option<&'a mut sqlx::PgConnection> {
    conn.as_mut().map(|conn| &mut **conn)
}

fn system_event(
    kind: DomainEventKind,
    aggregate_id: Uuid,
    now: OffsetDateTime,
    payload: Value,
) -> DomainEvent {
    DomainEvent {
        id: Uuid::now_v7(),
        kind,
        aggregate_id,
        actor: crate::Actor::System,
        payload,
        occurred_at: now,
    }
}

/// A workflow definition the runtime can execute.
///
/// Implementations should be deterministic; any I/O they perform must be
/// explicit and testable. The read-only methods default to the declarative body
/// when one is present; test doubles that only need custom effects can leave
/// [`Self::body`] as `None` and override [`Self::on_event`].
#[async_trait::async_trait]
pub trait TaskWorkflow: Send + Sync {
    fn id(&self) -> &str;

    fn body(&self) -> Option<&WorkflowBody> {
        None
    }

    fn roles(&self) -> &[RoleSpec] {
        self.body().map_or(&[], |body| body.roles.as_slice())
    }

    fn stages(&self) -> &[WorkflowStage] {
        self.body().map_or(&[], |body| body.stages.as_slice())
    }

    fn initial_stage(&self) -> Option<&str> {
        self.body().and_then(|body| body.initial_stage.as_deref())
    }

    fn stage(&self, name: &str) -> Option<&WorkflowStage> {
        self.stages().iter().find(|stage| stage.name == name)
    }

    fn operation<'b>(&'b self, stage: &str, name: &str) -> Option<&'b OperationSpec> {
        self.stage(stage).and_then(|stage| {
            stage
                .operations
                .iter()
                .find(|operation| operation.name == name)
        })
    }

    fn has_operation(&self, stage: &str, name: &str) -> bool {
        self.operation(stage, name).is_some()
    }

    fn operation_names(&self, stage: &str) -> Vec<OperationName> {
        self.stage(stage)
            .map(|stage| {
                stage
                    .operations
                    .iter()
                    .map(|operation| OperationName::new(operation.name.clone()))
                    .collect()
            })
            .unwrap_or_default()
    }

    async fn on_event(
        &self,
        ctx: &mut WorkflowContext<'_>,
        event: TaskEvent,
        conn: Option<&mut sqlx::PgConnection>,
    ) -> Result<(), TaskError>;
}
