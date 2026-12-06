//! Supervises the `foundry-agentd` processes that host the managed agents.
//!
//! The supervisor owns placement. Today it puts every agent in one long-lived
//! process; the control protocol and the process table are shaped so a later
//! policy can spread agents over several processes without changing agentd.
//! It mints a short-lived session for each agent account and sends
//! `AddAgent`/`RemoveAgent` over a private Unix socket, so one agent can be
//! started or stopped without disturbing the others. Process status remains
//! per agent in `agent_processes`.

use crate::platform_agents::role_needs_model;
use foundry_adapter_postgres::PostgresStore;
use foundry_app::{SessionRepository, hash_token, new_session_token};
use foundry_domain::{AgentdCommand, AgentdReply, Session};
use foundry_shared::AgentLogFiles;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::Mutex;
use uuid::Uuid;

/// Old process output is dropped when a new process starts above this size.
const MAX_AGENT_LOG_BYTES: u64 = 5 * 1024 * 1024;

/// Adding an agent may create a capsule (and pull its image), so it gets a
/// much larger budget than an ordinary control command.
const ADD_AGENT_TIMEOUT: Duration = Duration::from_secs(600);
const CONTROL_TIMEOUT: Duration = Duration::from_secs(30);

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
    /// Serializes process membership changes. Without it, stopping the last
    /// agent could shut down a process while a concurrent start is adding a
    /// worker to it.
    lifecycle: Mutex<()>,
    /// One agentd process may host several agents. Placement is the
    /// supervisor's decision; today every agent is placed in the same process.
    processes: Mutex<HashMap<Uuid, ManagedProcess>>,
    agent_process: Mutex<HashMap<Uuid, Uuid>>,
}

/// One multi-agent `foundry-agentd` child.
struct ManagedProcess {
    pid: i32,
    socket: PathBuf,
    /// The agents this process currently hosts. Shared with the exit watcher so
    /// it can record the terminal state of every worker when the process dies.
    agents: Arc<Mutex<HashSet<Uuid>>>,
}

/// Today the supervisor puts every agent in one process. Keeping the id as a
/// value leaves room for a real placement policy (per project, per resource
/// class) without changing the control protocol.
fn process_for_project(_project_id: Uuid) -> Uuid {
    Uuid::nil()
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
            lifecycle: Mutex::new(()),
            processes: Mutex::new(HashMap::new()),
            agent_process: Mutex::new(HashMap::new()),
        })
    }

    /// Stop every known `foundry-agentd` process. Called when the control
    /// plane exits so a terminal Ctrl-C or service restart does not leave
    /// orphaned agent processes and capsules behind.
    pub async fn shutdown_all(self: &Arc<Self>) {
        let _lifecycle = self.lifecycle.lock().await;
        let managed = self
            .processes
            .lock()
            .await
            .iter()
            .map(|(id, process)| {
                (
                    *id,
                    process.pid,
                    process.socket.clone(),
                    Arc::clone(&process.agents),
                )
            })
            .collect::<Vec<_>>();

        // Mark every hosted agent as deliberately stopping before the process
        // exits, so its exit watcher records `stopped` rather than `failed`.
        for (_, _, _, agents) in &managed {
            let agents = agents.lock().await.iter().copied().collect::<Vec<_>>();
            self.stopping.lock().await.extend(agents);
        }

        let mut pids = HashSet::new();
        for (_, pid, _, _) in &managed {
            pids.insert(*pid);
        }
        // A previous generation may have left rows (and pids) behind.
        if let Ok(processes) = self.store.list_agent_processes().await {
            for process in processes {
                if let Some(pid) = process.pid {
                    pids.insert(pid);
                }
            }
        }

        for (_, _, socket, _) in &managed {
            let _ = send_command(socket, &AgentdCommand::Shutdown, Duration::from_secs(5)).await;
        }
        for pid in &pids {
            if process_alive(*pid) && is_agentd(*pid) {
                terminate_agentd(*pid);
            }
        }
        for _ in 0..50 {
            if pids
                .iter()
                .all(|pid| !process_alive(*pid) || !is_agentd(*pid))
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        for pid in &pids {
            if process_alive(*pid) && is_agentd(*pid) {
                tracing::warn!(pid = *pid, "agentd ignored SIGTERM; killing");
                kill_force(*pid);
            }
        }

        for (process_id, pid, _, _) in &managed {
            self.finalize_process(*process_id, *pid, true, "agentd stopped")
                .await;
        }
        // Rows from an earlier generation have no managed process to finalize.
        if let Ok(processes) = self.store.list_agent_processes().await {
            for process in processes {
                let _ = self
                    .store
                    .agent_process_stopped(process.agent_definition_id)
                    .await;
                self.revoke_sessions_of(process.agent_definition_id).await;
            }
        }
        tracing::info!(count = pids.len(), "agentd processes stopped");
        cleanup_agent_containers().await;
    }

    /// Record the terminal state of every agent in one process and forget the
    /// process. Only the caller that removes the entry does the work, so the
    /// exit watcher, shutdown and a failed start can all call it.
    async fn finalize_process(&self, process_id: Uuid, pid: i32, deliberate: bool, message: &str) {
        let process = {
            let mut processes = self.processes.lock().await;
            match processes.get(&process_id) {
                Some(process) if process.pid == pid => processes.remove(&process_id),
                // A newer process with the same placement id already replaced
                // this one; its own exit watcher will handle it.
                _ => None,
            }
        };
        let Some(process) = process else {
            return;
        };
        let mut agents = process
            .agents
            .lock()
            .await
            .iter()
            .copied()
            .collect::<Vec<_>>();
        // An attach and a process exit can race: the mapping insert may have
        // happened after the agent set was read. Clean every mapping that still
        // points at this process.
        {
            let mappings = self.agent_process.lock().await;
            agents.extend(
                mappings
                    .iter()
                    .filter(|(_, mapped)| **mapped == process_id)
                    .map(|(agent_id, _)| *agent_id),
            );
        }
        agents.sort_unstable();
        agents.dedup();
        self.finish_agents(agents, deliberate, message).await;
    }

    /// Record the terminal state of agents whose process is gone.
    async fn finish_agents(&self, agents: Vec<Uuid>, deliberate: bool, message: &str) {
        for agent_id in agents {
            let was_stopping = self.stopping.lock().await.remove(&agent_id);
            if deliberate || was_stopping {
                let _ = self.store.agent_process_stopped(agent_id).await;
            } else {
                let _ = self.store.agent_process_failed(agent_id, message).await;
            }
            self.running.lock().await.remove(&agent_id);
            self.agent_process.lock().await.remove(&agent_id);
            self.revoke_sessions_of(agent_id).await;
        }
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
        let _lifecycle = self.lifecycle.lock().await;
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
        // Claim the slot before the first `await`. Two concurrent starts of one
        // agent must not add two workers to the same process. A worker that
        // failed during setup is retryable: it is still in `running` because
        // the shared process did not exit.
        if self.running.lock().await.contains(&id) {
            let failed = self
                .store
                .agent_process(id)
                .await
                .ok()
                .flatten()
                .is_some_and(|process| process.status == "failed");
            if !failed {
                return Ok(());
            }
            self.running.lock().await.remove(&id);
        }
        if !self.running.lock().await.insert(id) {
            return Ok(());
        }
        if self.api_key.is_empty() && role_needs_model(&definition.role) {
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

        // Replacing a worker: retire the old session before minting the new one.
        self.remove_agent_from_process(id).await;
        self.revoke_sessions_of(id).await;

        let process_id = process_for_project(definition.project_id);
        let (pid, socket) = match self.ensure_process(process_id).await {
            Ok(process) => process,
            Err(error) => {
                let _ = self
                    .store
                    .revoke_account_sessions(definition.account_id)
                    .await;
                self.abort_start(id).await;
                return Err(error);
            }
        };

        // A stop that arrived while this start was in flight is a cancellation.
        if self.stopping.lock().await.remove(&id) {
            self.running.lock().await.remove(&id);
            tracing::info!(agent_id = %id, "agent start cancelled by a stop");
            return Ok(());
        }
        // `ensure_process` may have finalized a stale process that still named
        // this agent; the slot was claimed at the top of `start`, so keep it.
        self.running.lock().await.insert(id);

        // Mint after placement: preparing the process may retire agents left
        // behind by an earlier generation, and that retires their account's
        // sessions too.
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

        // Write `starting` before the Add: the worker may fail during setup
        // (capsule creation, Arche credential) and write `failed` while the Add
        // reply is still travelling back. A later `starting` would overwrite
        // that failure.
        if let Err(error) = self.store.agent_process_started(id, pid).await {
            let _ = self
                .store
                .revoke_account_sessions(definition.account_id)
                .await;
            self.abort_start(id).await;
            return Err(error.to_string());
        }

        let command = AgentdCommand::AddAgent {
            agent_id: id.to_string(),
            token,
            project_id: definition.project_id.to_string(),
        };
        if let Err(error) = send_command(&socket, &command, ADD_AGENT_TIMEOUT).await {
            // The command may have timed out after the worker was started; a
            // best-effort remove keeps it from running with a revoked token.
            let _ = send_command(
                &socket,
                &AgentdCommand::RemoveAgent {
                    agent_id: id.to_string(),
                },
                CONTROL_TIMEOUT,
            )
            .await;
            let _ = self
                .store
                .revoke_account_sessions(definition.account_id)
                .await;
            let _ = self
                .store
                .agent_process_failed(id, &format!("cannot add agent to agentd: {error}"))
                .await;
            self.abort_start(id).await;
            return Err(format!("cannot add agent to agentd: {error}"));
        }

        let attached = {
            let processes = self.processes.lock().await;
            match processes.get(&process_id) {
                Some(process) => {
                    process.agents.lock().await.insert(id);
                    true
                }
                None => false,
            }
        };
        if !attached {
            let _ = self
                .store
                .revoke_account_sessions(definition.account_id)
                .await;
            let _ = self
                .store
                .agent_process_failed(id, "agentd exited while the agent was being added")
                .await;
            self.abort_start(id).await;
            return Err("agentd exited while the agent was being added".to_string());
        }
        self.agent_process.lock().await.insert(id, process_id);
        tracing::info!(agent_id = %id, pid, "agent started in agentd");

        // The stop may have arrived after the marker check and before the Add.
        if self.stopping.lock().await.contains(&id) {
            self.remove_agent_from_process(id).await;
            let _ = self
                .store
                .revoke_account_sessions(definition.account_id)
                .await;
            self.running.lock().await.remove(&id);
            self.stopping.lock().await.remove(&id);
            let _ = self.store.agent_process_stopped(id).await;
            tracing::info!(agent_id = %id, "agent start cancelled by a stop");
        }
        Ok(())
    }

    /// Ask a started worker to rescan its assigned tasks now. A worker that is
    /// not running is started instead; its first scan picks the task up.
    pub async fn wake(self: &Arc<Self>, id: Uuid) -> Result<(), String> {
        let process_id = self.agent_process.lock().await.get(&id).copied();
        let Some(process_id) = process_id else {
            return self.start(id).await;
        };
        let socket = foundry_shared::data_dir()
            .join("run")
            .join(format!("agentd-{process_id}.sock"));
        if !socket.exists() {
            return self.start(id).await;
        }
        send_command(
            &socket,
            &AgentdCommand::WakeAgent {
                agent_id: id.to_string(),
            },
            Duration::from_secs(2),
        )
        .await
        .map(|_| ())
    }

    pub async fn stop(self: &Arc<Self>, id: Uuid) -> Result<(), String> {
        let _lifecycle = self.lifecycle.lock().await;
        self.stopping.lock().await.insert(id);
        let process_id = self.agent_process.lock().await.get(&id).copied();
        self.remove_agent_from_process(id).await;
        self.running.lock().await.remove(&id);
        self.revoke_sessions_of(id).await;
        self.store
            .agent_process_stopped(id)
            .await
            .map_err(|error| error.to_string())?;
        self.stopping.lock().await.remove(&id);
        if let Some(process_id) = process_id {
            self.shutdown_process_if_empty(process_id).await;
        }
        tracing::info!(agent_id = %id, "agent stopped");
        Ok(())
    }

    /// Ensure one agentd process exists for `process_id`, starting it when
    /// needed. The returned socket accepts [`AgentdCommand`]s.
    async fn ensure_process(self: &Arc<Self>, process_id: Uuid) -> Result<(i32, PathBuf), String> {
        let stale = {
            let mut processes = self.processes.lock().await;

            if let Some(process) = processes.get(&process_id)
                && process_alive(process.pid)
                && is_agentd(process.pid)
            {
                return Ok((process.pid, process.socket.clone()));
            }
            processes.remove(&process_id)
        };

        // The old process died before its exit watcher ran; the agents that
        // were still in its set have no process now.
        if let Some(stale) = stale {
            let agents = stale
                .agents
                .lock()
                .await
                .iter()
                .copied()
                .collect::<Vec<_>>();
            self.finish_agents(agents, false, "agentd exited").await;
        }

        let runtime_dir = foundry_shared::data_dir().join("run");
        foundry_shared::ensure_private_dir(&runtime_dir)
            .map_err(|error| format!("cannot create agentd run directory: {error}"))?;
        let socket = runtime_dir.join(format!("agentd-{process_id}.sock"));
        let _ = std::fs::remove_file(&socket);

        self.agent_logs
            .ensure_dir()
            .map_err(|error| format!("cannot create agent log directory: {error}"))?;
        let log_key = format!("agentd-{process_id}");
        if let Err(error) = self
            .agent_logs
            .rotate_if_larger(&log_key, MAX_AGENT_LOG_BYTES)
        {
            tracing::warn!(%error, "cannot rotate old agentd log");
        }
        let log_path = self.agent_logs.path(&log_key);

        let binary = agentd_binary();
        let mut command = tokio::process::Command::new(&binary);
        command
            .env("FOUNDRY_AGENTD_DATABASE_URL", &self.database_url)
            .env("FOUNDRY_AGENTD_API_KEY", &self.api_key)
            .env("FOUNDRY_DATA_DIR", foundry_shared::data_dir())
            .arg("--foundry-url")
            .arg(&self.foundry_url)
            .arg("--control-socket")
            .arg(&socket)
            .arg("--shell-image")
            .arg(&self.shell_image)
            .arg("--desktop-image")
            .arg(&self.desktop_image)
            .kill_on_drop(true)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = command
            .spawn()
            .map_err(|error| format!("cannot start {}: {error}", binary.display()))?;
        if let Some(stdout) = child.stdout.take() {
            pipe_to_log(stdout, log_path.clone());
        }
        if let Some(stderr) = child.stderr.take() {
            pipe_to_log(stderr, log_path);
        }

        let pid = child.id().unwrap_or(0) as i32;
        let agents = Arc::new(Mutex::new(HashSet::new()));
        self.processes.lock().await.insert(
            process_id,
            ManagedProcess {
                pid,
                socket: socket.clone(),
                agents: Arc::clone(&agents),
            },
        );

        let supervisor = Arc::clone(self);
        tokio::spawn(async move {
            let status = child.wait().await;
            let message = match status {
                Ok(status) => format!("agentd exited with {status}"),
                Err(error) => error.to_string(),
            };
            supervisor
                .finalize_process(process_id, pid, false, &message)
                .await;
        });

        // Wait until the control socket accepts commands. The child may take a
        // moment to bind it after exec.
        for _ in 0..100 {
            if send_command(&socket, &AgentdCommand::Ping, Duration::from_secs(1))
                .await
                .is_ok()
            {
                tracing::info!(pid, process_id = %process_id, "agentd process started");
                return Ok((pid, socket));
            }
            if !process_alive(pid) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        terminate(pid);
        Err("agentd control socket did not become ready".to_string())
    }

    async fn remove_agent_from_process(self: &Arc<Self>, id: Uuid) {
        let Some(process_id) = self.agent_process.lock().await.remove(&id) else {
            return;
        };
        let (socket, agents) = match self.processes.lock().await.get(&process_id) {
            Some(process) => (process.socket.clone(), Arc::clone(&process.agents)),
            None => return,
        };

        let _ = send_command(
            &socket,
            &AgentdCommand::RemoveAgent {
                agent_id: id.to_string(),
            },
            CONTROL_TIMEOUT,
        )
        .await;
        agents.lock().await.remove(&id);
    }

    /// Stop an agentd process once no agent is placed in it.
    async fn shutdown_process_if_empty(self: &Arc<Self>, process_id: Uuid) {
        let process = {
            let processes = self.processes.lock().await;
            processes.get(&process_id).map(|process| {
                (
                    process.pid,
                    process.socket.clone(),
                    Arc::clone(&process.agents),
                )
            })
        };
        let Some((pid, socket, agents)) = process else {
            return;
        };
        if !agents.lock().await.is_empty() {
            return;
        }
        let _ = send_command(&socket, &AgentdCommand::Shutdown, CONTROL_TIMEOUT).await;
        // `restart` starts the agent again immediately; it must not find the
        // old process still alive and add the worker to a process that is
        // already exiting.
        for _ in 0..50 {
            if !process_alive(pid) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        if process_alive(pid) && is_agentd(pid) {
            terminate(pid);
        }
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
    pub async fn stop_pid(self: &Arc<Self>, id: Uuid, _pid: i32) {
        let _lifecycle = self.lifecycle.lock().await;
        self.stopping.lock().await.insert(id);
        let process_id = self.agent_process.lock().await.get(&id).copied();
        self.remove_agent_from_process(id).await;
        self.running.lock().await.remove(&id);
        self.stopping.lock().await.remove(&id);
        if let Some(process_id) = process_id {
            self.shutdown_process_if_empty(process_id).await;
        }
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
}

async fn send_command(
    socket: &Path,
    command: &AgentdCommand,
    timeout: Duration,
) -> Result<AgentdReply, String> {
    let exchange = async {
        let mut stream = UnixStream::connect(socket)
            .await
            .map_err(|error| format!("cannot connect to {}: {error}", socket.display()))?;
        let mut payload = serde_json::to_vec(command)
            .map_err(|error| format!("cannot encode agentd command: {error}"))?;
        payload.push(b'\n');
        stream
            .write_all(&payload)
            .await
            .map_err(|error| format!("cannot write agentd command: {error}"))?;

        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader
            .read_line(&mut line)
            .await
            .map_err(|error| format!("cannot read agentd reply: {error}"))?;
        serde_json::from_str(line.trim()).map_err(|error| format!("invalid agentd reply: {error}"))
    };

    match tokio::time::timeout(timeout, exchange).await {
        Ok(Ok(AgentdReply::Ok)) => Ok(AgentdReply::Ok),
        Ok(Ok(reply @ AgentdReply::Error { .. })) => Err(match reply {
            AgentdReply::Error { message } => message,
            AgentdReply::Ok => unreachable!(),
        }),
        Ok(Err(error)) => Err(error),
        Err(_) => Err(format!(
            "agentd did not answer within {}s",
            timeout.as_secs()
        )),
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
    use tokio::net::UnixListener;

    #[test]
    fn a_start_without_a_model_key_asks_the_role_catalog() {
        // The list itself and its membership checks live in `platform_agents`, next to the
        // templates that declare the roles; this only pins that `start` asks it.
        assert!(!role_needs_model("development_iteration:inspector"));
        assert!(!role_needs_model("triage:waiter"));
        assert!(role_needs_model("code_develop:task_developer"));
        assert!(role_needs_model("triage:classifier"));
    }

    #[tokio::test]
    async fn control_socket_round_trips_a_command() {
        let path = std::env::temp_dir().join(format!(
            "foundry-agentd-control-{}.sock",
            Uuid::now_v7().simple()
        ));
        let listener = UnixListener::bind(&path).expect("bind control socket");

        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept");
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            reader.read_line(&mut line).await.expect("read command");
            let command: AgentdCommand = serde_json::from_str(line.trim()).expect("parse command");
            assert_eq!(command, AgentdCommand::Ping);

            let mut stream = reader.into_inner();
            let mut response = serde_json::to_vec(&AgentdReply::Ok).expect("encode reply");
            response.push(b'\n');
            stream.write_all(&response).await.expect("write reply");
        });

        let reply = send_command(&path, &AgentdCommand::Ping, Duration::from_secs(2))
            .await
            .expect("send command");
        assert_eq!(reply, AgentdReply::Ok);
        server.await.expect("server task");
        let _ = std::fs::remove_file(path);
    }
}
