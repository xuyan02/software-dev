//! Retiring stored agent definitions whose role no longer has a graph.

use crate::supervisor::AgentSupervisor;
use foundry_adapter_postgres::PostgresStore;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Roles that run no LLM node.
///
/// They have to start when the operator has not configured a model key yet,
/// because their graphs are deterministic.
pub(crate) const ROLES_WITHOUT_MODEL: &[&str] =
    &["development_iteration:inspector", "triage:waiter"];

pub fn role_needs_model(role: &str) -> bool {
    !ROLES_WITHOUT_MODEL.contains(&role)
}

/// The directory that holds every agent graph.
fn agents_dir() -> PathBuf {
    std::env::var("FOUNDRY_AGENT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            if Path::new("agents").is_dir() {
                PathBuf::from("agents")
            } else {
                PathBuf::from("projects/foundry/agents")
            }
        })
}

/// `{workflow}:{role}` names `agents/{workflow}/{role}.graph`.
fn graph_path(role: &str) -> Option<PathBuf> {
    let (workflow, role_name) = role.split_once(':')?;
    if workflow.is_empty() || role_name.is_empty() {
        return None;
    }
    Some(
        agents_dir()
            .join(workflow)
            .join(format!("{role_name}.graph")),
    )
}

pub(crate) async fn reconcile_platform_agent_definitions(
    store: &PostgresStore,
    supervisor: &Arc<AgentSupervisor>,
) {
    let definitions = match store.list_agent_definitions().await {
        Ok(definitions) => definitions,
        Err(error) => {
            tracing::warn!(error = %error, "cannot list agent definitions for reconciliation");
            return;
        }
    };
    for definition in definitions {
        if graph_path(&definition.role).is_some_and(|path| path.is_file()) {
            continue;
        }
        // The role has no graph: no workflow can assign it work, yet
        // `auto_start` starts every enabled definition. Retire it (the account
        // and its history stay) and stop its process.
        if !definition.enabled {
            continue;
        }
        tracing::info!(
            agent_id = %definition.id,
            role = %definition.role,
            "disabling an agent definition whose role has no graph"
        );
        if let Err(error) = store
            .set_agent_definition_enabled(definition.id, false)
            .await
        {
            tracing::warn!(
                agent_id = %definition.id,
                %error,
                "cannot disable an agent definition without a graph"
            );
        } else {
            let _ = supervisor.stop(definition.id).await;
        }
    }
}
