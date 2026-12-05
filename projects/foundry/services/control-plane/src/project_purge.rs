//! Permanent project deletion.
//!
//! Deleting a project removes its agents, workspaces, logs, capsules, SSH
//! access, Arche repository, source cache and Git gateway repository. The database delete is
//! synchronous so the project disappears from the UI immediately; stopping the
//! remaining processes and removing the filesystem resources run in the
//! background.

use crate::arche_ssh::ArcheSsh;
use crate::git_ssh::GitSsh;
use crate::supervisor::AgentSupervisor;
use foundry_adapter_postgres::PostgresStore;
use foundry_api_http::ProjectPurger as ProjectPurgerPort;
use foundry_app::{ProjectUseCases, ServiceError};
use foundry_domain::{Actor, AgentDefinition};
use foundry_shared::AgentLogFiles;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};
use uuid::Uuid;

/// How long the cleanup waits for the project's agent processes to exit.
const WAIT_FOR_AGENTS: Duration = Duration::from_secs(5);

pub struct ProjectPurger {
    projects: Arc<dyn ProjectUseCases>,
    store: Arc<PostgresStore>,
    supervisor: Arc<AgentSupervisor>,
    design_root: PathBuf,
    git_gateway_root: PathBuf,
    agent_logs: Arc<AgentLogFiles>,
    arche_ssh: Arc<ArcheSsh>,
    git_ssh: Arc<GitSsh>,
    foundry_dir: PathBuf,
}

impl ProjectPurger {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        projects: Arc<dyn ProjectUseCases>,
        store: Arc<PostgresStore>,
        supervisor: Arc<AgentSupervisor>,
        design_root: PathBuf,
        git_gateway_root: PathBuf,
        agent_logs: Arc<AgentLogFiles>,
        arche_ssh: Arc<ArcheSsh>,
        git_ssh: Arc<GitSsh>,
    ) -> Self {
        Self {
            projects,
            store,
            supervisor,
            design_root,
            git_gateway_root,
            agent_logs,
            arche_ssh,
            git_ssh,
            foundry_dir: foundry_shared::default_foundry_dir(),
        }
    }

    async fn purge_inner(&self, actor: Actor, project_id: Uuid) -> Result<(), ServiceError> {
        self.projects.get(actor.clone(), project_id).await?;
        let definitions = self
            .store
            .list_project_agent_definitions(project_id)
            .await
            .map_err(|error| ServiceError::Internal(error.to_string()))?;

        // Capture pids before the database rows disappear.
        let pids = self.project_processes(&definitions, project_id).await;

        // Delete the database rows now so the project leaves the UI. If this
        // fails, the project still exists and nothing is cleaned up; stopping
        // the agents (an irreversible side effect) only happens afterwards.
        self.projects.delete(actor, project_id).await?;
        for definition in &definitions {
            if let Some(pid) = pids.get(&definition.id) {
                self.supervisor.stop_pid(definition.id, *pid).await;
            }
        }

        let cleanup = PurgeCleanup {
            store: Arc::clone(&self.store),
            design_root: self.design_root.clone(),
            git_gateway_root: self.git_gateway_root.clone(),
            agent_logs: Arc::clone(&self.agent_logs),
            arche_ssh: Arc::clone(&self.arche_ssh),
            git_ssh: Arc::clone(&self.git_ssh),
            foundry_dir: self.foundry_dir.clone(),
            project_id,
            definitions,
            pids,
        };
        tokio::spawn(async move { cleanup.run().await });
        Ok(())
    }

    async fn project_processes(
        &self,
        definitions: &[AgentDefinition],
        project_id: Uuid,
    ) -> HashMap<Uuid, i32> {
        let processes = match self.store.list_agent_processes().await {
            Ok(processes) => processes,
            Err(error) => {
                tracing::warn!(
                    project_id = %project_id,
                    %error,
                    "cannot list project agent processes"
                );
                return HashMap::new();
            }
        };
        let ids = definitions
            .iter()
            .map(|definition| definition.id)
            .collect::<Vec<_>>();
        processes
            .into_iter()
            .filter(|process| ids.contains(&process.agent_definition_id))
            .filter_map(|process| process.pid.map(|pid| (process.agent_definition_id, pid)))
            .collect()
    }
}

#[derive(Clone)]
struct PurgeCleanup {
    store: Arc<PostgresStore>,
    design_root: PathBuf,
    git_gateway_root: PathBuf,
    agent_logs: Arc<AgentLogFiles>,
    arche_ssh: Arc<ArcheSsh>,
    git_ssh: Arc<GitSsh>,
    foundry_dir: PathBuf,
    project_id: Uuid,
    definitions: Vec<AgentDefinition>,
    pids: HashMap<Uuid, i32>,
}

impl PurgeCleanup {
    async fn run(self) {
        self.wait_for_agents().await;
        if let Err(error) = self.git_ssh.remove_project(self.project_id).await {
            tracing::warn!(
                project_id = %self.project_id,
                %error,
                "cannot remove Git repository"
            );
        }
        // Everything that removes files or runs a child process happens on a blocking thread.
        // This task is spawned from an async request handler, and removing a project is minutes
        // of `remove_dir_all` over its Arche repository, its gateway repository, its source cache
        // and every agent's `/home`, plus two `podman` calls - all of it on the worker that also
        // serves HTTP and runs the scheduler.
        let sweep = self.clone();
        if let Err(error) = tokio::task::spawn_blocking(move || sweep.remove_files()).await {
            tracing::warn!(project_id = %self.project_id, %error, "project cleanup did not finish");
        }
        for definition in &self.definitions {
            self.remove_agent_account(definition).await;
        }
    }

    /// The filesystem and child-process half of the cleanup.
    fn remove_files(&self) {
        self.remove_arche();
        self.remove_git_gateway();
        self.remove_source_cache();
        for definition in &self.definitions {
            self.remove_workspace(definition);
            self.remove_log(definition);
            self.remove_capsules(definition.id);
        }
    }

    /// Wait for every agent process of the project to be gone.
    ///
    /// One deadline for the whole set, checked in one pass: waiting for each pid in turn gave
    /// the last agent another 5 s of its own after every earlier one had already exited, so a
    /// ten-agent project could park the cleanup for 50 s even when all of them stopped at once.
    async fn wait_for_agents(&self) {
        let deadline = Instant::now() + WAIT_FOR_AGENTS;
        loop {
            let alive: Vec<(&Uuid, i32)> = self
                .pids
                .iter()
                .filter(|(_, pid)| process_alive(**pid))
                .map(|(id, pid)| (id, *pid))
                .collect();
            if alive.is_empty() {
                return;
            }
            if Instant::now() >= deadline {
                for (id, pid) in alive {
                    tracing::warn!(agent_id = %id, pid, "agent did not stop during project cleanup");
                }
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    fn remove_arche(&self) {
        let repo = self.design_root.join(self.project_id.to_string());
        if !repo.starts_with(&self.design_root) {
            tracing::warn!(path = %repo.display(), "refusing to remove Arche repository outside root");
            return;
        }
        match std::fs::remove_dir_all(&repo) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                tracing::warn!(path = %repo.display(), %error, "cannot remove Arche repository")
            }
        }
    }

    /// The gateway's bare repository holds every ref the user pushed for this
    /// project, so it must not outlive the project.
    fn remove_git_gateway(&self) {
        let repo = self
            .git_gateway_root
            .join(format!("{}.git", self.project_id));
        if repo.starts_with(&self.git_gateway_root) {
            match std::fs::remove_dir_all(&repo) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    tracing::warn!(path = %repo.display(), %error, "cannot remove Git gateway repository")
                }
            }
        }
        // Spool files are per-request temporaries; a crash leaves them behind
        // and no request will ever read them again.
        let spool_dir = self.git_gateway_root.join("tmp");
        let Ok(entries) = std::fs::read_dir(&spool_dir) else {
            return;
        };
        let cutoff = std::time::SystemTime::now()
            .checked_sub(Duration::from_secs(60 * 60))
            .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
        for entry in entries.flatten() {
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            if !metadata.is_file()
                || metadata
                    .modified()
                    .map(|time| time > cutoff)
                    .unwrap_or(true)
            {
                continue;
            }
            let path = entry.path();
            if let Err(error) = std::fs::remove_file(&path) {
                tracing::warn!(path = %path.display(), %error, "cannot remove stale git spool file");
            }
        }
    }

    fn remove_source_cache(&self) {
        let cache = self.foundry_dir.join("source-cache");
        let prefix = format!("{}-", self.project_id);
        let Ok(entries) = std::fs::read_dir(&cache) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            if !name.to_string_lossy().starts_with(&prefix) {
                continue;
            }
            let path = entry.path();
            let result = if path.is_dir() {
                std::fs::remove_dir_all(&path)
            } else {
                std::fs::remove_file(&path)
            };
            if let Err(error) = result {
                tracing::warn!(path = %path.display(), %error, "cannot remove source cache");
            }
        }
    }

    fn remove_workspace(&self, definition: &AgentDefinition) {
        // The whole `/home` of the agent, not just this project's subdirectory:
        // agents are project-scoped, and a clone or config file agentd left in
        // the home root would otherwise belong to nobody.
        let workspace = foundry_shared::default_agent_workspace_dir(&definition.id.to_string());
        match std::fs::remove_dir_all(&workspace) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                tracing::warn!(path = %workspace.display(), %error, "cannot remove agent workspace")
            }
        }
    }

    fn remove_log(&self, definition: &AgentDefinition) {
        let path = self.agent_logs.path(&definition.id.to_string());
        for path in [path.clone(), path.with_extension("log.1")] {
            match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    tracing::warn!(path = %path.display(), %error, "cannot remove agent log")
                }
            }
        }
    }

    fn remove_capsules(&self, agent_id: Uuid) {
        let program = std::env::var("PODMAN").unwrap_or_else(|_| "podman".to_string());
        let output = Command::new(&program)
            .args([
                "ps",
                "-a",
                "--filter",
                &format!("label=foundry.agent_id={agent_id}"),
                "-q",
            ])
            .output();
        let Ok(output) = output else {
            tracing::warn!(agent_id = %agent_id, "cannot list agent capsules");
            return;
        };
        if !output.status.success() {
            tracing::warn!(
                agent_id = %agent_id,
                stderr = %String::from_utf8_lossy(&output.stderr).trim(),
                "cannot list agent capsules"
            );
            return;
        }
        let ids = String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .collect::<Vec<_>>();
        if ids.is_empty() {
            return;
        }
        let mut command = Command::new(&program);
        command.arg("rm").arg("-f");
        command.args(&ids);
        if let Ok(output) = command.output()
            && !output.status.success()
        {
            tracing::warn!(
                agent_id = %agent_id,
                stderr = %String::from_utf8_lossy(&output.stderr).trim(),
                "cannot remove agent capsules"
            );
        }
    }

    async fn remove_agent_account(&self, definition: &AgentDefinition) {
        // Only remove an agent account that is not shared with another
        // definition. The project's definitions are already deleted.
        let deleted = sqlx::query(
            "delete from accounts a \
             where a.id = $1 and a.kind = 'agent' \
               and not exists (select 1 from agent_definitions d where d.account_id = a.id)",
        )
        .bind(definition.account_id)
        .execute(self.store.pool())
        .await;
        match deleted {
            Ok(result) if result.rows_affected() > 0 => {}
            Ok(_) => {}
            Err(error) => tracing::warn!(
                account_id = %definition.account_id,
                %error,
                "cannot remove agent account"
            ),
        }
        if let Err(error) = self.arche_ssh.revoke_account(definition.account_id).await {
            tracing::warn!(
                account_id = %definition.account_id,
                %error,
                "cannot revoke agent SSH access"
            );
        }
    }
}

fn process_alive(pid: i32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

#[async_trait::async_trait]
impl ProjectPurgerPort for ProjectPurger {
    async fn purge(&self, actor: Actor, project_id: Uuid) -> Result<(), ServiceError> {
        self.purge_inner(actor, project_id).await
    }
}
