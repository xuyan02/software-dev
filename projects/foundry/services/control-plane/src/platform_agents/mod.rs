//! Platform-owned agents.
//!
//! Agents are not user-configurable. A project owns the agents created for its
//! workflow roles; the control-plane's task assigner binds them to task roles,
//! creating one when the project has none yet. The role key names the graph:
//! `{workflow}:{role}` runs `agents/{workflow}/{role}.graph`.

use crate::supervisor::AgentSupervisor;
use foundry_adapter_postgres::PostgresStore;
use foundry_app::{AccountFilter, AccountRepository};
use std::sync::Arc;
use std::time::Duration;

mod provision;
mod reconcile;

pub use provision::ensure_project_agents;
pub use reconcile::role_needs_model;
