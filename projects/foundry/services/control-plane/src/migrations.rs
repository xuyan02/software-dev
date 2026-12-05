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
            // No repository on this host: the Arche pages read it through the
            // gateway, so this is not a configuration mismatch *here*.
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
        // The `0073_arche_main_branch.sql` migration set `projects.arche_branch` to
        // `main` for every project; the ref move above is what has to make that true
        // in the repository, and it is skipped when the repository is not mounted or
        // when `main` and `source` diverged. Read the repository back instead of
        // trusting the column: a project whose configured branch is missing is
        // reported here, once, instead of failing every Arche page silently.
        verify_configured_branch(&path, &project.arche_branch);
    }
    Ok(())
}

/// Report a project whose configured Arche branch is not in its repository.
///
/// Startup cannot repair this one: the branch may be missing because the
/// repository was never provisioned on this host, or because `main` and the
/// legacy `source` diverged and a person has to decide which history wins. It
/// can stop being silent, which is what the separate config migration and ref
/// migration otherwise leave behind.
fn verify_configured_branch(path: &Path, branch: &str) {
    match arche::branch_exists(path, branch) {
        Ok(true) => {}
        Ok(false) => tracing::error!(
            path = %path.display(),
            branch,
            "the configured arche branch does not exist in the repository; \
             the Arche pages of this project will fail until the ref is created"
        ),
        Err(error) => tracing::warn!(
            path = %path.display(),
            branch,
            %error,
            "cannot read the configured arche branch of this repository"
        ),
    }
}
