use crate::{RoleSpec, TaskState};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use super::title::TitleTemplate;
use crate::script::{EventFieldSet, VarType, VariableValue};

/// The only AST schema version this interpreter understands.
pub const SCHEMA_VERSION: u32 = 1;

/// The reserved target that completes a task. It is a virtual stage: it is
/// never declared in `stages` and never becomes the task's current stage.
pub const ENDED_STAGE: &str = "ended";

/// The reserved task variable that carries the completion result. It is
/// readable and writable from every script, and is copied to `task.result`
/// when a transition targets [`ENDED_STAGE`].
pub const RESULT_VARIABLE: &str = "result";

/// The declarative body of one published workflow version.
///
/// The AST is the source of truth: a flowchart is a projection of it, never a
/// second representation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowBody {
    pub schema_version: u32,
    #[serde(default)]
    pub roles: Vec<RoleSpec>,
    /// Task variables. They are initialized when the task is created and
    /// survive stage changes.
    #[serde(default)]
    pub vars: BTreeMap<String, VarSpec>,
    #[serde(default)]
    pub initial_stage: Option<String>,
    #[serde(default)]
    pub stages: Vec<WorkflowStage>,
}

impl WorkflowBody {
    /// The stage with this name, when the body declares it.
    pub fn stage(&self, name: &str) -> Option<&WorkflowStage> {
        self.stages.iter().find(|stage| stage.name == name)
    }

    /// The stage `retry` returns to from `current`: that stage's `retry_to`.
    ///
    /// `None` means the workflow does not name a stage to go back to (a platform
    /// `failed`), and `retry` keeps the current stage. A stage name is never
    /// invented here: a target the body does not declare is an error, not a
    /// default.
    pub fn retry_target(&self, current: Option<&str>) -> Option<&str> {
        current
            .and_then(|current| self.stage(current))
            .and_then(|stage| stage.retry_to.as_deref())
    }

    /// The stage a platform-level `reject` returns to from `current`: that
    /// stage's `reject_to`, or the initial stage when the stage does not name one.
    pub fn reject_target(&self, current: Option<&str>) -> Option<&str> {
        current
            .and_then(|current| self.stage(current))
            .and_then(|stage| stage.reject_to.as_deref())
            .or(self.initial_stage.as_deref())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowStage {
    pub name: String,
    #[serde(default)]
    pub active_roles: Vec<String>,
    #[serde(default)]
    pub vars: BTreeMap<String, VarSpec>,
    #[serde(default)]
    pub operations: Vec<OperationSpec>,
    #[serde(default)]
    pub events: Vec<EventSpec>,
    /// Effects executed on every entry into this stage.
    #[serde(default)]
    pub created: Vec<CreatedEffect>,
    #[serde(default)]
    pub transitions: Vec<TransitionSpec>,
    /// Stage to enter when a platform-level human rejection is sent from this
    /// stage. Falls back to the workflow's initial stage when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reject_to: Option<String>,
    /// Stage to enter when a retry is requested from this stage. Only failure
    /// stages declare it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_to: Option<String>,
}

impl WorkflowStage {
    pub fn var_types(&self) -> BTreeMap<String, VarType> {
        self.vars
            .iter()
            .map(|(name, spec)| (name.clone(), spec.var_type))
            .collect()
    }

    /// A stage that declares `retry_to` and offers nothing to do is a workflow's failure
    /// stage: no role to activate, no operation to send, no transition to evaluate. Entering
    /// it is what sets the task to [`TaskState::Failed`](crate::TaskState), and the only exits
    /// from it are the platform commands `retry` and `abandon`.
    ///
    /// The shape is the definition's, not the runtime's: `enter_stage` decides "this entry is
    /// a failure" with it, and the publish check refuses a `retry_to` that points at a stage
    /// that fails on entry ([`Self::fails_on_entry`]), this shape or one whose `created` sets
    /// `failed`.
    pub fn is_failure_stage(&self) -> bool {
        self.retry_to.is_some()
            && self.operations.is_empty()
            && self.active_roles.is_empty()
            && self.transitions.is_empty()
    }

    /// Whether entering this stage is what puts the task into [`TaskState::Failed`]
    /// ([`TaskState`]: crate::TaskState): it is a failure stage, or one of its entry effects
    /// sets the state to `failed`.
    ///
    /// `retry` needs this answer before it enters the stage: it runs after a task is already
    /// `Failed`, so the state after the entry cannot tell "this entry decided the failure"
    /// apart from "the state it came in with".
    pub fn fails_on_entry(&self) -> bool {
        self.is_failure_stage()
            || self
                .created
                .iter()
                .any(|effect| matches!(effect, CreatedEffect::SetState(TaskState::Failed)))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VarSpec {
    #[serde(rename = "type")]
    pub var_type: VarType,
    pub display_name: String,
    /// The value a variable starts with. Absent means the type's default.
    /// `actor_set` variables always start empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial: Option<InitialValue>,
    /// Task variables only: reset to the declared initial value when `retry` starts a
    /// new round. Failure exits read task-level progress counters (`blocked_rounds`,
    /// `resubmit_rounds`); a counter that keeps the budget it already spent makes every
    /// retried round fail again on its first step. Stage variables are re-initialized on
    /// entry, so declaring it there is a validation error.
    #[serde(default, skip_serializing_if = "is_false")]
    pub reset_on_retry: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

impl VarSpec {
    pub fn initial_value(&self) -> VariableValue {
        match (&self.initial, self.var_type) {
            (Some(InitialValue::Bool(value)), VarType::Bool) => VariableValue::Bool(*value),
            (Some(InitialValue::Int(value)), VarType::Int) => VariableValue::Int(*value),
            (Some(InitialValue::String(value)), VarType::String) => {
                VariableValue::String(value.clone())
            }
            _ => self.var_type.default_value(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum InitialValue {
    Bool(bool),
    Int(i64),
    String(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperationSpec {
    pub name: String,
    pub display_name: String,
    pub description: String,
    #[serde(default)]
    pub roles: Vec<String>,
    #[serde(default)]
    pub action: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventSpec {
    pub event: EventKind,
    #[serde(default)]
    pub action: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum EventKind {
    #[serde(rename = "task.created")]
    TaskCreated,
    #[serde(rename = "task.state_changed")]
    TaskStateChanged,
    #[serde(rename = "child.created")]
    ChildCreated,
    #[serde(rename = "child.state_changed")]
    ChildStateChanged,
}

impl EventKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::TaskCreated => "task.created",
            Self::TaskStateChanged => "task.state_changed",
            Self::ChildCreated => "child.created",
            Self::ChildStateChanged => "child.state_changed",
        }
    }

    pub fn field_set(self) -> EventFieldSet {
        match self {
            Self::TaskCreated => EventFieldSet::None,
            Self::TaskStateChanged => EventFieldSet::TaskStateChanged,
            Self::ChildCreated => EventFieldSet::ChildCreated,
            Self::ChildStateChanged => EventFieldSet::ChildStateChanged,
        }
    }
}

/// An effect executed when a stage is entered. Externally tagged:
/// `{"set_state": "in_progress"}`, `{"create_child": {...}}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CreatedEffect {
    SetState(TaskState),
    CreateChild(CreateChild),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateChild {
    pub workflow: String,
    pub title: TitleTemplate,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransitionSpec {
    pub on: String,
    /// Executed after `on` matched and before entering `to`.
    #[serde(default)]
    pub action: String,
    /// A declared stage name, or [`ENDED_STAGE`].
    pub to: String,
}
