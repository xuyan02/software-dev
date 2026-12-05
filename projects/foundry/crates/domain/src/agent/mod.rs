//! Agent definitions, bindings, process status and task-dispatch read models.
//!
//! The module is split by change reason: the managed definition
//! ([`definition`]), role bindings ([`binding`]), the process registry
//! ([`process`]), the task-dispatch read models ([`task_view`]) and the command
//! DTOs ([`command`]). Everything is re-exported here so callers keep using
//! `crate::AgentDefinition` and friends.

mod binding;
mod command;
mod control;
mod definition;
mod process;
mod task_view;

pub use binding::AgentBinding;
pub use command::{
    AssignAgentToTask, CreateAgentBinding, CreateAgentDefinition, CreateAgentFromTemplate,
};
pub use control::{AgentdCommand, AgentdReply};
pub use definition::{AgentDefinition, AgentTemplateView};
pub use process::{AgentOverview, AgentProcess};
pub use task_view::{AssignedAgentView, ReadyTaskRoleView, ReadyTaskView};
