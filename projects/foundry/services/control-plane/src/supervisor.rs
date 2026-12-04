//! Supervises one long-lived agentd process per agent definition.
//!
//! The supervisor lives in the control plane for the single-machine
//! deployment. It mints a short-lived session for the agent account, starts
//! `foundry-agentd` as a child process, and records process status in
//! `agent_processes`. The agentd process itself owns the run loop and
//! heartbeats.

use foundry_adapter_postgres::PostgresStore;
use foundry_app::{SessionRepository, hash_token, new_session_token};
use foundry_domain::Session;
use foundry_shared::AgentLogFiles;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Mutex;
use uuid::Uuid;

/// Old process output is dropped when a new process starts above this size.
const MAX_AGENT_LOG_BYTES: u64 = 5 * 1024 * 1024;

pub struct AgentSupervisor {
    store: Arc<PostgresStore>,
    database_url: String,
    foundry_url: String,
    session_ttl_hours: i64,
    /// Platform model API key from config/env. Never persisted.
    api_key: String,
    shell_image: String,
    desktop_image: String,
    agent_logs: Arc<AgentLogFiles>,
    running: Mutex<HashSet<Uuid>>,
    stopping: Mutex<HashSet<Uuid>>,
}

impl AgentSupervisor {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        store: Arc<PostgresStore>,
        database_url: String,
        foundry_url: String,
        session_ttl_hours: i64,
        api_key: String,
        shell_image: String,
        desktop_image: String,
        agent_logs: Arc<AgentLogFiles>,
    ) -> Arc<Self> {
        Arc::new(Self {
            store,
            database_url,
            foundry_url,
            session_ttl_hours,
            api_key,
            shell_image,
            desktop_image,
            agent_logs,
            running: Mutex::new(HashSet::new()),
            stopping: Mutex::new(HashSet::new()),
        })
    }

    /// Stop every known `foundry-agentd` process. Called when the control
    /// plane exits so a terminal Ctrl-C or service restart does not leave
    /// orphaned agent processes and capsules behind.
    pub async fn shutdown_all(self: &Arc<Self>) {
        let processes = match self.store.list_agent_processes().await {
            Ok(processes) => processes,
            Err(error) => {
                tracing::warn!(%error, "cannot list agent processes for shutdown");
                Vec::new()
            }
        };
        let mut pids = Vec::new();
        // The list above already names every agent's pid, so the `running` loop below reuses
        // it instead of asking the store once per id.
        let known: std::collections::HashMap<Uuid, i32> = processes
            .iter()
            .filter_map(|process| process.pid.map(|pid| (process.agent_definition_id, pid)))
            .collect();
        for process in &processes {
            if let Some(pid) = process.pid
                && process_alive(pid)
                && is_agentd(pid)
            {
                pids.push((process.agent_definition_id, pid));
            }
        }
        for id in self
            .running
            .lock()
            .await
            .iter()
            .copied()
            .collect::<Vec<_>>()
        {
            if let Some(pid) = known.get(&id).copied()
                && process_alive(pid)
                // The same question the loop above asks. `agent_processes.pid` is written by
                // the child's exit task and every one of those writes is best effort, so the
                // row - and therefore `running` - can name a pid which has since exited and
                // been handed to an unrelated process of the host. Without the identity check
                // `terminate_agentd` would send nothing to that process, the wait below would
                // run its full five seconds because it never dies, and the fallback would
                // SIGKILL it.
                && is_agentd(pid)
                && !pids.iter().any(|(_, known)| *known == pid)
            {
                pids.push((id, pid));
            }
        }
        if pids.is_empty() {
            return;
        }
        for (_, pid) in &pids {
            terminate_agentd(*pid);
        }
        for _ in 0..50 {
            // A pid which is gone, or which is now somebody else's process, is not an agentd
            // that owes us a shutdown: waiting the full five seconds for it only slows the
            // exit down.
            if pids
                .iter()
                .all(|(_, pid)| !process_alive(*pid) || !is_agentd(*pid))
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        for (id, pid) in &pids {
            // Every pid in `pids` was an agentd when it was collected, but this loop runs
            // after a five second wait: by now it may have exited and its pid may already
            // belong to another process. `kill_force` has no guard of its own, so ask the
            // identity question once more instead of SIGKILLing whatever took the pid.
            if process_alive(*pid) && is_agentd(*pid) {
                tracing::warn!(agent_id = %id, pid = *pid, "agentd ignored SIGTERM; killing");
                kill_force(*pid);
            } else if process_alive(*pid) {
                tracing::warn!(
                    agent_id = %id,
                    pid = *pid,
                    "pid no longer belongs to an agentd; not killing it"
                );
            }
            let _ = self.store.agent_process_stopped(*id).await;
        }
        tracing::info!(count = pids.len(), "agentd processes stopped");
        cleanup_agent_containers().await;
    }

    /// Kill `foundry-agentd` processes recorded by an earlier control-plane
    /// crash before starting new agents.
    pub async fn reap_orphans(self: &Arc<Self>) {
        let processes = match self.store.list_agent_processes().await {
            Ok(processes) => processes,
            Err(error) => {
                tracing::warn!(%error, "cannot list agent processes for orphan cleanup");
                return;
            }
        };
        for process in processes {
            if let Some(pid) = process.pid
                && process_alive(pid)
                && is_agentd(pid)
            {
                tracing::warn!(
                    agent_id = %process.agent_definition_id,
                    pid,
                    "reaping orphaned agentd from a previous control plane"
                );
                terminate(pid);
                for _ in 0..20 {
                    if !process_alive(pid) {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                if process_alive(pid) && is_agentd(pid) {
                    kill_force(pid);
                }
            }
            // The row is what an earlier generation left behind, and its agentd exited with
            // that process (`PR_SET_PDEATHSIG`), so the exit task that revokes the token never
            // ran: the session it was minted with keeps working as the agent account for the
            // rest of its TTL while `/agents` reports the agent as stopped. Reaping is the
            // only code that runs after that generation, so it is where the credential is
            // handed back - whether or not the process was still alive.
            self.revoke_sessions_of(process.agent_definition_id).await;
            let _ = self
                .store
                .agent_process_stopped(process.agent_definition_id)
                .await;
        }
        cleanup_agent_containers().await;
    }

    /// Start every enabled definition. Called once at control-plane startup.
    pub async fn auto_start(self: &Arc<Self>) {
        let definitions = match self.store.list_agent_definitions().await {
            Ok(definitions) => definitions,
            Err(error) => {
                tracing::warn!(error = %error, "cannot list agent definitions");
                return;
            }
        };
        for definition in definitions
            .into_iter()
            .filter(|definition| definition.enabled)
        {
            if let Err(error) = self.start(definition.id).await {
                tracing::warn!(agent = %definition.name, error = %error, "agent auto-start failed");
            }
        }
    }

    /// Give back the slot claimed by `start` and forget a `stop` that raced it.
    ///
    /// A `stop` that arrives while a start is in flight finds no pid (the process does not
    /// exist yet) and finds the id in `running`, so it does neither of its two jobs and
    /// leaves its marker behind. Only the child-exit task consumes that marker, and a start
    /// that fails never spawns a child - so the marker has to go with the slot here, or the
    /// next legitimate `start(id)` reads it as a cancellation of its own, revokes the session
    /// it just wrote and returns `Ok(())` with no Agent running.
    async fn abort_start(&self, id: Uuid) {
        // `running` first: a `stop` that runs between the two removals then takes its own
        // marker back (it sees "not running" and records the stop), instead of leaving a
        // marker that has no owner left to consume it.
        self.running.lock().await.remove(&id);
        self.stopping.lock().await.remove(&id);
    }

    pub async fn start(self: &Arc<Self>, id: Uuid) -> Result<(), String> {
        let definition = self
            .store
            .agent_definition(id)
            .await
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "agent definition not found".to_string())?;
        if !definition.enabled {
            tracing::warn!(agent_id = %id, "agent start rejected: disabled");
            return Err("agent is disabled".to_string());
        }
        // Claim the slot before the first `await`: the check and the insert used to be
        // separated by the session write, the spawn and the `agent_process_started`
        // update, so two concurrent `start(id)` calls (the dispatcher waking an agent
        // while a project is created, `assign_task`, `restart`) both saw "not running"
        // and both spawned an agentd. Only the later pid was recorded, so `stop` and
        // `shutdown_all` could never terminate the other process - and when the
        // recorded one exited it revoked the account's sessions, leaving the surviving
        // one running with an invalid token. Every early return below gives the slot
        // back.
        if !self.running.lock().await.insert(id) {
            return Ok(());
        }
        if self.api_key.is_empty() && !role_can_start_without_model(&definition.role) {
            tracing::warn!(
                agent_id = %id,
                role = %definition.role,
                "agent start rejected: model API key is not configured"
            );
            self.abort_start(id).await;
            return Err(
                "model API key is not configured in the Foundry config file or environment"
                    .to_string(),
            );
        }

        // A previous control-plane process may have left an agentd behind. Its token was
        // minted by that process, whose exit task - the only place that revokes it - never
        // ran, so the session is still valid and nothing but this takeover will retire it.
        // The revoke happens before the new session is minted, so it cannot take the token
        // this start is about to hand out.
        if let Some(pid) = self.process_pid(id).await {
            if process_alive(pid) && is_agentd(pid) {
                terminate_agentd(pid);
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
            // Signalling is not enough: the token of that process is only retired by the
            // account-wide revoke.
            self.revoke_sessions_of(id).await;
        }

        let token = new_session_token();
        let session = Session::new(
            definition.account_id,
            hash_token(&token),
            self.session_ttl_hours,
        );
        if let Err(error) = SessionRepository::insert(self.store.as_ref(), &session).await {
            self.abort_start(id).await;
            return Err(error.to_string());
        }

        if let Err(error) = self.agent_logs.ensure_dir() {
            self.abort_start(id).await;
            return Err(format!("cannot create agent log directory: {error}"));
        }
        let agent_key = id.to_string();
        if let Err(error) = self
            .agent_logs
            .rotate_if_larger(&agent_key, MAX_AGENT_LOG_BYTES)
        {
            tracing::warn!(agent_id = %id, error = %error, "cannot rotate old agent log");
        }
        let log_path = self.agent_logs.path(&agent_key);

        // A `stop()` that arrived while this start was in flight marked the agent as stopping
        // and found no pid to terminate (the process did not exist yet), so without this
        // check both of its branches did nothing: the spawn went ahead, the marker stayed
        // behind, and the operator's stop was silently ignored (`POST /agents/{id}/stop`
        // answered 200). Honouring the marker here makes the start a cancellation: the state
        // the stop wrote stays, the session minted for a process that will not exist is
        // revoked, and `restart()` - which stops and starts - actually runs the new
        // definition instead of short-circuiting on the in-flight start's slot and running
        // the old one.
        if self.stopping.lock().await.remove(&id) {
            let _ = self
                .store
                .revoke_account_sessions(definition.account_id)
                .await;
            self.running.lock().await.remove(&id);
            tracing::info!(agent_id = %id, "agent start cancelled by a stop");
            return Ok(());
        }

        let binary = agentd_binary();
        let mut command = tokio::process::Command::new(&binary);
        // The session token, the model key and the database password go through the
        // environment, not `argv`: `/proc/<pid>/cmdline` is world-readable on Linux, so a flag
        // published the agent's credentials - and the connection string's password - to every
        // local account and to every tool that records command lines, for as long as the
        // process lived. Only the non-secret identity and image names stay on the command line.
        command
            .env("FOUNDRY_AGENTD_DATABASE_URL", &self.database_url)
            .env("FOUNDRY_AGENTD_FOUNDRY_TOKEN", &token)
            .env("FOUNDRY_AGENTD_API_KEY", &self.api_key)
            .arg("--foundry-url")
            .arg(&self.foundry_url)
            .arg("--agent-id")
            .arg(id.to_string())
            .arg("--shell-image")
            .arg(&self.shell_image)
            .arg("--desktop-image")
            .arg(&self.desktop_image)
            .kill_on_drop(true)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(error) => {
                let message = format!("cannot start {}: {error}", binary.display());
                tracing::warn!(agent_id = %id, error = %message, "agentd spawn failed");
                // The session was minted for a process that does not exist.
                let _ = self
                    .store
                    .revoke_account_sessions(definition.account_id)
                    .await;
                self.abort_start(id).await;
                return Err(message);
            }
        };
        if let Some(stdout) = child.stdout.take() {
            pipe_to_log(stdout, log_path.clone());
        }
        if let Some(stderr) = child.stderr.take() {
            pipe_to_log(stderr, log_path);
        }

        let pid = child.id().unwrap_or(0) as i32;
        if let Err(error) = self.store.agent_process_started(id, pid).await {
            let _ = self
                .store
                .revoke_account_sessions(definition.account_id)
                .await;
            // The process exists but nothing recorded it: stop it here, or it keeps running
            // with a session that was just revoked.
            terminate(pid);
            self.abort_start(id).await;
            return Err(error.to_string());
        }
        tracing::info!(agent_id = %id, pid, "agentd started");

        // The stop may have arrived after the check above and before the spawn: it read no
        // pid, so it left its marker and reported success. Now that there is a pid, the
        // process is terminated and the marker stays for the exit task, which records the
        // exit as a deliberate stop rather than a crash.
        if self.stopping.lock().await.contains(&id) {
            terminate(pid);
        }

        let supervisor = Arc::clone(self);
        let account_id = definition.account_id;
        tokio::spawn(async move {
            let status = child.wait().await;
            // Write the terminal state before leaving `running`: `restart` treats
            // "not in running" as "old process is gone" and starts a new one, whose
            // `agent_process_started` must not be overwritten by this write.
            let deliberate = supervisor.stopping.lock().await.remove(&id);
            if deliberate {
                let _ = supervisor.store.agent_process_stopped(id).await;
                tracing::info!(agent_id = %id, "agentd stopped");
            } else {
                let message = match status {
                    Ok(status) => format!("agentd exited with {status}"),
                    Err(error) => error.to_string(),
                };
                let _ = supervisor.store.agent_process_failed(id, &message).await;
                tracing::warn!(agent_id = %id, error = %message, "agentd exited unexpectedly");
            }
            // The process is gone: its token must not stay usable.
            let _ = supervisor.store.revoke_account_sessions(account_id).await;
            supervisor.running.lock().await.remove(&id);
        });
        Ok(())
    }

    pub async fn stop(self: &Arc<Self>, id: Uuid) -> Result<(), String> {
        self.stopping.lock().await.insert(id);
        if let Some(pid) = self.process_pid(id).await {
            terminate_agentd(pid);
        }
        if !self.running.lock().await.contains(&id) {
            // The child-exit task writes the terminal state and then removes
            // this entry; when it already ran, there is nothing left to record.
            let pending = self.stopping.lock().await.remove(&id);
            self.store
                .agent_process_stopped(id)
                .await
                .map_err(|error| error.to_string())?;
            if pending {
                tracing::info!(agent_id = %id, "agent stopped");
            }
        }
        Ok(())
    }

    pub async fn restart(self: &Arc<Self>, id: Uuid) -> Result<(), String> {
        self.stop(id).await?;
        for _ in 0..30 {
            if !self.running.lock().await.contains(&id) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        self.start(id).await
    }

    /// Signal a known pid without reading the process table. Project deletion
    /// removes the database rows first, so the pid is captured beforehand.
    pub async fn stop_pid(&self, id: Uuid, pid: i32) {
        self.stopping.lock().await.insert(id);
        terminate_agentd(pid);
    }

    /// Retire the session an earlier agentd of `id` was minted with. The account is what the
    /// session belongs to, so the lookup is the one every other session write here makes.
    async fn revoke_sessions_of(&self, id: Uuid) {
        let Ok(Some(definition)) = self.store.agent_definition(id).await else {
            return;
        };
        if let Err(error) = self
            .store
            .revoke_account_sessions(definition.account_id)
            .await
        {
            tracing::warn!(agent_id = %id, %error, "cannot revoke the sessions of a replaced agentd");
        }
    }

    /// The pid recorded for one agent.
    ///
    /// Asked per agent, so it reads that agent's row: this used to list every agent and scan
    /// the result, which made start, stop, restart and `shutdown_all` cost O(agents) queries
    /// (and `shutdown_all` O(agents²) - it had already read the list it needed).
    async fn process_pid(&self, id: Uuid) -> Option<i32> {
        self.store
            .agent_process(id)
            .await
            .ok()?
            .and_then(|process| process.pid)
    }
}

fn agentd_binary() -> PathBuf {
    let current =
        std::env::current_exe().unwrap_or_else(|_| PathBuf::from("foundry-control-plane"));
    current
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("foundry-agentd")
}

/// Append the child's process output to its plain-text log file.
fn pipe_to_log<R>(mut reader: R, path: PathBuf)
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let mut file = match tokio::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .await
        {
            Ok(file) => file,
            Err(error) => {
                tracing::warn!(path = %path.display(), error = %error, "cannot open agent log");
                // Keep draining the pipe so the child never blocks on a full
                // buffer when the log file is unavailable.
                let _ = tokio::io::copy(&mut reader, &mut tokio::io::sink()).await;
                return;
            }
        };
        // Write every chunk and flush it immediately. The log viewer reads the
        // file from disk, so buffering here would delay live logs.
        let mut written: u64 = 0;
        let mut buffer = vec![0u8; 8192];
        loop {
            match reader.read(&mut buffer).await {
                Ok(0) => break,
                Ok(read) => {
                    // The bound has to be applied where the file grows: checking it only in
                    // `start()` capped the leftover of a previous run, so a long-lived
                    // `dispatcher` filled the host disk with one file and then blocked the
                    // child on a full pipe once its log could not be written any more.
                    if written >= MAX_AGENT_LOG_BYTES {
                        match rotate_open(&path).await {
                            Ok(rotated) => {
                                file = rotated;
                                written = 0;
                            }
                            Err(error) => {
                                tracing::warn!(
                                    path = %path.display(),
                                    error = %error,
                                    "agent log rotation failed"
                                );
                                // Keep draining so the child never blocks on a full buffer;
                                // the log of this run stops at the bound.
                                let _ = tokio::io::copy(&mut reader, &mut tokio::io::sink()).await;
                                break;
                            }
                        }
                    }
                    if let Err(error) = file.write_all(&buffer[..read]).await {
                        tracing::warn!(path = %path.display(), error = %error, "agent log capture failed");
                        break;
                    }
                    if let Err(error) = file.flush().await {
                        tracing::warn!(path = %path.display(), error = %error, "agent log flush failed");
                        break;
                    }
                    written += read as u64;
                }
                Err(error) => {
                    tracing::warn!(path = %path.display(), error = %error, "agent log capture failed");
                    break;
                }
            }
        }
    });
}

/// Move the current log aside and open a fresh one. Used when a run reaches
/// [`MAX_AGENT_LOG_BYTES`]: the previous content stays as `<name>.log.1`, which the log viewer
/// reads as one file (`AgentLogFiles::tail`).
async fn rotate_open(path: &Path) -> std::io::Result<tokio::fs::File> {
    let rotated = path.with_extension("log.1");
    tokio::fs::rename(path, &rotated).await?;
    tokio::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .await
}

/// Deterministic roles need a shell or Foundry tools, not a model. They must
/// still start when the operator has not configured an API key yet, so a new
/// project can reach assessment and create the human clarification Issue.
fn role_can_start_without_model(role: &str) -> bool {
    matches!(
        role,
        "dispatcher"
            | "code_develop:merge_request_creator"
            | "code_develop:tester"
            | "code_develop:merger"
            | "code_develop:finalizer"
            | "integration_test:finalizer"
            | "code_summary_group:merger"
            | "design_consistency_maintenance:scanner"
            | "design_iteration:dispatcher"
            | "design_iteration:verifier"
            | "architecture_design_iteration:dispatcher"
            | "architecture_design_iteration:verifier"
            | "detailed_design_iteration:dispatcher"
            | "detailed_design_iteration:verifier"
            | "development_iteration:dispatcher"
            | "development_iteration:verifier"
            | "interaction_design_iteration:dispatcher"
            | "interaction_design_iteration:verifier"
            | "visual_design_iteration:dispatcher"
            | "visual_design_iteration:verifier"
            | "architecture_design:finalizer"
            | "architecture_design:merge_request_creator"
            | "detailed_design:finalizer"
            | "detailed_design:merge_request_creator"
            | "interaction_design:finalizer"
            | "interaction_design:merge_request_creator"
            | "visual_design:finalizer"
            | "visual_design:merge_request_creator"
            | "requirement_design:finalizer"
            | "requirement_design:merge_request_creator"
            | "requirements_iteration:dispatcher"
            | "requirements_iteration:verifier"
            | "test_iteration:dispatcher"
            | "test_iteration:verifier"
            | "release:release_manager"
            | "release:verifier"
            | "release:deployer"
            | "release:observer"
    )
}

fn process_alive(pid: i32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

/// Only signal PIDs that still look like our agentd; PIDs can be reused after
/// a crash or long uptime.
fn is_agentd(pid: i32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/comm"))
        .map(|comm| comm.trim() == "foundry-agentd")
        .unwrap_or(false)
}

/// Signal a pid the supervisor still believes is its agentd, after asking the same question
/// `shutdown_all` and `reap_orphans` ask: `agent_processes.pid` is written by the child's exit
/// task, and every one of those writes is best effort (`let _ = ...`), so a row can name a
/// pid which has since exited and been handed to an unrelated process of the host - the same
/// machine runs Postgres, podman and everything else. Only the processes this supervisor
/// spawned (`terminate`/`kill_force` at the spawn and takeover sites) may be signalled
/// unguarded.
fn terminate_agentd(pid: i32) {
    if process_alive(pid) && is_agentd(pid) {
        terminate(pid);
    } else {
        tracing::debug!(pid, "not signalling a pid that is no longer an agentd");
    }
}

fn terminate(pid: i32) {
    let _ = std::process::Command::new("kill")
        .arg("-TERM")
        .arg(pid.to_string())
        .status();
}

fn kill_force(pid: i32) {
    let _ = std::process::Command::new("kill")
        .arg("-KILL")
        .arg(pid.to_string())
        .status();
}

/// Best-effort removal of agent and service capsules left by a terminated
/// agentd. Normal shutdown removes them through Rust Drop; this covers the
/// SIGKILL/crash path.
///
/// Runs from async shutdown/reap paths, so it awaits the children instead of parking a tokio
/// worker on `podman`: `podman ps` talks to the podman service and `podman rm -f` waits for
/// the container's processes to exit, which is seconds per container.
async fn cleanup_agent_containers() {
    let output = tokio::process::Command::new("podman")
        .args(["ps", "-aq", "--filter", "label=foundry.agent_id"])
        .output()
        .await;
    let Ok(output) = output else {
        return;
    };
    if !output.status.success() {
        return;
    }
    let listing = String::from_utf8_lossy(&output.stdout).into_owned();
    let ids: Vec<&str> = listing
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    if ids.is_empty() {
        return;
    }
    // One `podman rm -f` for all of them: per-container invocations made the cleanup of a
    // host with many leftovers a serial fork/exec per capsule.
    let _ = tokio::process::Command::new("podman")
        .arg("rm")
        .arg("-f")
        .args(&ids)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deterministic_roles_start_without_a_model_key() {
        for role in ["dispatcher", "code_develop:tester", "release:observer"] {
            assert!(role_can_start_without_model(role), "{role}");
        }
        for role in [
            "goal_clarification:clarifier",
            "goal_clarification:writer",
            "code_develop:developer",
            "triage:triage",
        ] {
            assert!(!role_can_start_without_model(role), "{role}");
        }
    }
}
