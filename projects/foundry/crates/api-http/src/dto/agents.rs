//! Agent dispatch.

use serde::Deserialize;
// ---------------------------------------------------------------------------
// Agent dispatch
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct CreateAgentFromTemplateRequest {
    pub task_id: uuid::Uuid,
    pub role: String,
    pub template_id: String,
}

impl CreateAgentFromTemplateRequest {
    pub fn into_command(self) -> foundry_domain::CreateAgentFromTemplate {
        foundry_domain::CreateAgentFromTemplate {
            task_id: self.task_id,
            role: self.role,
            template_id: self.template_id,
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct AssignAgentRequest {
    pub task_id: uuid::Uuid,
    pub role: String,
    pub agent_definition_id: uuid::Uuid,
}

impl AssignAgentRequest {
    pub fn into_command(self) -> foundry_domain::AssignAgentToTask {
        foundry_domain::AssignAgentToTask {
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

#[derive(Debug, Default, Deserialize)]
pub struct AgentTemplateQuery {
    #[serde(default)]
    pub role: Option<String>,
}
