//! The language surface every stage shares: what a stage variable holds, what a script may read
//! from its trigger, and what compiling one returns.
//!
//! These are the types a caller outside `script` names - the definition AST builds a
//! `ScriptScope`, the validator reports a `ScriptIssue`, the interpreter runs a `CompiledAction` -
//! which is why they live here instead of in the stage that happens to see them first.

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

use super::ast::{Expression, Statement};

/// The value type of a stage variable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VarType {
    Bool,
    String,
    Int,
    ActorSet,
}

impl VarType {
    pub fn default_value(self) -> VariableValue {
        match self {
            Self::Bool => VariableValue::Bool(false),
            Self::String => VariableValue::String(String::new()),
            Self::Int => VariableValue::Int(0),
            Self::ActorSet => VariableValue::ActorSet(BTreeSet::new()),
        }
    }
}

/// A persisted stage variable value.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum VariableValue {
    Bool(bool),
    String(String),
    Int(i64),
    ActorSet(BTreeSet<Uuid>),
}

impl VariableValue {
    pub fn var_type(&self) -> VarType {
        match self {
            Self::Bool(_) => VarType::Bool,
            Self::String(_) => VarType::String,
            Self::Int(_) => VarType::Int,
            Self::ActorSet(_) => VarType::ActorSet,
        }
    }
}

impl Serialize for VariableValue {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Bool(value) => serializer.serialize_bool(*value),
            Self::String(value) => serializer.serialize_str(value),
            Self::Int(value) => serializer.serialize_i64(*value),
            Self::ActorSet(values) => values
                .iter()
                .map(|value| value.to_string())
                .collect::<Vec<_>>()
                .serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for VariableValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        match value {
            serde_json::Value::Bool(value) => Ok(Self::Bool(value)),
            serde_json::Value::String(value) => Ok(Self::String(value)),
            serde_json::Value::Number(number) => number
                .as_i64()
                .map(Self::Int)
                .ok_or_else(|| serde::de::Error::custom("variable integer is out of range")),
            serde_json::Value::Array(values) => values
                .into_iter()
                .map(|value| {
                    value
                        .as_str()
                        .ok_or_else(|| serde::de::Error::custom("actor set must contain strings"))?
                        .parse::<Uuid>()
                        .map_err(|error| serde::de::Error::custom(error.to_string()))
                })
                .collect::<Result<BTreeSet<_>, _>>()
                .map(Self::ActorSet),
            _ => Err(serde::de::Error::custom(
                "variable must be a boolean, integer, string or actor set",
            )),
        }
    }
}
/// Which trigger's event fields a script may read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventAccess {
    /// `on`: no event data at all.
    Condition,
    /// An operation action: only `event.actor`.
    Operation,
    /// An event action: the fields published by that event.
    Event(EventFieldSet),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventFieldSet {
    None,
    TaskStateChanged,
    ChildCreated,
    ChildStateChanged,
}

/// A compile-time view of the stage in which a script runs.
pub struct ScriptScope<'a> {
    pub variables: &'a BTreeMap<String, VarType>,
    pub roles: &'a [String],
    pub active_roles: &'a [String],
    pub known_workflow: &'a dyn Fn(&str) -> bool,
    pub event: EventAccess,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptIssue {
    pub code: &'static str,
    pub message: String,
    pub line: usize,
    pub column: usize,
}

impl ScriptIssue {
    pub(super) fn new(
        code: &'static str,
        line: usize,
        column: usize,
        message: impl Into<String>,
    ) -> Self {
        Self {
            code,
            message: format!("line {line}, column {column}: {}", message.into()),
            line,
            column,
        }
    }
}

#[derive(Debug, Clone)]
pub struct CompiledAction {
    pub(super) statements: Vec<Statement>,
    pub reads: BTreeSet<String>,
    pub writes: BTreeSet<String>,
}

#[derive(Debug, Clone)]
pub struct CompiledExpression {
    pub(super) expression: Expression,
    pub reads: BTreeSet<String>,
}

/// The reserved words of the language. Variables may not use these names.
pub const RESERVED: &[&str] = &[
    "if",
    "else",
    "add",
    "to",
    "and",
    "or",
    "not",
    "true",
    "false",
    "null",
    "task",
    "event",
    "active_actors",
    "count_children",
    "count_active_children",
    "count_failed_children",
    "count_abandoned_children",
    "create_issue",
    "result",
];

pub fn is_reserved(name: &str) -> bool {
    RESERVED.contains(&name)
}
