//! Platform-owned agents and templates.
//!
//! Agents are not user-configurable. A project owns the agents created from
//! platform templates; the control-plane's task assigner binds them to task
//! roles, creating one from a template when the project has none yet.

use crate::supervisor::AgentSupervisor;
use foundry_adapter_postgres::PostgresStore;
use foundry_app::{AccountFilter, AccountRepository};
use std::sync::Arc;
use std::time::Duration;

mod prompts;
mod provision;
mod reconcile;
mod templates;
#[cfg(test)]
mod tests;

pub use provision::ensure_project_agents;
pub use reconcile::role_needs_model;
#[cfg(test)]
pub use templates::template;
pub use templates::{template_for_role, templates};
