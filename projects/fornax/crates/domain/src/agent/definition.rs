//! Managed agent configuration: one definition per supervised agent.

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

/// The managed configuration of one agent: the account it acts as, the model it
/// calls, its prompt and the tool list recorded for it (recorded, not a filter).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentDefinition {
    pub id: Uuid,
    pub name: String,
    pub account_id: Uuid,
    pub account_handle: String,
    /// Workflow role this agent can fill, as `workflow_id:role`; `dispatcher`
    /// for the platform Task Dispatcher.
    pub role: String,
    /// Project that owns this agent.
    pub project_id: Uuid,
    pub model_base_url: String,
    pub model_name: String,
    /// Name of the environment variable holding the model API key. The key
    /// itself is never stored in the database.
    pub api_key_env: String,
    pub system_prompt: String,
    /// Tool names recorded with the definition. The runtime ignores the list.
    ///
    /// The agent runtime does not filter on this list yet: `agentd::build_tools`
    /// registers every tool a shipped instruction names, plus the capsule-backed
    /// ones when the role's graph declares the capsule (`shell`/`read_image`
    /// follow `capsule shell`; the `service_*` tools follow `capsule shell` or
    /// `capsule service`), and the role's prompt is what keeps an agent to the
    /// tools it needs. The field is recorded so a filter can be added without a
    /// migration, but until then it must not be read as a permission boundary.
    pub tools: Vec<String>,
    /// Recorded with the definition; the runtime does not read it.
    ///
    /// Whether an agent gets a shell is decided by the capsule its role's graph
    /// declares: `agentd::prepare_worker` creates one when `graph_capsules` for
    /// `agents/<workflow>/<role>.graph` contains `CapsuleKind::Shell`, and the
    /// platform writes `false` here for every agent. Setting this to `true` does
    /// not create a shell; it is kept as a recorded value only.
    #[serde(default)]
    pub shell: bool,
    /// Skill IDs appended to the system prompt at runtime.
    #[serde(default)]
    pub skills: Vec<String>,
    pub enabled: bool,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}
