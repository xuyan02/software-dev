//! Command DTOs for the agent use cases.

use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct CreateAgentDefinition {
    pub name: String,
    pub account_handle: String,
    pub role: String,
    pub project_id: Uuid,
    pub model_base_url: String,
    pub model_name: String,
    pub api_key_env: String,
    pub system_prompt: String,
    pub tools: Vec<String>,
    pub shell: bool,
    pub skills: Vec<String>,
    pub enabled: bool,
}

#[derive(Debug, Clone)]
pub struct CreateAgentFromTemplate {
    pub task_id: Uuid,
    /// Workflow role expected by the task, in `workflow_id:role` form.
    pub role: String,
    pub template_id: String,
}

#[derive(Debug, Clone)]
pub struct AssignAgentToTask {
    pub task_id: Uuid,
    pub role: String,
    pub agent_definition_id: Uuid,
}

#[derive(Debug, Clone)]
pub struct CreateAgentBinding {
    pub project_id: Uuid,
    pub workflow_id: String,
    pub role: String,
    pub agent_definition_id: Uuid,
}
