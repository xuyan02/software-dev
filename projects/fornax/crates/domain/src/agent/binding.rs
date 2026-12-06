//! Bindings attach an agent definition to a project workflow role.

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentBinding {
    pub id: Uuid,
    pub project_id: Uuid,
    pub project_name: String,
    pub workflow_id: String,
    pub role: String,
    pub agent_definition_id: Uuid,
    pub agent_name: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}
