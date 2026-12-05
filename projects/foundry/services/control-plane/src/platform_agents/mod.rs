//! Platform-owned agents and templates.
//!
//! Agents are not user-configurable. Each project owns one Task Dispatcher and
//! the agents created from platform templates. The dispatcher assigns task roles
//! inside its own project; if no suitable agent exists, it creates one from a
//! template.

use crate::supervisor::AgentSupervisor;
use foundry_adapter_postgres::PostgresStore;
use foundry_app::{
    AccountFilter, AccountRepository, ProjectFilter, ProjectRepository, hash_password,
    new_session_token,
};
use foundry_domain::{Account, AccountKind, AccountRole, CreateAgentDefinition};
use std::sync::Arc;
use std::time::Duration;

mod prompts;
mod provision;
mod reconcile;
mod templates;
#[cfg(test)]
mod tests;

pub use provision::{ensure_project_agents, ensure_project_dispatcher};
pub use reconcile::role_needs_model;
#[cfg(test)]
pub use templates::template;
pub use templates::{template_for_role, templates};

use uuid::Uuid;
