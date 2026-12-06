//! The sandboxed Lua action runtime used by [`LUA_SCHEMA_VERSION`](super::ast::LUA_SCHEMA_VERSION).
//!
//! One Lua state is built per action and dropped before the caller awaits
//! anything. The state has no standard libraries, no I/O and no clock. The only
//! mutable workflow state is the `vars` table; the only way to leave a stage is
//! `enter("stage")`.

use crate::script::{EventData, VariableValue};
use crate::{ChildState, TaskState};
use mlua::{Lua, LuaOptions, StdLib, Value as LuaValue};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use uuid::Uuid;

#[derive(Debug, Clone, Default)]
pub struct ChildCounts {
    pub all: i64,
    pub active: i64,
    pub failed: i64,
    pub abandoned: i64,
}

#[derive(Debug, Clone)]
pub struct LuaContext<'a> {
    pub task_id: Uuid,
    pub task_title: &'a str,
    pub task_state: &'a str,
    pub task_stage: &'a str,
    pub variables: BTreeMap<String, VariableValue>,
    pub active_actors: BTreeMap<String, Vec<Uuid>>,
    pub child_counts: BTreeMap<String, ChildCounts>,
    pub children: &'a [ChildState],
    pub event: Option<EventData<'a>>,
}

#[derive(Debug, Clone, Default)]
pub struct LuaOutcome {
    pub variables: BTreeMap<String, VariableValue>,
    pub transition: Option<String>,
}

/// Count the task's children by workflow and filter. The Lua runtime cannot
/// await a database query, so counts come from the aggregate snapshot this
/// mutation already read.
pub fn child_counts(children: &[ChildState]) -> BTreeMap<String, ChildCounts> {
    let mut counts: BTreeMap<String, ChildCounts> = BTreeMap::new();
    for child in children {
        let entry = counts
            .entry(child.workflow.as_str().to_owned())
            .or_default();
        entry.all += 1;
        if matches!(child.state, TaskState::Pending | TaskState::InProgress) {
            entry.active += 1;
        }
        if child.state == TaskState::Failed {
            entry.failed += 1;
        }
        if child.state == TaskState::Completed
            && child
                .result
                .as_ref()
                .is_some_and(|result| result.as_str() == "abandoned")
        {
            entry.abandoned += 1;
        }
    }
    counts
}

/// Compile a Lua statement chunk without running it.
pub fn validate_chunk(source: &str) -> Result<(), String> {
    let lua = Lua::new_with(StdLib::NONE, LuaOptions::default())
        .map_err(|error| format!("cannot create Lua state: {error}"))?;
    lua.load(source)
        .into_function()
        .map(|_| ())
        .map_err(|error| error.to_string())
}

/// Compile a Lua expression by wrapping it in `return (...)`.
pub fn validate_expression(source: &str) -> Result<(), String> {
    validate_chunk(&format!("return ({source})"))
}

/// Run one Lua chunk and return the variables it left behind plus the stage it
/// asked to enter, if any.
pub fn run_lua(source: &str, context: LuaContext<'_>) -> Result<LuaOutcome, String> {
    let lua = Lua::new_with(StdLib::NONE, LuaOptions::default())
        .map_err(|error| format!("cannot create Lua state: {error}"))?;
    let globals = lua.globals();

    let vars = lua.create_table().map_err(lua_error)?;
    for (name, value) in &context.variables {
        vars.set(name.as_str(), lua_value(&lua, value)?)
            .map_err(lua_error)?;
    }
    globals.set("vars", vars.clone()).map_err(lua_error)?;

    let task = lua.create_table().map_err(lua_error)?;
    task.set("id", context.task_id.to_string())
        .map_err(lua_error)?;
    task.set("title", context.task_title).map_err(lua_error)?;
    task.set("state", context.task_state).map_err(lua_error)?;
    task.set("stage", context.task_stage).map_err(lua_error)?;
    globals.set("task", task).map_err(lua_error)?;

    let event = lua.create_table().map_err(lua_error)?;
    if let Some(data) = &context.event {
        set_event(&event, data).map_err(lua_error)?;
    }
    globals.set("event", event).map_err(lua_error)?;

    let children = lua.create_table().map_err(lua_error)?;
    for (index, child) in context.children.iter().enumerate() {
        let row = lua.create_table().map_err(lua_error)?;
        row.set("id", child.task_id.to_string())
            .map_err(lua_error)?;
        row.set("workflow", child.workflow.as_str())
            .map_err(lua_error)?;
        row.set("state", child.state.as_str()).map_err(lua_error)?;
        row.set(
            "result",
            child.result.as_ref().map(|result| result.as_str()),
        )
        .map_err(lua_error)?;
        children.set(index + 1, row).map_err(lua_error)?;
    }
    globals.set("children", children).map_err(lua_error)?;

    let target: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
    let enter_target = Rc::clone(&target);
    let enter = lua
        .create_function(move |_, stage: String| {
            let mut target = enter_target.borrow_mut();
            if target.is_some() {
                return Err(mlua::Error::RuntimeError(
                    "enter() may only be called once".to_owned(),
                ));
            }
            *target = Some(stage);
            Ok(())
        })
        .map_err(lua_error)?;
    globals.set("enter", enter).map_err(lua_error)?;

    let actors = context.active_actors.clone();
    let active_actors = lua
        .create_function(move |lua, role: String| {
            let table = lua.create_table()?;
            for (index, account) in actors.get(&role).into_iter().flatten().enumerate() {
                table.set(index + 1, account.to_string())?;
            }
            Ok(table)
        })
        .map_err(lua_error)?;
    globals
        .set("active_actors", active_actors)
        .map_err(lua_error)?;

    let counts = context.child_counts.clone();
    let count_functions: [CountFunction; 4] = [
        ("count_children", all_children),
        ("count_active_children", active_children),
        ("count_failed_children", failed_children),
        ("count_abandoned_children", abandoned_children),
    ];
    for (name, pick) in count_functions {
        let counts = counts.clone();
        // No workflow argument counts every child of the task; the argument
        // narrows the count to one workflow.
        let function = lua
            .create_function(move |_, workflow: Option<String>| match workflow {
                Some(workflow) => Ok(counts.get(&workflow).map(pick).unwrap_or(0)),
                None => Ok(counts.values().map(pick).sum()),
            })
            .map_err(lua_error)?;
        globals.set(name, function).map_err(lua_error)?;
    }

    let add_actor = lua
        .create_function(|_lua, (set, actor): (mlua::Table, String)| {
            let mut found = false;
            for value in set.sequence_values::<String>() {
                if value? == actor {
                    found = true;
                    break;
                }
            }
            if !found {
                let next = set.raw_len() + 1;
                set.set(next, actor)?;
            }
            Ok(())
        })
        .map_err(lua_error)?;
    globals.set("add_actor", add_actor).map_err(lua_error)?;

    lua.load(source)
        .exec()
        .map_err(|error| format!("Lua action failed: {error}"))?;

    let mut variables = BTreeMap::new();
    for (name, expected) in context.variables.clone() {
        let value = vars.get::<LuaValue>(name.as_str()).map_err(lua_error)?;
        variables.insert(
            name.clone(),
            from_lua_value(name.as_str(), &value, &expected)?,
        );
    }

    let transition = target.borrow_mut().take();
    if transition.as_deref().is_some_and(str::is_empty) {
        return Err("enter() requires a stage name".to_owned());
    }

    Ok(LuaOutcome {
        variables,
        transition,
    })
}

/// One Lua global that answers one of the child counts for a workflow name.
type CountFunction = (&'static str, fn(&ChildCounts) -> i64);

fn all_children(counts: &ChildCounts) -> i64 {
    counts.all
}

fn active_children(counts: &ChildCounts) -> i64 {
    counts.active
}

fn failed_children(counts: &ChildCounts) -> i64 {
    counts.failed
}

fn abandoned_children(counts: &ChildCounts) -> i64 {
    counts.abandoned
}

fn set_event(table: &mlua::Table, event: &EventData<'_>) -> mlua::Result<()> {
    match event {
        EventData::Operation { actor } => {
            table.set("actor", actor.to_string())?;
        }
        EventData::TaskCreated => {}
        EventData::TaskStateChanged { state } => {
            table.set("state", *state)?;
        }
        EventData::ChildCreated {
            id,
            workflow,
            title,
        } => {
            let child = table;
            child.set("id", *id)?;
            child.set("workflow", *workflow)?;
            child.set("title", *title)?;
        }
        EventData::ChildStateChanged {
            id,
            workflow,
            state,
            result,
        } => {
            table.set("id", *id)?;
            table.set("workflow", *workflow)?;
            table.set("state", *state)?;
            table.set("result", result.map(str::to_owned))?;
        }
    }
    Ok(())
}

fn lua_value(lua: &Lua, value: &VariableValue) -> Result<LuaValue, String> {
    match value {
        VariableValue::Bool(value) => Ok(LuaValue::Boolean(*value)),
        VariableValue::Int(value) => Ok(LuaValue::Integer(*value)),
        VariableValue::String(value) => Ok(LuaValue::String(
            lua.create_string(value).map_err(lua_error)?,
        )),
        VariableValue::ActorSet(values) => {
            let table = lua.create_table().map_err(lua_error)?;
            for (index, account) in values.iter().enumerate() {
                table
                    .set(index + 1, account.to_string())
                    .map_err(lua_error)?;
            }
            Ok(LuaValue::Table(table))
        }
    }
}

fn from_lua_value(
    name: &str,
    value: &LuaValue,
    expected: &VariableValue,
) -> Result<VariableValue, String> {
    match expected {
        VariableValue::Bool(_) => value
            .as_boolean()
            .map(VariableValue::Bool)
            .ok_or_else(|| format!("variable `{name}` must be boolean")),
        VariableValue::Int(_) => value
            .as_integer()
            .map(VariableValue::Int)
            .ok_or_else(|| format!("variable `{name}` must be an integer")),
        VariableValue::String(_) => value
            .as_string()
            .map(|value| VariableValue::String(value.to_string_lossy().to_string()))
            .ok_or_else(|| format!("variable `{name}` must be a string")),
        VariableValue::ActorSet(_) => {
            let table = value
                .as_table()
                .ok_or_else(|| format!("variable `{name}` must be an actor set"))?;
            let mut accounts = BTreeSet::new();
            for value in table.sequence_values::<String>() {
                let account = value.map_err(lua_error)?;
                accounts.insert(account.parse::<Uuid>().map_err(|error| {
                    format!("variable `{name}` contains an invalid account: {error}")
                })?);
            }
            Ok(VariableValue::ActorSet(accounts))
        }
    }
}

fn lua_error(error: mlua::Error) -> String {
    error.to_string()
}
