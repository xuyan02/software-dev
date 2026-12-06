use std::collections::{BTreeMap, BTreeSet, HashSet};

use serde::Serialize;

use super::ast::{
    CreatedEffect, ENDED_STAGE, InitialValue, LUA_SCHEMA_VERSION, OperationSpec,
    SUPPORTED_SCHEMA_VERSIONS, StageScriptScope, VarSpec, WorkflowBody, WorkflowStage,
};
use super::lua;
use crate::script::{
    EventAccess, ScriptIssue, VarType, compile_action, compile_condition, is_reserved,
};
use crate::{
    ABANDON_OPERATION, ACCEPT_OPERATION, REJECT_OPERATION, RETRY_OPERATION, START_OPERATION,
    TaskState,
};

pub const MAX_STAGES: usize = 200;
pub const MAX_ROLES: usize = 50;
pub const MAX_TRANSITIONS: usize = 500;
pub const MAX_AST_BYTES: usize = 1024 * 1024;
pub const MAX_DISPLAY_NAME_LEN: usize = 100;
pub const MAX_DESCRIPTION_LEN: usize = 1000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ValidationIssue {
    pub path: String,
    pub code: String,
    pub message: String,
}

impl ValidationIssue {
    pub fn error(path: impl Into<String>, code: &str, message: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            code: code.to_string(),
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Validation {
    pub errors: Vec<ValidationIssue>,
    pub warnings: Vec<ValidationIssue>,
}

impl Validation {
    pub fn is_valid(&self) -> bool {
        self.errors.is_empty()
    }

    fn error(&mut self, path: impl Into<String>, code: &str, message: impl Into<String>) {
        self.errors
            .push(ValidationIssue::error(path, code, message));
    }

    fn warning(&mut self, path: impl Into<String>, code: &str, message: impl Into<String>) {
        self.warnings
            .push(ValidationIssue::error(path, code, message));
    }
}

/// Validate one definition body.
///
/// `is_known` answers whether a referenced workflow id is visible and has a
/// published version in the definition owner's scope. A self-reference is the
/// caller's responsibility to allow when the workflow has a published version.
pub fn validate(body: &WorkflowBody, is_known: &dyn Fn(&str) -> bool) -> Validation {
    let mut validation = Validation::default();

    if !SUPPORTED_SCHEMA_VERSIONS.contains(&body.schema_version) {
        validation.error(
            "schema_version",
            "unsupported_schema_version",
            format!(
                "schema_version must be one of {SUPPORTED_SCHEMA_VERSIONS:?}, got {}",
                body.schema_version
            ),
        );
    }
    if body.stages.len() > MAX_STAGES {
        validation.error(
            "stages",
            "too_many_stages",
            format!("a workflow may declare at most {MAX_STAGES} stages"),
        );
    }
    if body.roles.len() > MAX_ROLES {
        validation.error(
            "roles",
            "too_many_roles",
            format!("a workflow may declare at most {MAX_ROLES} roles"),
        );
    }
    if body.stages.is_empty() {
        validation.error("stages", "no_stages", "a workflow must declare a stage");
    }
    if let Ok(bytes) = serde_json::to_vec(body)
        && bytes.len() > MAX_AST_BYTES
    {
        validation.error(
            "",
            "workflow_too_large",
            format!("serialized definition exceeds {MAX_AST_BYTES} bytes"),
        );
    }

    let mut stage_names = HashSet::new();
    for (index, stage) in body.stages.iter().enumerate() {
        let path = format!("stages[{index}].name");
        if stage.name == ENDED_STAGE {
            validation.error(
                &path,
                "reserved_stage_name",
                format!("stage name {ENDED_STAGE:?} is reserved for task completion"),
            );
        }
        if !is_valid_key(&stage.name) {
            validation.error(
                &path,
                "invalid_stage_name",
                format!("stage name {:?} must match [a-z][a-z0-9_]*", stage.name),
            );
        }
        if !stage_names.insert(stage.name.as_str()) {
            validation.error(
                &path,
                "duplicate_stage_name",
                format!("stage {:?} is declared more than once", stage.name),
            );
        }
    }

    let initial = body.initial_stage.as_deref();
    match initial {
        None => validation.error(
            "initial_stage",
            "missing_initial_stage",
            "a published workflow must declare initial_stage",
        ),
        Some(name) if !stage_names.contains(name) => validation.error(
            "initial_stage",
            "unknown_initial_stage",
            format!("initial_stage {name:?} is not a declared stage"),
        ),
        Some(_) => {}
    }

    let mut role_names = HashSet::new();
    for (index, role) in body.roles.iter().enumerate() {
        let path = format!("roles[{index}]");
        if !is_valid_key(&role.name) {
            validation.error(
                format!("{path}.name"),
                "invalid_role_name",
                format!("role name {:?} must match [a-z][a-z0-9_]*", role.name),
            );
        }
        if !role_names.insert(role.name.as_str()) {
            validation.error(
                format!("{path}.name"),
                "duplicate_role_name",
                format!("role {:?} is declared more than once", role.name),
            );
        }
        if role.assignment.trim().is_empty() {
            validation.error(
                format!("{path}.assignment"),
                "missing_assignment",
                "role assignment is required",
            );
        } else if !is_valid_key(&role.assignment) {
            validation.error(
                format!("{path}.assignment"),
                "invalid_assignment",
                format!(
                    "role assignment {:?} must match [a-z][a-z0-9_]*",
                    role.assignment
                ),
            );
        }
    }

    let mut task_var_types = BTreeMap::new();
    for (name, spec) in &body.vars {
        validate_var(name, spec, &format!("vars.{name}"), &mut validation);
        task_var_types.insert(name.clone(), spec.var_type);
    }

    let declared_roles: Vec<String> = body.roles.iter().map(|role| role.name.clone()).collect();
    let known_stage_names: HashSet<&str> = stage_names.iter().copied().collect();
    let mut transition_count = 0;
    let mut global_reads = BTreeSet::new();
    let mut global_writes = BTreeSet::new();
    let mut stage_scripts = Vec::new();

    for (index, stage) in body.stages.iter().enumerate() {
        let stage_path = format!("stages[{index}]");
        if let Some(target) = &stage.reject_to
            && !known_stage_names.contains(target.as_str())
        {
            validation.error(
                format!("{stage_path}.reject_to"),
                "unknown_reject_stage",
                format!("reject_to {target:?} is not a declared stage"),
            );
        }
        // `retry_to` is the only other stage reference and it is a hard dependency at run
        // time: `runtime` enters `stage.retry_to` when a `retry` operation arrives and fails
        // with `UnknownStage` if it is not declared. A definition could therefore be published
        // with a retry target that does not exist, and the task could never leave `failed`
        // (the only remaining exit was `abandon`, which throws the round away).
        if let Some(target) = &stage.retry_to
            && !known_stage_names.contains(target.as_str())
        {
            validation.error(
                format!("{stage_path}.retry_to"),
                "unknown_retry_stage",
                format!("retry_to {target:?} is not a declared stage"),
            );
        }
        // The target of a retry has to be a stage the retried round can advance. A stage whose
        // entry *is* the failure - a failure stage (`WorkflowStage::is_failure_stage`) or one
        // whose `created` sets `failed` - is entered `Failed` (`enter_stage`), so retrying into
        // it leaves the task `Failed` inside that stage: `retry` answers "only a failed task
        // can be retried" nowhere new, no operation can be sent, no event wakes it, and the
        // round can only be abandoned. `retry` would also have cleared the `result` of the
        // attempt it just left, and the failure entry already notified the parent, so the
        // definition cannot be honoured either way. The check asks the same question the
        // runtime asks (`WorkflowStage::fails_on_entry`): judging only the `retry_to` shape
        // let the other spelling of the same failure - `created: [{"set_state": "failed"}]` -
        // publish with a `retry_to`, and the retry was then swallowed by the entry. A
        // self-reference (`{"name": "failed", "active_roles": [], "retry_to": "failed"}`) is
        // the same case.
        if let Some(target) = &stage.retry_to
            && let Some(target_stage) = body
                .stages
                .iter()
                .find(|candidate| candidate.name == *target)
            && target_stage.fails_on_entry()
        {
            validation.error(
                format!("{stage_path}.retry_to"),
                "retry_to_failure_stage",
                format!(
                    "retry_to {target:?} is a failure stage: entering it fails the task and it \
                     offers no operation, active role or transition to advance from, so a retry \
                     into it would leave the task failed in a stage it cannot move; retry it \
                     into the stage the failed attempt has to redo"
                ),
            );
        }
        let scripts = validate_stage(
            stage,
            &stage_path,
            StageDeclarations {
                declared_roles: &declared_roles,
                stage_names: &known_stage_names,
                task_var_types: &task_var_types,
            },
            is_known,
            body.schema_version == LUA_SCHEMA_VERSION,
            &mut validation,
        );
        global_reads.extend(scripts.reads.iter().cloned());
        global_writes.extend(scripts.writes.iter().cloned());
        transition_count += stage.transitions.len() + stage.actions.len();
        stage_scripts.push(scripts);
    }

    for name in body.vars.keys() {
        if !global_reads.contains(name) {
            validation.warning(
                format!("vars.{name}"),
                "unused_variable",
                format!("variable {name:?} is never read by any action or on"),
            );
        }
    }

    // `transition_never_triggered`: `on` reads variables that no action writes.
    // A task variable may be written by an action in another stage, so the
    // whole workflow's writes count for those.
    for scripts in &stage_scripts {
        for (path, reads, stage_writes) in &scripts.never_triggered {
            let triggered = reads.iter().any(|name| {
                stage_writes.contains(name)
                    || (task_var_types.contains_key(name) && global_writes.contains(name))
            });
            if !triggered {
                validation.warning(
                    path.clone(),
                    "transition_never_triggered",
                    "this on reads variables that no action writes",
                );
            }
        }
    }

    if transition_count > MAX_TRANSITIONS {
        validation.error(
            "stages",
            "too_many_transitions",
            format!("a workflow may declare at most {MAX_TRANSITIONS} transitions"),
        );
    }

    add_warnings(body, initial, &mut validation);
    validation
}

/// The workflow-level declarations a stage is validated against.
///
/// The three are always passed together from the one caller, and bundling them
/// keeps `validate_stage` within clippy's argument limit without dropping a
/// distinct parameter into a bag of options.
struct StageDeclarations<'a> {
    declared_roles: &'a [String],
    stage_names: &'a HashSet<&'a str>,
    task_var_types: &'a BTreeMap<String, VarType>,
}

fn validate_stage(
    stage: &WorkflowStage,
    path: &str,
    declarations: StageDeclarations<'_>,
    is_known: &dyn Fn(&str) -> bool,
    lua: bool,
    validation: &mut Validation,
) -> StageScripts {
    let StageDeclarations {
        declared_roles,
        stage_names,
        task_var_types,
    } = declarations;
    let mut active_roles = HashSet::new();
    for (role_index, role) in stage.active_roles.iter().enumerate() {
        let role_path = format!("{path}.active_roles[{role_index}]");
        if !declared_roles.iter().any(|declared| declared == role) {
            validation.error(
                &role_path,
                "unknown_role",
                format!("active role {role:?} is not declared"),
            );
        }
        if !active_roles.insert(role.as_str()) {
            validation.error(
                &role_path,
                "duplicate_active_role",
                format!("active role {role:?} is listed more than once"),
            );
        }
    }

    for (name, spec) in &stage.vars {
        validate_var(name, spec, &format!("{path}.vars.{name}"), validation);
        if spec.reset_on_retry {
            validation.error(
                format!("{path}.vars.{name}.reset_on_retry"),
                "reset_on_retry_on_stage_variable",
                format!(
                    "stage variable {name:?} is re-initialized on every stage entry; \
                     reset_on_retry is only meaningful for task variables"
                ),
            );
        }
        if task_var_types.contains_key(name) {
            validation.error(
                format!("{path}.vars.{name}"),
                "variable_shadows_task_variable",
                format!("stage variable {name:?} collides with a task variable"),
            );
        }
    }
    if stage.wait_for_children.is_none()
        && (stage.wait_for_children_max_active.is_some()
            || stage.wait_for_children_setting.is_some())
    {
        validation.error(
            format!("{path}.wait_for_children_max_active"),
            "max_active_without_wait",
            "wait_for_children_max_active/setting requires a wait_for_children script",
        );
    }
    if stage.wait_for_children_max_active.is_some() && stage.wait_for_children_setting.is_some() {
        validation.error(
            format!("{path}.wait_for_children_setting"),
            "wait_for_children_limit_twice",
            "wait_for_children accepts either max_active or setting, not both",
        );
    }
    if let Some(setting) = &stage.wait_for_children_setting
        && setting != "development_concurrency"
    {
        validation.error(
            format!("{path}.wait_for_children_setting"),
            "unknown_wait_for_children_setting",
            format!("unknown project setting {setting:?} for wait_for_children"),
        );
    }
    if stage.wait_for_children.is_some() {
        if !lua {
            validation.error(
                format!("{path}.wait_for_children"),
                "wait_for_children_in_v1",
                "wait_for_children is only available in a Lua workflow",
            );
        }
        if !stage.operations.is_empty()
            || !stage.events.is_empty()
            || !stage.actions.is_empty()
            || !stage.transitions.is_empty()
        {
            validation.error(
                format!("{path}.wait_for_children"),
                "wait_stage_has_other_triggers",
                "a wait_for_children stage cannot declare operations, events, actions or transitions",
            );
        }
        if let Some(run) = &stage.wait_for_children
            && let Err(error) = lua::validate_chunk(run)
        {
            validation.error(
                format!("{path}.wait_for_children"),
                "invalid_lua",
                format!("wait_for_children Lua does not compile: {error}"),
            );
        }
    }

    let script_scope = StageScriptScope::new(task_var_types, declared_roles, stage);

    let mut scripts = StageScripts::default();
    let mut operation_names = HashSet::new();

    for (operation_index, operation) in stage.operations.iter().enumerate() {
        let operation_path = format!("{path}.operations[{operation_index}]");
        validate_operation(operation, &operation_path, &active_roles, validation);
        // `retry` and `abandon` are platform commands as well: the runtime intercepts them
        // before a workflow operation of that name (`runtime.rs`), and the HTTP entry refuses
        // `<stage>:retry` / `<stage>:abandon` as reserved. A definition that declares one
        // publishes an operation nobody can call, or one whose action is replaced by the
        // platform's, so it is refused here like the other three. `failed` is deliberately not
        // in this list: a workflow operation of that name takes precedence over the platform
        // failure operation.
        if !lua
            && [
                START_OPERATION,
                ACCEPT_OPERATION,
                REJECT_OPERATION,
                RETRY_OPERATION,
                ABANDON_OPERATION,
            ]
            .contains(&operation.name.as_str())
        {
            validation.error(
                format!("{operation_path}.name"),
                "reserved_operation",
                format!(
                    "operation name {:?} is reserved for a platform command",
                    operation.name
                ),
            );
        }
        if !operation_names.insert(operation.name.as_str()) {
            validation.error(
                format!("{operation_path}.name"),
                "duplicate_operation",
                format!("operation {:?} is declared more than once", operation.name),
            );
        }
        if lua {
            if let Err(error) = lua::validate_chunk(&operation.action) {
                validation.error(
                    format!("{operation_path}.action"),
                    "invalid_lua",
                    format!("operation Lua does not compile: {error}"),
                );
            }
        } else if let Some(compiled) = compile_stage_action(
            &operation.action,
            &script_scope,
            is_known,
            EventAccess::Operation,
            format!("{operation_path}.action"),
            validation,
        ) {
            scripts.reads.extend(compiled.0);
            scripts.writes.extend(compiled.1);
        }
    }

    let mut event_names = HashSet::new();
    for (event_index, event) in stage.events.iter().enumerate() {
        let event_path = format!("{path}.events[{event_index}]");
        if !event_names.insert(event.event) {
            validation.error(
                &event_path,
                "duplicate_event",
                format!(
                    "event {:?} is declared more than once",
                    event.event.as_str()
                ),
            );
        }
        if lua {
            if let Err(error) = lua::validate_chunk(&event.action) {
                validation.error(
                    format!("{event_path}.action"),
                    "invalid_lua",
                    format!("event Lua does not compile: {error}"),
                );
            }
        } else if let Some(compiled) = compile_stage_action(
            &event.action,
            &script_scope,
            is_known,
            EventAccess::Event(event.event.field_set()),
            format!("{event_path}.action"),
            validation,
        ) {
            scripts.reads.extend(compiled.0);
            scripts.writes.extend(compiled.1);
        }
    }

    for (effect_index, effect) in stage.created.iter().enumerate() {
        let effect_path = format!("{path}.created[{effect_index}]");
        match effect {
            CreatedEffect::SetState(TaskState::Completed) => validation.error(
                format!("{effect_path}.set_state"),
                "set_state_completed",
                "set_state cannot set completed; use a transition to ended",
            ),
            CreatedEffect::SetState(_) => {}
            CreatedEffect::CreateChild(child) => {
                let child_path = format!("{effect_path}.create_child");
                if !is_valid_key(&child.workflow) {
                    validation.error(
                        format!("{child_path}.workflow"),
                        "invalid_workflow_id",
                        format!(
                            "workflow id {:?} must match [a-z][a-z0-9_]*",
                            child.workflow
                        ),
                    );
                } else if !is_known(&child.workflow) {
                    validation.error(
                        format!("{child_path}.workflow"),
                        "unknown_child_workflow",
                        format!(
                            "create_child references unknown workflow {:?}",
                            child.workflow
                        ),
                    );
                }
                child.title.validate(
                    is_known,
                    &format!("{child_path}.title"),
                    &mut validation.errors,
                );
            }
        }
    }

    let mut transition_reads = Vec::new();
    if lua {
        if !stage.transitions.is_empty() {
            validation.error(
                format!("{path}.transitions"),
                "transitions_in_lua_workflow",
                "Lua workflows move with enter(...); declarative transitions are not allowed",
            );
        }
        for (action_index, action) in stage.actions.iter().enumerate() {
            let action_path = format!("{path}.actions[{action_index}]");
            if action.when.trim().is_empty() {
                validation.error(
                    format!("{action_path}.when"),
                    "empty_action_condition",
                    "action condition must not be empty",
                );
            } else if let Err(error) = lua::validate_expression(&action.when) {
                validation.error(
                    format!("{action_path}.when"),
                    "invalid_lua",
                    format!("action condition does not compile: {error}"),
                );
            }
            if let Err(error) = lua::validate_chunk(&action.run) {
                validation.error(
                    format!("{action_path}.run"),
                    "invalid_lua",
                    format!("action Lua does not compile: {error}"),
                );
            }
        }
    } else {
        for (transition_index, transition) in stage.transitions.iter().enumerate() {
            let transition_path = format!("{path}.transitions[{transition_index}]");
            if transition.on.trim().is_empty() {
                validation.error(
                    format!("{transition_path}.on"),
                    "invalid_transition_on",
                    "on must be a non-empty boolean expression",
                );
            } else if let Some(reads) = compile_stage_condition(
                &transition.on,
                &script_scope,
                is_known,
                format!("{transition_path}.on"),
                validation,
            ) {
                transition_reads.push((transition_index, reads.clone()));
                scripts.reads.extend(reads);
            }
            if !transition.action.trim().is_empty()
                && let Some(compiled) = compile_stage_action(
                    &transition.action,
                    &script_scope,
                    is_known,
                    EventAccess::Condition,
                    format!("{transition_path}.action"),
                    validation,
                )
            {
                scripts.reads.extend(compiled.0);
                scripts.writes.extend(compiled.1);
            }
            if transition.to != ENDED_STAGE && !stage_names.contains(transition.to.as_str()) {
                validation.error(
                    format!("{transition_path}.to"),
                    "unknown_stage",
                    format!(
                        "transition target {:?} is not a declared stage or {ENDED_STAGE:?}",
                        transition.to
                    ),
                );
            }
        }

        // `unused_variable`: never read by any action or `on` in this stage.
        for name in stage.vars.keys() {
            if !scripts.reads.contains(name) {
                validation.warning(
                    format!("{path}.vars.{name}"),
                    "unused_variable",
                    format!("variable {name:?} is never read by any action or on"),
                );
            }
        }

        let stage_writes = scripts.writes.clone();
        for (transition_index, reads) in &transition_reads {
            if reads.is_empty() || reads.iter().any(|name| stage_writes.contains(name)) {
                continue;
            }
            scripts.never_triggered.push((
                format!("{path}.transitions[{transition_index}].on"),
                reads.clone(),
                stage_writes.clone(),
            ));
        }
    }

    scripts
}

#[derive(Default)]
struct StageScripts {
    reads: BTreeSet<String>,
    writes: BTreeSet<String>,
    never_triggered: Vec<(String, BTreeSet<String>, BTreeSet<String>)>,
}

fn validate_var(name: &str, spec: &VarSpec, path: &str, validation: &mut Validation) {
    if !is_valid_key(name) {
        validation.error(
            path,
            "invalid_variable_name",
            format!("variable name {name:?} must match [a-z][a-z0-9_]*"),
        );
    }
    if is_reserved(name) {
        validation.error(
            path,
            "script_reserved_name",
            format!("variable name {name:?} is a reserved word"),
        );
    }
    if !is_valid_display_name(&spec.display_name) {
        validation.error(
            format!("{path}.display_name"),
            "invalid_display_name",
            format!("display_name must be non-empty and at most {MAX_DISPLAY_NAME_LEN} characters"),
        );
    }
    if let Some(initial) = &spec.initial
        && !initial_matches(spec.var_type, initial)
    {
        validation.error(
            format!("{path}.initial"),
            "initial_variable_type",
            format!(
                "initial value does not match variable type {}",
                var_type_name(spec.var_type)
            ),
        );
    }
}

fn initial_matches(var_type: VarType, initial: &InitialValue) -> bool {
    matches!(
        (var_type, initial),
        (VarType::Bool, InitialValue::Bool(_))
            | (VarType::Int, InitialValue::Int(_))
            | (VarType::String, InitialValue::String(_))
    )
}

fn var_type_name(var_type: VarType) -> &'static str {
    match var_type {
        VarType::Bool => "bool",
        VarType::String => "string",
        VarType::Int => "int",
        VarType::ActorSet => "actor_set",
    }
}

fn validate_operation(
    operation: &OperationSpec,
    path: &str,
    active_roles: &HashSet<&str>,
    validation: &mut Validation,
) {
    if !is_valid_key(&operation.name) {
        validation.error(
            format!("{path}.name"),
            "invalid_operation",
            format!(
                "operation name {:?} must match [a-z][a-z0-9_]*",
                operation.name
            ),
        );
    }
    if !is_valid_display_name(&operation.display_name) {
        validation.error(
            format!("{path}.display_name"),
            "invalid_display_name",
            format!("display_name must be non-empty and at most {MAX_DISPLAY_NAME_LEN} characters"),
        );
    }
    if !is_valid_description(&operation.description) {
        validation.error(
            format!("{path}.description"),
            "invalid_description",
            format!("description must be non-empty and at most {MAX_DESCRIPTION_LEN} characters"),
        );
    }
    if operation.roles.is_empty() {
        validation.error(
            format!("{path}.roles"),
            "empty_operation_roles",
            "an operation must declare at least one role",
        );
    }
    for (role_index, role) in operation.roles.iter().enumerate() {
        if !active_roles.contains(role.as_str()) {
            validation.error(
                format!("{path}.roles[{role_index}]"),
                "operation_role_not_active",
                format!("operation role {role:?} is not an active role of this stage"),
            );
        }
    }
}

fn compile_stage_action(
    source: &str,
    script_scope: &StageScriptScope<'_>,
    is_known: &dyn Fn(&str) -> bool,
    event: EventAccess,
    path: String,
    validation: &mut Validation,
) -> Option<(BTreeSet<String>, BTreeSet<String>)> {
    let known = |workflow: &str| is_known(workflow);
    match compile_action(source, &script_scope.scope(&known, event)) {
        Ok(compiled) => Some((compiled.reads, compiled.writes)),
        Err(issues) => {
            report_script_issues(issues, path, validation);
            None
        }
    }
}

fn compile_stage_condition(
    source: &str,
    script_scope: &StageScriptScope<'_>,
    is_known: &dyn Fn(&str) -> bool,
    path: String,
    validation: &mut Validation,
) -> Option<BTreeSet<String>> {
    let known = |workflow: &str| is_known(workflow);
    let scope = script_scope.scope(&known, EventAccess::Condition);
    match compile_condition(source, &scope) {
        Ok(compiled) => Some(compiled.reads),
        Err(issues) => {
            report_script_issues(issues, path, validation);
            None
        }
    }
}

fn report_script_issues(issues: Vec<ScriptIssue>, path: String, validation: &mut Validation) {
    for issue in issues {
        validation.error(path.clone(), issue.code, issue.message);
    }
}

fn add_warnings(body: &WorkflowBody, initial: Option<&str>, validation: &mut Validation) {
    // A stage is entered from three places, and all three are stage references the definition
    // declares: a transition's `to`, a stage's `reject_to` (a human rejection re-enters it) and
    // a stage's `retry_to` (a retry re-enters it, `runtime` calls `enter_stage` for both).
    // Counting only `transitions[].to` reported a stage that is reachable *only* through a
    // retry or a rejection - the usual shape of a rework stage - as `unreachable_stage`, and
    // the publish warnings are the only feedback an author gets about a stage being wired up.
    let mut incoming: HashSet<&str> = HashSet::new();
    for stage in &body.stages {
        for transition in &stage.transitions {
            incoming.insert(transition.to.as_str());
        }
        for target in [stage.reject_to.as_deref(), stage.retry_to.as_deref()]
            .into_iter()
            .flatten()
        {
            if target != ENDED_STAGE {
                incoming.insert(target);
            }
        }
    }

    let mut roles_in_play: HashSet<&str> = HashSet::new();
    for (index, stage) in body.stages.iter().enumerate() {
        for role in &stage.active_roles {
            roles_in_play.insert(role.as_str());
        }
        if initial.is_some()
            && initial != Some(stage.name.as_str())
            && !incoming.contains(stage.name.as_str())
        {
            validation.warning(
                format!("stages[{index}]"),
                "unreachable_stage",
                format!("stage {:?} is not reachable from initial_stage", stage.name),
            );
        }
        if stage.transitions.is_empty() {
            validation.warning(
                format!("stages[{index}]"),
                "dead_end_stage",
                format!("stage {:?} has no transition", stage.name),
            );
        }
        if !stage.operations.is_empty() && stage.active_roles.is_empty() {
            validation.warning(
                format!("stages[{index}]"),
                "operations_without_actors",
                "stage declares operations but no active_roles, so nobody can send them",
            );
        }
    }

    for (index, role) in body.roles.iter().enumerate() {
        if !roles_in_play.contains(role.name.as_str()) {
            validation.warning(
                format!("roles[{index}]"),
                "unused_role",
                format!("role {:?} is declared but never active", role.name),
            );
        }
    }
}

fn is_valid_display_name(value: &str) -> bool {
    !value.trim().is_empty() && value.chars().count() <= MAX_DISPLAY_NAME_LEN
}

fn is_valid_description(value: &str) -> bool {
    !value.trim().is_empty() && value.chars().count() <= MAX_DESCRIPTION_LEN
}

pub(crate) fn is_valid_key(value: &str) -> bool {
    let mut chars = value.chars();
    matches!(chars.next(), Some(first) if first.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}
