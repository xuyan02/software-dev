//! Task-dispatch read models: which roles a task needs and who fills them.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// A task with the roles that must be bound before it starts.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReadyTaskView {
    pub project_id: Uuid,
    pub project_name: String,
    pub task_id: Uuid,
    pub title: String,
    pub description: String,
    pub workflow: String,
    pub stage: String,
    pub input: serde_json::Value,
    pub roles: Vec<ReadyTaskRoleView>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReadyTaskRoleView {
    /// Local role name, unique within the task.
    pub name: String,
    pub kind: crate::task::workflow::RoleKind,
    /// Agent workflow for agent roles; human identity for human roles.
    pub assignment: String,
    /// The agent currently assigned to this role, if any.
    pub agent: Option<AssignedAgentView>,
    /// The human account currently bound to this role, if any.
    pub actor: Option<Uuid>,
    /// Human accounts eligible for this role. Only the project creator is
    /// considered today.
    pub candidates: Vec<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssignedAgentView {
    pub agent_definition_id: Uuid,
    pub name: String,
    pub enabled: bool,
}
