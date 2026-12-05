//! Runtime process registry: one row per supervised agent process.

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentProcess {
    pub agent_definition_id: Uuid,
    pub agent_name: String,
    pub status: String,
    pub pid: Option<i32>,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub heartbeat_at: Option<OffsetDateTime>,
    pub last_error: Option<String>,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub started_at: Option<OffsetDateTime>,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub stopped_at: Option<OffsetDateTime>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AgentOverview {
    pub definitions: Vec<super::AgentDefinition>,
    pub bindings: Vec<super::AgentBinding>,
    pub processes: Vec<AgentProcess>,
}
