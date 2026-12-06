use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use super::ast::{
    ENDED_STAGE, EventKind, LUA_SCHEMA_VERSION, RESULT_VARIABLE, WorkflowBody, WorkflowStage,
};
use super::lua::{self, LuaContext};
use crate::script::{
    CompiledAction, CompiledExpression, EventAccess, EventData, RuntimeContext, ScriptIssue,
    VariableValue, compile_action, compile_condition, eval_condition, run_action,
};
use crate::{TaskError, TaskEvent, TaskResult, TaskState, TaskWorkflow, WorkflowContext};
use uuid::Uuid;

/// Executes a declarative [`WorkflowBody`].
///
/// The interpreter is trusted code: a definition can only produce the effects
/// exposed by [`WorkflowContext`], never arbitrary I/O or state mutation.
///
/// The scripts are compiled once, when the workflow is built: a published version is
/// immutable and one `DefinitionWorkflow` serves every event of every task pinned to it
/// (the catalog keeps it for the version's lifetime), so compiling in
/// [`Self::new`] costs one compilation per script instead of one per event.
#[derive(Debug, Clone)]
pub struct DefinitionWorkflow {
    id: String,
    body: WorkflowBody,
    scripts: Arc<CompiledBody>,
}

impl DefinitionWorkflow {
    pub fn new(id: impl Into<String>, body: WorkflowBody) -> Self {
        let scripts = Arc::new(CompiledBody::new(&body));
        Self {
            id: id.into(),
            body,
            scripts,
        }
    }

    pub fn body_ref(&self) -> &WorkflowBody {
        &self.body
    }
}

/// Every script of a body, compiled against the stage it runs in.
///
/// The three groups are parallel to the AST's own lists (`WorkflowStage::events`,
/// `operations`, `transitions`), so a slot is identified by the position the definition
/// already gives it and a new script cannot be added without a slot.
#[derive(Debug, Clone)]
struct CompiledBody {
    stages: BTreeMap<String, CompiledStage>,
}

#[derive(Debug, Clone)]
struct CompiledStage {
    events: Vec<Result<CompiledAction, Vec<ScriptIssue>>>,
    operations: Vec<Result<CompiledAction, Vec<ScriptIssue>>>,
    transitions: Vec<CompiledTransition>,
}

#[derive(Debug, Clone)]
struct CompiledTransition {
    on: Result<CompiledExpression, Vec<ScriptIssue>>,
    action: Option<Result<CompiledAction, Vec<ScriptIssue>>>,
}

impl CompiledBody {
    fn new(body: &WorkflowBody) -> Self {
        // Lua stages carry no old-script slots; `on_event` takes the Lua path
        // for them and never asks this map for a stage.
        if body.schema_version == LUA_SCHEMA_VERSION {
            return Self {
                stages: BTreeMap::new(),
            };
        }

        let known = references_are_not_checked;
        let mut stages = BTreeMap::new();
        for stage in &body.stages {
            let scope = body.script_scope(stage);
            let events = stage
                .events
                .iter()
                .map(|event| {
                    let scope = scope.scope(&known, EventAccess::Event(event.event.field_set()));
                    compile_action(&event.action, &scope)
                })
                .collect();
            let operations = stage
                .operations
                .iter()
                .map(|operation| {
                    let scope = scope.scope(&known, EventAccess::Operation);
                    compile_action(&operation.action, &scope)
                })
                .collect();
            let transitions = stage
                .transitions
                .iter()
                .map(|transition| {
                    let on = {
                        let scope = scope.scope(&known, EventAccess::Condition);
                        compile_condition(&transition.on, &scope)
                    };
                    // A transition may hand over to an action; an empty one is not a script
                    // and must not be compiled as a syntax error.
                    let action = (!transition.action.trim().is_empty()).then(|| {
                        let scope = scope.scope(&known, EventAccess::Condition);
                        compile_action(&transition.action, &scope)
                    });
                    CompiledTransition { on, action }
                })
                .collect();
            stages.insert(
                stage.name.clone(),
                CompiledStage {
                    events,
                    operations,
                    transitions,
                },
            );
        }
        Self { stages }
    }

    /// The compiled slots of `stage`. `CompiledBody::new` builds one entry per declared
    /// stage, so a stage reached through the body always has one.
    fn stage(&self, stage: &WorkflowStage) -> Result<&CompiledStage, TaskError> {
        self.stages
            .get(&stage.name)
            .ok_or_else(|| TaskError::UnknownStage(stage.name.clone()))
    }
}

#[async_trait::async_trait]
impl TaskWorkflow for DefinitionWorkflow {
    fn id(&self) -> &str {
        &self.id
    }

    fn body(&self) -> Option<&WorkflowBody> {
        Some(&self.body)
    }

    async fn on_event(
        &self,
        ctx: &mut WorkflowContext<'_>,
        event: TaskEvent,
        mut conn: Option<&mut sqlx::PgConnection>,
    ) -> Result<(), TaskError> {
        if self.body.schema_version == LUA_SCHEMA_VERSION {
            return self.on_lua_event(ctx, event, reborrow(&mut conn)).await;
        }
        match event {
            TaskEvent::Created => {
                ctx.init_task_variables(&self.body.vars);
                let Some(initial) = self.body.initial_stage.as_deref() else {
                    return Ok(());
                };
                ctx.enter_stage(initial, reborrow(&mut conn)).await?;
                let Some(stage) = self.stage(initial) else {
                    return Err(TaskError::UnknownStage(initial.to_string()));
                };
                if let Some(action) = compiled_event(&self.scripts, stage, EventKind::TaskCreated)?
                {
                    run_script(ctx, &self.body, stage, action, None, reborrow(&mut conn)).await?;
                }
                evaluate_transitions(ctx, &self.body, &self.scripts, stage, reborrow(&mut conn))
                    .await?;
            }
            TaskEvent::Operation {
                operation,
                actor_id,
            } => {
                let Some(name) = ctx.task().stage.clone() else {
                    return Err(TaskError::InvalidOperation(operation.to_string()));
                };
                let Some(stage) = self.stage(name.as_str()) else {
                    return Err(TaskError::UnknownStage(name.to_string()));
                };
                if ctx.task().state == TaskState::Pending {
                    ctx.set_state(TaskState::InProgress)?;
                }
                let spec = stage
                    .operations
                    .iter()
                    .position(|spec| spec.name == operation.as_str())
                    .ok_or_else(|| TaskError::InvalidOperation(operation.to_string()))?;
                let action = compiled(&self.scripts.stage(stage)?.operations[spec])?;
                run_script(
                    ctx,
                    &self.body,
                    stage,
                    action,
                    Some(EventData::Operation { actor: actor_id }),
                    reborrow(&mut conn),
                )
                .await?;
                evaluate_transitions(ctx, &self.body, &self.scripts, stage, reborrow(&mut conn))
                    .await?;
            }
            TaskEvent::ActorBound { .. } => {
                ctx.refresh_active_actors()?;
            }
            TaskEvent::TaskStateChanged { state } => {
                if state == TaskState::Completed {
                    return Ok(());
                }
                self.handle_event(
                    ctx,
                    EventKind::TaskStateChanged,
                    Some(EventData::TaskStateChanged {
                        state: state.as_str(),
                    }),
                    reborrow(&mut conn),
                )
                .await?;
            }
            TaskEvent::ChildCreated {
                child_id,
                child_workflow,
                child_title,
            } => {
                let child_id = child_id.to_string();
                self.handle_event(
                    ctx,
                    EventKind::ChildCreated,
                    Some(EventData::ChildCreated {
                        id: &child_id,
                        workflow: child_workflow.as_str(),
                        title: &child_title,
                    }),
                    reborrow(&mut conn),
                )
                .await?;
            }
            TaskEvent::ChildStateChanged {
                child_id,
                child_workflow,
                child_state,
                result,
            } => {
                let child_id = child_id.to_string();
                let result = result.as_ref().map(|result| result.as_str());
                self.handle_event(
                    ctx,
                    EventKind::ChildStateChanged,
                    Some(EventData::ChildStateChanged {
                        id: &child_id,
                        workflow: child_workflow.as_str(),
                        state: child_state.as_str(),
                        result,
                    }),
                    reborrow(&mut conn),
                )
                .await?;
            }
            TaskEvent::DispatchRequested => {}
            TaskEvent::Reevaluate => {
                if ctx.task().state != TaskState::InProgress {
                    return Ok(());
                }
                let Some(name) = ctx.task().stage.clone() else {
                    return Ok(());
                };
                let Some(stage) = self.stage(name.as_str()) else {
                    return Ok(());
                };
                evaluate_transitions(ctx, &self.body, &self.scripts, stage, reborrow(&mut conn))
                    .await?;
            }
        }
        Ok(())
    }
}

impl DefinitionWorkflow {
    async fn on_lua_event(
        &self,
        ctx: &mut WorkflowContext<'_>,
        event: TaskEvent,
        mut conn: Option<&mut sqlx::PgConnection>,
    ) -> Result<(), TaskError> {
        match event {
            TaskEvent::Created => {
                ctx.init_task_variables(&self.body.vars);
                let Some(initial) = self.body.initial_stage.as_deref() else {
                    return Ok(());
                };
                ctx.enter_stage(initial, reborrow(&mut conn)).await?;
                let stage = self
                    .body
                    .stage(initial)
                    .ok_or_else(|| TaskError::UnknownStage(initial.to_string()))?;
                if stage.wait_for_children.is_some() {
                    Box::pin(self.run_wait_stage(ctx, stage, reborrow(&mut conn))).await?;
                    return Ok(());
                }
                self.run_lua_event_handler(
                    ctx,
                    stage,
                    EventKind::TaskCreated,
                    Some(EventData::TaskCreated),
                    reborrow(&mut conn),
                )
                .await?;
            }
            TaskEvent::Operation {
                operation,
                actor_id,
            } => {
                let Some(name) = ctx.task().stage.clone() else {
                    return Err(TaskError::InvalidOperation(operation.to_string()));
                };
                let stage = self
                    .body
                    .stage(name.as_str())
                    .ok_or_else(|| TaskError::UnknownStage(name.to_string()))?;
                if ctx.task().state == TaskState::Pending {
                    ctx.set_state(TaskState::InProgress)?;
                }
                let spec = stage
                    .operations
                    .iter()
                    .find(|spec| spec.name == operation.as_str())
                    .ok_or_else(|| TaskError::InvalidOperation(operation.to_string()))?;
                let event_data = EventData::Operation { actor: actor_id };
                if !self
                    .run_lua_source(
                        ctx,
                        stage,
                        &spec.action,
                        Some(event_data.clone()),
                        reborrow(&mut conn),
                    )
                    .await?
                {
                    self.run_lua_actions(ctx, stage, Some(event_data), reborrow(&mut conn))
                        .await?;
                }
            }
            TaskEvent::ActorBound { .. } => {
                ctx.refresh_active_actors()?;
            }
            TaskEvent::TaskStateChanged { state } => {
                if state == TaskState::Completed {
                    return Ok(());
                }
                if self.run_wait_if_current(ctx, reborrow(&mut conn)).await? {
                    return Ok(());
                }
                self.run_lua_state_event(
                    ctx,
                    EventKind::TaskStateChanged,
                    Some(EventData::TaskStateChanged {
                        state: state.as_str(),
                    }),
                    reborrow(&mut conn),
                )
                .await?;
            }
            TaskEvent::ChildCreated {
                child_id,
                child_workflow,
                child_title,
            } => {
                if self.run_wait_if_current(ctx, reborrow(&mut conn)).await? {
                    return Ok(());
                }
                let child_id = child_id.to_string();
                self.run_lua_state_event(
                    ctx,
                    EventKind::ChildCreated,
                    Some(EventData::ChildCreated {
                        id: &child_id,
                        workflow: child_workflow.as_str(),
                        title: &child_title,
                    }),
                    reborrow(&mut conn),
                )
                .await?;
            }
            TaskEvent::ChildStateChanged {
                child_id,
                child_workflow,
                child_state,
                result,
            } => {
                ctx.apply_child_state(child_id, child_state, result.clone());
                if self.run_wait_if_current(ctx, reborrow(&mut conn)).await? {
                    return Ok(());
                }
                let child_id = child_id.to_string();
                let result = result.as_ref().map(|result| result.as_str());
                self.run_lua_state_event(
                    ctx,
                    EventKind::ChildStateChanged,
                    Some(EventData::ChildStateChanged {
                        id: &child_id,
                        workflow: child_workflow.as_str(),
                        state: child_state.as_str(),
                        result,
                    }),
                    reborrow(&mut conn),
                )
                .await?;
            }
            TaskEvent::DispatchRequested => {}
            TaskEvent::Reevaluate => {
                if ctx.task().state != TaskState::InProgress {
                    return Ok(());
                }
                if self.run_wait_if_current(ctx, reborrow(&mut conn)).await? {
                    return Ok(());
                }
                let Some(name) = ctx.task().stage.clone() else {
                    return Ok(());
                };
                let Some(stage) = self.body.stage(name.as_str()) else {
                    return Ok(());
                };
                self.run_lua_actions(ctx, stage, None, reborrow(&mut conn))
                    .await?;
            }
        }
        Ok(())
    }

    async fn run_lua_state_event(
        &self,
        ctx: &mut WorkflowContext<'_>,
        kind: EventKind,
        event: Option<EventData<'_>>,
        mut conn: Option<&mut sqlx::PgConnection>,
    ) -> Result<(), TaskError> {
        let Some(name) = ctx.task().stage.clone() else {
            return Ok(());
        };
        let Some(stage) = self.body.stage(name.as_str()) else {
            return Ok(());
        };
        self.run_lua_event_handler(ctx, stage, kind, event, reborrow(&mut conn))
            .await
    }

    async fn run_lua_event_handler(
        &self,
        ctx: &mut WorkflowContext<'_>,
        stage: &WorkflowStage,
        kind: EventKind,
        event: Option<EventData<'_>>,
        mut conn: Option<&mut sqlx::PgConnection>,
    ) -> Result<(), TaskError> {
        if let Some(spec) = stage.events.iter().find(|event| event.event == kind)
            && self
                .run_lua_source(ctx, stage, &spec.action, event.clone(), reborrow(&mut conn))
                .await?
        {
            return Ok(());
        }
        self.run_lua_actions(ctx, stage, event, reborrow(&mut conn))
            .await?;
        Ok(())
    }

    async fn run_lua_actions(
        &self,
        ctx: &mut WorkflowContext<'_>,
        stage: &WorkflowStage,
        event: Option<EventData<'_>>,
        mut conn: Option<&mut sqlx::PgConnection>,
    ) -> Result<bool, TaskError> {
        for action in &stage.actions {
            let source = format!("if ({}) then\n{}\nend", action.when, action.run);
            if self
                .run_lua_source(ctx, stage, &source, event.clone(), reborrow(&mut conn))
                .await?
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Run one Lua chunk, write its variables back, and apply `enter(...)`.
    /// Returns whether the task left the stage.
    async fn run_lua_source(
        &self,
        ctx: &mut WorkflowContext<'_>,
        stage: &WorkflowStage,
        source: &str,
        event: Option<EventData<'_>>,
        conn: Option<&mut sqlx::PgConnection>,
    ) -> Result<bool, TaskError> {
        if source.trim().is_empty() {
            return Ok(false);
        }

        let task_id = ctx.task().id;
        let task_title = ctx.task().title.clone();
        let task_state = ctx.task().state.as_str().to_owned();
        let task_stage = ctx
            .task()
            .stage
            .as_ref()
            .map(|stage| stage.as_str().to_owned())
            .unwrap_or_default();
        let variables = merged_values(ctx);
        let active_actors = self
            .body
            .roles
            .iter()
            .map(|role| {
                (
                    role.name.clone(),
                    ctx.active_actors(&role.name).into_iter().collect(),
                )
            })
            .collect();
        let children = ctx.children().to_vec();
        let child_counts = lua::child_counts(ctx.children());
        let outcome = lua::run_lua(
            source,
            LuaContext {
                task_id,
                task_title: &task_title,
                task_state: &task_state,
                task_stage: &task_stage,
                variables,
                active_actors,
                child_counts,
                children: &children,
                event,
            },
        )
        .map_err(TaskError::Workflow)?;

        store_lua_values(ctx, &self.body, stage, &outcome.variables);
        if let Some(target) = outcome.transition {
            self.apply_lua_transition(ctx, &target, conn).await?;
            return Ok(true);
        }
        Ok(false)
    }

    async fn apply_lua_transition(
        &self,
        ctx: &mut WorkflowContext<'_>,
        target: &str,
        conn: Option<&mut sqlx::PgConnection>,
    ) -> Result<(), TaskError> {
        if target == ENDED_STAGE {
            let result = match ctx.task_variables().get(RESULT_VARIABLE) {
                Some(VariableValue::String(value)) if !value.is_empty() => {
                    Some(TaskResult::new(value.clone()))
                }
                _ => None,
            };
            return ctx.complete_task(result);
        }
        self.enter_lua_stage(ctx, target, conn).await
    }

    async fn enter_lua_stage(
        &self,
        ctx: &mut WorkflowContext<'_>,
        target: &str,
        mut conn: Option<&mut sqlx::PgConnection>,
    ) -> Result<(), TaskError> {
        ctx.enter_stage(target, reborrow(&mut conn)).await?;
        let Some(stage) = self.body.stage(target) else {
            return Ok(());
        };
        if stage.wait_for_children.is_some() {
            Box::pin(self.run_wait_stage(ctx, stage, reborrow(&mut conn))).await?;
        }
        Ok(())
    }

    async fn run_wait_if_current(
        &self,
        ctx: &mut WorkflowContext<'_>,
        mut conn: Option<&mut sqlx::PgConnection>,
    ) -> Result<bool, TaskError> {
        let Some(name) = ctx.task().stage.clone() else {
            return Ok(false);
        };
        let Some(stage) = self.body.stage(name.as_str()) else {
            return Ok(false);
        };
        if stage.wait_for_children.is_none() {
            return Ok(false);
        }
        Box::pin(self.run_wait_stage(ctx, stage, reborrow(&mut conn))).await?;
        Ok(true)
    }

    /// A wait stage runs its Lua once at most `max_active` direct children are
    /// pending or running (`0` when the stage did not set it). The code must
    /// move the task; otherwise it would run again on the next child event and
    /// repeat its side effects.
    async fn run_wait_stage(
        &self,
        ctx: &mut WorkflowContext<'_>,
        stage: &WorkflowStage,
        mut conn: Option<&mut sqlx::PgConnection>,
    ) -> Result<bool, TaskError> {
        let Some(source) = stage.wait_for_children.as_deref() else {
            return Ok(false);
        };
        // The table is authoritative for children a previous mutation left there;
        // the aggregate snapshot can be older than rows this transaction reads.
        // Children created by this mutation are not in the table yet, so they are
        // added on top. This is the same join `count_active_children` performs.
        let created: Vec<Uuid> = ctx
            .created_children()
            .iter()
            .filter(|child| matches!(child.state, TaskState::Pending | TaskState::InProgress))
            .map(|child| child.task_id)
            .collect();
        let max_active = if let Some(setting) = &stage.wait_for_children_setting {
            let limit = match conn.as_deref_mut() {
                Some(conn) => match setting.as_str() {
                    "development_concurrency" => {
                        let value: Option<i32> = sqlx::query_scalar(
                            "select development_concurrency from projects where id = $1",
                        )
                        .bind(ctx.task().project_id)
                        .fetch_optional(&mut *conn)
                        .await
                        .map_err(|error| TaskError::Workflow(error.to_string()))?;
                        value.unwrap_or(1)
                    }
                    other => {
                        return Err(TaskError::Workflow(format!(
                            "unknown wait_for_children setting `{other}`"
                        )));
                    }
                },
                // The in-memory interpreter has no project row; keep the
                // conservative "wait for every child" behaviour.
                None => 1,
            };
            (limit.max(1) - 1) as i64
        } else {
            stage.wait_for_children_max_active.unwrap_or(0) as i64
        };
        let stored_active: i64 = match conn.as_deref_mut() {
            Some(conn) => sqlx::query_scalar::<_, i64>(
                "select count(*) from tasks where parent_id = $1 \
                 and state in ('pending', 'in_progress') and not (id = any($2))",
            )
            .bind(ctx.task().id)
            .bind(&created)
            .fetch_one(&mut *conn)
            .await
            .map_err(|error| TaskError::Workflow(error.to_string()))?,
            None => ctx
                .children()
                .iter()
                .filter(|child| matches!(child.state, TaskState::Pending | TaskState::InProgress))
                .filter(|child| !created.contains(&child.task_id))
                .count() as i64,
        };
        if stored_active + created.len() as i64 > max_active {
            return Ok(false);
        }
        if !self
            .run_lua_source(ctx, stage, source, None, reborrow(&mut conn))
            .await?
        {
            return Err(TaskError::Workflow(format!(
                "wait_for_children in stage `{}` did not call enter(...)",
                stage.name
            )));
        }
        Ok(true)
    }

    async fn handle_event(
        &self,
        ctx: &mut WorkflowContext<'_>,
        kind: EventKind,
        event: Option<EventData<'_>>,
        mut conn: Option<&mut sqlx::PgConnection>,
    ) -> Result<(), TaskError> {
        let Some(name) = ctx.task().stage.clone() else {
            return Ok(());
        };
        let Some(stage) = self.stage(name.as_str()) else {
            return Ok(());
        };
        let Some(action) = compiled_event(&self.scripts, stage, kind)? else {
            return Ok(());
        };
        run_script(ctx, &self.body, stage, action, event, reborrow(&mut conn)).await?;
        evaluate_transitions(ctx, &self.body, &self.scripts, stage, reborrow(&mut conn)).await
    }
}

/// Lend the caller's connection to one workflow call without consuming it.
fn reborrow<'a>(
    conn: &'a mut Option<&mut sqlx::PgConnection>,
) -> Option<&'a mut sqlx::PgConnection> {
    conn.as_mut().map(|conn| &mut **conn)
}

/// The compiled action of `stage`'s handler for `kind`, when the stage declares one.
fn compiled_event<'a>(
    scripts: &'a CompiledBody,
    stage: &WorkflowStage,
    kind: EventKind,
) -> Result<Option<&'a CompiledAction>, TaskError> {
    let Some(index) = stage.events.iter().position(|event| event.event == kind) else {
        return Ok(None);
    };
    compiled(&scripts.stage(stage)?.events[index]).map(Some)
}

/// A script slot's compiled form, or the compile errors the definition carries.
fn compiled<T>(slot: &Result<T, Vec<ScriptIssue>>) -> Result<&T, TaskError> {
    slot.as_ref()
        .map_err(|issues| compile_error(issues.clone()))
}

fn merged_values(ctx: &WorkflowContext<'_>) -> BTreeMap<String, VariableValue> {
    let mut values = ctx.task_variables().clone();
    for (name, value) in ctx.stage_variables() {
        values.insert(name.clone(), value.clone());
    }
    values
}

/// Write script results back to the scope each variable belongs to. Writes to
/// stage variables survive until the task leaves the stage; writes to task
/// variables survive stage changes.
///
/// Only the names the script actually writes are copied back (`CompiledAction::writes` is the
/// set the checker produced), so running a script costs its own writes rather than one clone of
/// every task and stage variable in the definition.
fn store_values(
    ctx: &mut WorkflowContext<'_>,
    body: &WorkflowBody,
    stage: &WorkflowStage,
    values: &BTreeMap<String, VariableValue>,
    writes: &BTreeSet<String>,
) {
    for name in writes {
        let Some(value) = values.get(name) else {
            continue;
        };
        if name == RESULT_VARIABLE || body.vars.contains_key(name) {
            ctx.task_variables_mut().insert(name.clone(), value.clone());
        }
        if stage.vars.contains_key(name) {
            ctx.stage_variables_mut()
                .insert(name.clone(), value.clone());
        }
    }
}

fn store_lua_values(
    ctx: &mut WorkflowContext<'_>,
    body: &WorkflowBody,
    stage: &WorkflowStage,
    values: &BTreeMap<String, VariableValue>,
) {
    for (name, value) in values {
        if name == RESULT_VARIABLE || body.vars.contains_key(name) {
            ctx.task_variables_mut().insert(name.clone(), value.clone());
        }
        if stage.vars.contains_key(name) {
            ctx.stage_variables_mut()
                .insert(name.clone(), value.clone());
        }
    }
}

/// The runtime does not resolve workflow references.
///
/// Which workflow ids exist is a property of the published catalog at publish time, and the
/// runtime only has the definition the task pinned (`TaskWorkflow` exposes no catalog), so this
/// predicate answers "yes" for every id. The consequence is deliberate and stated rather than
/// accidental: an id that no longer exists counts as 0 children in `count_children(...)` and
/// fails when the child or issue is created, instead of failing to compile. Publish validation
/// (`validate` with the live catalog, `validate.rs`) is where a missing reference is reported.
fn references_are_not_checked(_workflow: &str) -> bool {
    true
}

async fn run_script(
    ctx: &mut WorkflowContext<'_>,
    body: &WorkflowBody,
    stage: &WorkflowStage,
    compiled: &CompiledAction,
    event: Option<EventData<'_>>,
    mut conn: Option<&mut sqlx::PgConnection>,
) -> Result<(), TaskError> {
    let mut values = merged_values(ctx);
    // The children this mutation already created. The action appends the ones its
    // `create_issue(task_workflow = ...)` statements create as they run, so the counts and titles
    // inside one action agree with the transition conditions that run after it.
    let mut created_children = ctx.created_children().to_vec();
    let result = {
        let active = |role: &str| ctx.active_actors(role);
        let mut context = RuntimeContext {
            task_id: ctx.task().id,
            task_state: ctx.task().state.as_str(),
            task_title: &ctx.task().title,
            active_actors: &active,
            stored_children: ctx.stored_children(),
            created_children: &mut created_children,
            conn: reborrow(&mut conn),
            event,
        };
        run_action(compiled, &mut values, &mut context).await
    };
    store_values(ctx, body, stage, &values, &compiled.writes);
    let issues = result.map_err(|error| TaskError::Workflow(error.to_string()))?;
    for issue in issues {
        ctx.create_issue(issue)?;
    }
    Ok(())
}

async fn evaluate_transitions(
    ctx: &mut WorkflowContext<'_>,
    body: &WorkflowBody,
    scripts: &CompiledBody,
    stage: &WorkflowStage,
    mut conn: Option<&mut sqlx::PgConnection>,
) -> Result<(), TaskError> {
    let compiled_stage = scripts.stage(stage)?;
    let values = merged_values(ctx);
    let mut matched: Option<usize> = None;
    // A condition creates no children, but it counts the same list an action sees - the mutation's
    // created children - so it is seeded the same way (`run_script`).
    let mut created_children = ctx.created_children().to_vec();
    for index in 0..stage.transitions.len() {
        let condition = compiled(&compiled_stage.transitions[index].on)?;
        let active = |role: &str| ctx.active_actors(role);
        let mut context = RuntimeContext {
            task_id: ctx.task().id,
            task_state: ctx.task().state.as_str(),
            task_title: &ctx.task().title,
            active_actors: &active,
            stored_children: ctx.stored_children(),
            created_children: &mut created_children,
            conn: reborrow(&mut conn),
            event: None,
        };
        let is_match = eval_condition(condition, &values, &mut context)
            .await
            .map_err(|error| TaskError::Workflow(error.to_string()))?;
        if is_match {
            matched = Some(index);
            break;
        }
    }

    let Some(index) = matched else {
        return Ok(());
    };
    let transition = &stage.transitions[index];
    if let Some(action) = &compiled_stage.transitions[index].action {
        let action = compiled(action)?;
        run_script(ctx, body, stage, action, None, reborrow(&mut conn)).await?;
    }
    if transition.to == ENDED_STAGE {
        let result = match ctx.task_variables().get(RESULT_VARIABLE) {
            Some(VariableValue::String(value)) if !value.is_empty() => {
                Some(TaskResult::new(value.clone()))
            }
            _ => None,
        };
        return ctx.complete_task(result);
    }
    ctx.enter_stage(&transition.to, reborrow(&mut conn)).await
}

fn compile_error(issues: Vec<ScriptIssue>) -> TaskError {
    TaskError::Workflow(
        issues
            .into_iter()
            .map(|issue| format!("{}: {}", issue.code, issue.message))
            .collect::<Vec<_>>()
            .join("; "),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(json: &str) -> WorkflowBody {
        serde_json::from_str(json).unwrap()
    }

    /// Every script the definition declares has a compiled slot next to the AST entry that
    /// names it. Pinned here because the interpreter now runs the compiled form: a script
    /// that has no slot would be silently skipped at runtime.
    #[test]
    fn every_script_of_a_stage_is_compiled_into_its_slot() {
        let workflow = DefinitionWorkflow::new(
            "compiled",
            body(
                r#"{
                    "schema_version": 1,
                    "roles": [{"name": "worker", "kind": "agent", "assignment": "custom"}],
                    "initial_stage": "work",
                    "stages": [{
                        "name": "work",
                        "active_roles": ["worker"],
                        "events": [{"event": "child.created", "action": "result = 'child'"}],
                        "operations": [{
                            "name": "go",
                            "display_name": "Go",
                            "description": "Start working.",
                            "roles": ["worker"],
                            "action": "result = 'go'"
                        }],
                        "transitions": [{
                            "on": "result == 'go'",
                            "to": "ended",
                            "action": "result = 'done'"
                        }]
                    }]
                }"#,
            ),
        );
        let stage = workflow.body.stage("work").unwrap();
        let slots = workflow.scripts.stage(stage).unwrap();
        assert_eq!(slots.events.len(), stage.events.len());
        assert_eq!(slots.operations.len(), stage.operations.len());
        assert_eq!(slots.transitions.len(), stage.transitions.len());
        assert!(slots.events[0].is_ok());
        assert!(slots.operations[0].is_ok());
        assert!(slots.transitions[0].on.is_ok());
        assert!(
            slots.transitions[0]
                .action
                .as_ref()
                .is_some_and(|action| action.is_ok())
        );
    }

    /// A slot that does not compile keeps its errors until the script runs, which is where the
    /// definition used to be compiled. The lookup must hand back the same failure.
    #[test]
    fn a_script_that_does_not_compile_is_reported_when_it_runs() {
        let workflow = DefinitionWorkflow::new(
            "broken",
            body(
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
                            "action": "result ="
                        }],
                        "transitions": []
                    }]
                }"#,
            ),
        );
        let stage = workflow.body.stage("work").unwrap();
        let slots = workflow.scripts.stage(stage).unwrap();
        let error = compiled(&slots.operations[0]).err().unwrap();
        assert!(
            matches!(&error, TaskError::Workflow(message) if message.starts_with("script_syntax_error")),
            "{error:?}"
        );
    }

    /// An empty transition action is not a script: it must not become a syntax error now that
    /// compilation happens once, up front.
    #[test]
    fn an_empty_transition_action_is_not_compiled() {
        let workflow = DefinitionWorkflow::new(
            "empty-action",
            body(
                r#"{
                    "schema_version": 1,
                    "roles": [{"name": "worker", "kind": "agent", "assignment": "custom"}],
                    "initial_stage": "work",
                    "stages": [{
                        "name": "work",
                        "active_roles": ["worker"],
                        "operations": [],
                        "transitions": [{"on": "true", "to": "ended", "action": ""}]
                    }]
                }"#,
            ),
        );
        let stage = workflow.body.stage("work").unwrap();
        let slots = workflow.scripts.stage(stage).unwrap();
        assert!(slots.transitions[0].action.is_none());
        assert!(slots.transitions[0].on.is_ok());
    }
}
