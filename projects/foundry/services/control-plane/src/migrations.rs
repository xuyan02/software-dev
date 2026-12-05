//! One-time storage migrations that have to finish before any agent starts.

use foundry_adapter_postgres::PostgresStore;
use foundry_app::{ProjectFilter, ProjectRepository};
use std::path::Path;

use crate::arche;

/// Bring existing Arche repositories up to the current structure before any
/// agent starts: rename the legacy `source` ref and commit the interaction
/// skeleton that older repositories only have in their worktree.
pub(crate) async fn migrate_arche_repositories(
    store: &PostgresStore,
    root: &Path,
) -> anyhow::Result<()> {
    let projects = ProjectRepository::list(store, ProjectFilter::default())
        .await
        .map_err(|error| anyhow::anyhow!("list projects for arche migration: {error}"))?;
    for project in projects {
        let path = root.join(project.id.to_string());
        if !path.join(".arche").is_dir() {
            continue;
        }
        match arche::migrate_source_branch_to_main(&path) {
            Ok(true) => tracing::info!(
                project_id = %project.id,
                path = %path.display(),
                "renamed arche branch source -> main"
            ),
            Ok(false) => {}
            // One project's repository must not keep the whole control plane from
            // starting: a repository whose initialisation was interrupted
            // (`Occupancy::Unfinished`) or damaged is reported here and skipped, so every
            // other project keeps being served and the provisioning retry (the only path
            // that can finish the initialisation) stays reachable.
            Err(error) => tracing::warn!(
                project_id = %project.id,
                path = %path.display(),
                %error,
                "cannot migrate the arche branch of this project; skipping it"
            ),
        }
        match arche::migrate_interaction_skeleton(&path) {
            Ok(true) => tracing::info!(
                project_id = %project.id,
                path = %path.display(),
                "committed the interaction space skeleton to main"
            ),
            Ok(false) => {}
            Err(error) => tracing::warn!(
                project_id = %project.id,
                path = %path.display(),
                %error,
                "cannot commit the interaction skeleton of this project; skipping it"
            ),
        }
    }
    Ok(())
}
