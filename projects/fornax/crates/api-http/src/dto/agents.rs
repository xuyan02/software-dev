//! Agent dispatch.

use fornax_domain::AssignAgentToTask;
use serde::Deserialize;

#[derive(Debug, Deserialize)]
pub struct AssignAgentRequest {
    pub task_id: uuid::Uuid,
    pub role: String,
    pub agent_definition_id: uuid::Uuid,
}

impl AssignAgentRequest {
    pub fn into_command(self) -> AssignAgentToTask {
        AssignAgentToTask {
            task_id: self.task_id,
            role: self.role,
            agent_definition_id: self.agent_definition_id,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct AgentListQuery {
    pub project_id: Option<uuid::Uuid>,
}
