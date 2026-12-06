//! A managed agent process, or a host for several agents.
//!
//! The control-plane supervisor either starts this binary for one agent
//! (`--agent-id` plus `FOUNDRY_AGENTD_FOUNDRY_TOKEN`) or, in the normal
//! deployment, starts one process with `--control-socket` and sends it
//! [`AgentdCommand`]s. In control mode it loads each agent's definition,
//! model, prompt, recorded tool list and session token from the supervisor and
//! runs one worker per agent in this process.

mod services;

use async_trait::async_trait;
use clap::Parser;
use foundry_adapter_postgres::{AssignedTask, PostgresStore};
use foundry_agent_runtime::{
    AgentRunRequest, AgentRuntime, CodeTool, DevelopmentPoolBatchTool, FoundryClient,
    GitMergeRequestTool, IssueCommentTool, IssueCreateTool, IssueGetTool, IssueListTool,
    IssueTransitionTool, IssueTriageBatchTool, IssueTriageResultTool, MergeRequestTool,
    ProjectTool, ReadImageTool, Shell, ShellOutput, ShellTool, TaskAddLinkTool,
    TaskAllowedOperationsTool, TaskChildrenTool, TaskCommentTool, TaskCreateFollowUpTool,
    TaskGetTool, TaskHistoryTool, TaskLinksListTool, TaskOperationTool, TaskSpawnChildrenTool,
    TaskTool, Tool, ToolError, ToolRegistry,
};
use foundry_domain::{AgentDefinition, AgentdCommand, AgentdReply};
use graph_lang::def::CapsuleKind;
use graph_lang::llm::{OpenAiCompatibleConfig, OpenAiCompatibleModel, ProviderProfile};
use linux_capsule::{Input as CapsuleInput, LinuxCapsule};
use services::{
    ServiceCapsules, ServiceLogsTool, ServiceStartTool, ServiceStatusTool, ServiceStopTool,
};

use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::Mutex;
use tracing::Instrument;
use uuid::Uuid;

#[derive(Debug, Parser)]
struct Cli {
    /// Postgres connection string. It carries the database password, so the control plane
    /// hands it over in `FOUNDRY_AGENTD_DATABASE_URL`; the flag stays for manual runs.
    #[arg(long)]
    database_url: Option<String>,
    #[arg(long)]
    foundry_url: String,
    /// One-agent mode: the agent account's session token. Also readable from
    /// `FOUNDRY_AGENTD_FOUNDRY_TOKEN`.
    #[arg(long)]
    foundry_token: Option<String>,
    /// One-agent mode. Control mode leaves this out and uses `--control-socket`.
    #[arg(long)]
    agent_id: Option<Uuid>,
    /// One-agent mode: the project whose API supplies the agent definition.
    #[arg(long)]
    project_id: Option<Uuid>,
    /// Multi-agent mode: the Unix socket the supervisor sends commands to.
    #[arg(long)]
    control_socket: Option<PathBuf>,
    #[arg(long)]
    shell_image: String,
    /// The platform model key. Also readable from `FOUNDRY_AGENTD_API_KEY`.
    #[arg(long)]
    api_key: Option<String>,
}

#[derive(Clone)]
struct Config {
    database_url: String,
    foundry_url: String,
    shell_image: String,
    api_key: String,
    control_socket: Option<PathBuf>,
    /// One-agent mode only. Control mode receives tokens over the socket.
    single_agent: Option<(Uuid, String)>,
    /// One-agent mode only. Control mode receives this with each AddAgent.
    project_id: Option<Uuid>,
}

/// Where a secret comes from: the environment first, the flag as a fallback.
///
/// Secrets must not travel in `argv`. On Linux `/proc/<pid>/cmdline` is world-readable, so
/// every local account - and every tool that records command lines - could read this
/// process's session token and the platform model key for its whole lifetime, which is
/// exactly what these two values are not supposed to allow. The control plane therefore
/// passes them in the environment; the flags remain so an operator can still start agentd
/// by hand.
fn secret(cli: Option<String>, variable: &str) -> anyhow::Result<String> {
    if let Some(value) = cli.filter(|value| !value.is_empty()) {
        return Ok(value);
    }
    match std::env::var(variable) {
        Ok(value) if !value.is_empty() => Ok(value),
        _ => anyhow::bail!("{variable} is not set"),
    }
}

impl Config {
    fn from_args() -> anyhow::Result<Self> {
        let cli = Cli::parse();
        let single_agent = match cli.agent_id {
            Some(agent_id) => Some((
                agent_id,
                secret(cli.foundry_token, "FOUNDRY_AGENTD_FOUNDRY_TOKEN")?,
            )),
            None => {
                if cli.control_socket.is_none() {
                    anyhow::bail!("either --control-socket or --agent-id is required");
                }
                None
            }
        };
        if single_agent.is_some() && cli.project_id.is_none() {
            anyhow::bail!("--project-id is required with --agent-id");
        }

        Ok(Self {
            database_url: secret(cli.database_url, "FOUNDRY_AGENTD_DATABASE_URL")?,
            foundry_url: cli.foundry_url,
            shell_image: cli.shell_image,
            api_key: secret(cli.api_key, "FOUNDRY_AGENTD_API_KEY")?,
            control_socket: cli.control_socket,
            single_agent,
            project_id: cli.project_id,
        })
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    foundry_shared::init_agent_tracing_with_agent_files(
        "foundry_agentd=info,foundry_agent_runtime=info,graph_lang=info",
        foundry_shared::AgentLogFiles::default_dir(),
    );
    #[cfg(target_os = "linux")]
    {
        // If the control plane exits without running Drop (Ctrl-C, SIGTERM,
        // crash), the kernel terminates this agentd as well. Check the parent
        // after installing the hook to close the race where it already died.
        unsafe {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM, 0, 0, 0);
        }
        if unsafe { libc::getppid() } == 1 {
            return Ok(());
        }
    }
    let config = Config::from_args()?;
    // One process hosts several agents, so the pool is shared by every worker.
    let store =
        Arc::new(PostgresStore::connect_with_max_connections(&config.database_url, 16).await?);

    // Every agent is a `LocalSet` task on this one thread. Graph futures hold
    // `Rc` and a Lua state, so they cannot be `tokio::spawn`ed on a
    // multi-threaded runtime; a local set runs them concurrently without
    // dedicating a thread to each.
    tokio::task::LocalSet::new()
        .run_until(run_agentd(store, config))
        .await
}

async fn run_agentd(store: Arc<PostgresStore>, config: Config) -> anyhow::Result<()> {
    if let Some(socket) = config.control_socket.clone() {
        return run_control_server(store, config, socket).await;
    }

    let (agent_id, token) = config
        .single_agent
        .clone()
        .expect("Config::from_args requires one-agent mode or a control socket");
    let project_id = config
        .project_id
        .expect("Config::from_args requires a project in one-agent mode");
    let worker = start_worker(Arc::clone(&store), config, agent_id, project_id, token);
    let mut task = worker.task;
    let heartbeat = spawn_heartbeat(Arc::clone(&store), vec![agent_id]);

    tokio::select! {
        _ = &mut task => {},
        _ = shutdown_requested() => {
            task.abort();
            let _ = store.agent_process_stopped(agent_id).await;
        }
    }

    heartbeat.abort();
    Ok(())
}

/// One running agent inside this process.
struct Worker {
    task: tokio::task::JoinHandle<()>,
    wake: Arc<tokio::sync::Notify>,
}

impl Worker {
    fn abort(self) {
        self.task.abort();
    }
}

type WorkerTable = Arc<Mutex<HashMap<Uuid, Worker>>>;

async fn run_control_server(
    store: Arc<PostgresStore>,
    config: Config,
    socket: PathBuf,
) -> anyhow::Result<()> {
    if let Some(parent) = socket.parent() {
        foundry_shared::ensure_private_dir(parent).map_err(|error| {
            anyhow::anyhow!(
                "cannot create agentd control directory {}: {error}",
                parent.display()
            )
        })?;
    }
    let _ = std::fs::remove_file(&socket);

    let listener = UnixListener::bind(&socket)
        .map_err(|error| anyhow::anyhow!("cannot bind {}: {error}", socket.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))?;
    }

    let workers: WorkerTable = Arc::new(Mutex::new(HashMap::new()));
    let heartbeat = spawn_heartbeat_for_workers(Arc::clone(&store), Arc::clone(&workers));
    let shutdown = Arc::new(tokio::sync::Notify::new());

    tracing::info!(socket = %socket.display(), "agentd control server started");

    loop {
        tokio::select! {
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, _)) => {
                        tokio::task::spawn_local(handle_control_connection(
                            stream,
                            Arc::clone(&store),
                            config.clone(),
                            Arc::clone(&workers),
                            Arc::clone(&shutdown),
                        ));
                    }
                    Err(error) => {
                        // One failed accept must not take every hosted agent down.
                        tracing::warn!(%error, "agentd control accept failed");
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                }
            }
            _ = shutdown.notified() => break,
            _ = shutdown_requested() => break,
        }
    }

    heartbeat.abort();
    let mut workers = workers.lock().await;
    for (agent_id, worker) in workers.drain() {
        worker.abort();
        let _ = store.agent_process_stopped(agent_id).await;
    }
    let _ = std::fs::remove_file(&socket);
    tracing::info!("agentd control server stopped");
    Ok(())
}

async fn handle_control_connection(
    stream: UnixStream,
    store: Arc<PostgresStore>,
    config: Config,
    workers: WorkerTable,
    shutdown: Arc<tokio::sync::Notify>,
) {
    if let Err(error) =
        handle_control_connection_inner(stream, store, config, workers, shutdown).await
    {
        tracing::warn!(%error, "agentd control command failed");
    }
}

async fn handle_control_connection_inner(
    stream: UnixStream,
    store: Arc<PostgresStore>,
    config: Config,
    workers: WorkerTable,
    shutdown: Arc<tokio::sync::Notify>,
) -> anyhow::Result<()> {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).await?;
    let command: AgentdCommand = serde_json::from_str(line.trim())
        .map_err(|error| anyhow::anyhow!("invalid control command: {error}"))?;

    let (reply, stop_server) = match command {
        AgentdCommand::Ping => (AgentdReply::Ok, false),
        AgentdCommand::AddAgent {
            agent_id,
            token,
            project_id,
        } => {
            let reply = match (Uuid::parse_str(&agent_id), Uuid::parse_str(&project_id)) {
                (Ok(agent_id), Ok(project_id)) => {
                    // A replacement must not leave the old worker (and its
                    // capsule) running while the new one is being built.
                    if let Some(previous) = workers.lock().await.remove(&agent_id) {
                        previous.abort();
                    }
                    let worker = start_worker(
                        Arc::clone(&store),
                        config.clone(),
                        agent_id,
                        project_id,
                        token,
                    );
                    workers.lock().await.insert(agent_id, worker);
                    AgentdReply::Ok
                }
                (Err(error), _) => AgentdReply::error(format!("invalid agent id: {error}")),
                (_, Err(error)) => AgentdReply::error(format!("invalid project id: {error}")),
            };
            (reply, false)
        }
        AgentdCommand::WakeAgent { agent_id } => match Uuid::parse_str(&agent_id) {
            Ok(agent_id) => {
                if let Some(worker) = workers.lock().await.get(&agent_id) {
                    worker.wake.notify_one();
                }
                (AgentdReply::Ok, false)
            }
            Err(error) => (
                AgentdReply::error(format!("invalid agent id: {error}")),
                false,
            ),
        },
        AgentdCommand::RemoveAgent { agent_id } => match Uuid::parse_str(&agent_id) {
            Ok(agent_id) => {
                if let Some(worker) = workers.lock().await.remove(&agent_id) {
                    worker.abort();
                }
                let _ = store.agent_process_stopped(agent_id).await;
                (AgentdReply::Ok, false)
            }
            Err(error) => (
                AgentdReply::error(format!("invalid agent id: {error}")),
                false,
            ),
        },
        AgentdCommand::Shutdown => {
            let mut workers = workers.lock().await;
            for (agent_id, worker) in workers.drain() {
                worker.abort();
                let _ = store.agent_process_stopped(agent_id).await;
            }
            (AgentdReply::Ok, true)
        }
    };

    let mut stream = reader.into_inner();
    let mut response = serde_json::to_vec(&reply)?;
    response.push(b'\n');
    stream.write_all(&response).await?;

    if stop_server {
        shutdown.notify_waiters();
    }

    Ok(())
}

fn start_worker(
    store: Arc<PostgresStore>,
    config: Config,
    agent_id: Uuid,
    project_id: Uuid,
    token: String,
) -> Worker {
    let worker_store = Arc::clone(&store);
    let wake = Arc::new(tokio::sync::Notify::new());
    let worker_wake = Arc::clone(&wake);
    // The span carries the id the per-agent log layer needs to route this
    // worker's events away from the shared agentd stream.
    let span = tracing::info_span!("agent", agent_id = %agent_id);
    let task = tokio::task::spawn_local(
        async move {
            let prepared = prepare_worker(
                Arc::clone(&worker_store),
                config.clone(),
                agent_id,
                project_id,
                token.clone(),
            )
            .await;
            let (definition, model, capsules) = match prepared {
                Ok(prepared) => prepared,
                Err(error) => {
                    tracing::warn!(agent_id = %agent_id, %error, "agent worker failed to start");
                    // The supervisor recorded the agent as starting when it added
                    // it; this is what turns that into a visible failure.
                    let _ = worker_store
                        .agent_process_failed(agent_id, &error.to_string())
                        .await;
                    return;
                }
            };

            let _ = worker_store.agent_process_idle(agent_id).await;
            let result = run_agent_watcher(
                Arc::clone(&worker_store),
                &config,
                &definition,
                &token,
                model,
                capsules,
                worker_wake,
            )
            .await;

            if let Err(error) = result {
                tracing::warn!(agent_id = %agent_id, %error, "agent worker stopped");
            }
        }
        .instrument(span),
    );

    Worker { task, wake }
}

/// Load one agent's definition and build its model and shell.
///
/// This runs inside the worker task, not in the control connection: adding an
/// agent to a running process must not block on capsule creation.
async fn prepare_worker(
    _store: Arc<PostgresStore>,
    config: Config,
    agent_id: Uuid,
    project_id: Uuid,
    token: String,
) -> anyhow::Result<(AgentDefinition, Arc<OpenAiCompatibleModel>, AgentCapsules)> {
    let client = FoundryClient::new(&config.foundry_url, &token, project_id.to_string());
    let definition = client
        .agent_definition(agent_id)
        .await
        .map_err(|error| anyhow::anyhow!("cannot load agent definition: {error}"))?;
    let definition: AgentDefinition = serde_json::from_value(definition)
        .map_err(|error| anyhow::anyhow!("invalid agent definition: {error}"))?;
    if !definition.enabled {
        anyhow::bail!("agent definition {} is disabled", definition.name);
    }

    // Which vendor extensions the endpoint speaks is decided here, where the
    // agent's model configuration is read, and carried in the config: the wire
    // layer does not guess it from the URL or the model name.
    let model_config = OpenAiCompatibleConfig::new(
        definition.model_base_url.clone(),
        config.api_key.clone(),
        definition.model_name.clone(),
    )
    .with_provider(ProviderProfile::for_endpoint(
        &definition.model_base_url,
        &definition.model_name,
    ));
    let model = Arc::new(OpenAiCompatibleModel::new(model_config)?);

    let relative = foundry_agent_runtime::graph_file_for_role(&definition.role)
        .ok_or_else(|| anyhow::anyhow!("role {} has no agent graph", definition.role))?;
    let graph = agents_dir().join(relative);
    let capsules = foundry_agent_runtime::graph_runtime::graph_capsules(&graph).await?;
    // `capsule browser` and `capsule desktop` are declarations this runtime has
    // no implementation for. Building a headless shell for them anyway would
    // make "declared a desktop capsule" and "declared nothing" indistinguishable
    // at run time, so the worker fails here where the role author can read it
    // instead of degrading silently.
    if let Some(refused) = refused_capsule(&capsules, &definition.role, &graph) {
        return Err(refused);
    }
    let needs_shell = capsules.contains(&CapsuleKind::Shell);
    // A graph may ask for the service capsule on its own: the service tools
    // only need the agent's workspace and the configured image, not the shell
    // container they are reached through.
    let needs_services = needs_shell || capsules.contains(&CapsuleKind::Service);
    // Both capsule kinds mount the same agent home, so it is created once here,
    // 0700, before either capsule can see it: a graph that only declares
    // `capsule service` must not get a world-readable workspace just because the
    // shell path was the one that used to call `ensure_private_dir`.
    let workspace = agent_workspace(agent_id, needs_services)?;
    let shell = if needs_shell {
        let shell = create_shell(&config, agent_id, &workspace).await?;
        install_arche_credential(&config, &definition, &token, &shell).await?;
        install_git_credential(&config, &definition, &token, &shell).await?;
        Some(shell)
    } else {
        None
    };
    // The service capsules belong to the agent, not to one task: a service
    // started in one round must still be readable and stoppable in the next.
    let services = if needs_services {
        Some(ServiceCapsules::new(
            agent_id.to_string(),
            config.shell_image.clone(),
            workspace,
        ))
    } else {
        None
    };

    tracing::info!(
        agent = %definition.name,
        agent_id = %agent_id,
        role = %definition.role,
        shell = needs_shell,
        services = needs_services,
        "agent worker starting"
    );

    Ok((definition, model, AgentCapsules { shell, services }))
}

fn spawn_heartbeat(store: Arc<PostgresStore>, agents: Vec<Uuid>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(15));
        loop {
            interval.tick().await;
            for agent_id in &agents {
                let _ = store.agent_process_heartbeat(*agent_id).await;
            }
        }
    })
}

fn spawn_heartbeat_for_workers(
    store: Arc<PostgresStore>,
    workers: WorkerTable,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(15));
        loop {
            interval.tick().await;
            let agents = workers.lock().await.keys().copied().collect::<Vec<_>>();
            for agent_id in agents {
                let _ = store.agent_process_heartbeat(agent_id).await;
            }
        }
    })
}

/// The agent home both capsule kinds mount, created 0700 when a capsule needs it.
///
/// `create_dir_all` plus `set_permissions(0o700)` is `ensure_private_dir`; the
/// capsule side only does `create_dir_all`, so doing it here is what keeps the
/// workspace private on both paths. With no capsule the home is left alone, as
/// before.
fn agent_workspace(agent_id: Uuid, needed: bool) -> anyhow::Result<PathBuf> {
    let workspace = foundry_shared::default_agent_workspace_dir(&agent_id.to_string());
    if needed {
        private_workspace(&workspace)?;
    }
    Ok(workspace)
}

/// Create `workspace`, readable and writable only by the current user.
fn private_workspace(workspace: &Path) -> anyhow::Result<()> {
    foundry_shared::ensure_private_dir(workspace).map_err(|error| {
        anyhow::anyhow!(
            "cannot create agent workspace {}: {error}",
            workspace.display()
        )
    })
}

/// Create the headless shell capsule an agent's workspace lives in.
///
/// `capsule shell` is the only declaration this builds; `capsule browser` and
/// `capsule desktop` are refused in [`refused_capsule`] before this is called.
async fn create_shell(
    config: &Config,
    agent_id: Uuid,
    workspace: &Path,
) -> anyhow::Result<Arc<dyn Shell>> {
    let labels = vec![("foundry.agent_id".to_string(), agent_id.to_string())];
    let capsule = LinuxCapsule::headless_with_image_workspace_labels_and_volumes(
        config.shell_image.clone(),
        workspace,
        labels,
        cargo_cache_volumes(),
    )
    .await?;
    tracing::info!(
        agent_id = %agent_id,
        capsule = "headless",
        "capsule created"
    );
    Ok(Arc::new(CapsuleShell { capsule }))
}

/// Host cargo cache shared with capsules.
///
/// The registry, git db and cargo's own lock/global-cache files are mounted at
/// the image's `CARGO_HOME` (`/usr/local/cargo`), so host and capsule builds
/// coordinate through the same package-cache lock instead of racing.
fn cargo_cache_volumes() -> Vec<(std::path::PathBuf, String)> {
    let Some(home) = std::env::var_os("HOME") else {
        return Vec::new();
    };
    let cargo = std::env::var_os("CARGO_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(home).join(".cargo"));
    if !cargo.is_dir() {
        return Vec::new();
    }
    let mut volumes = Vec::new();
    for (name, container) in [
        ("registry", "/usr/local/cargo/registry"),
        ("git", "/usr/local/cargo/git"),
    ] {
        let path = cargo.join(name);
        if std::fs::create_dir_all(&path).is_ok() {
            volumes.push((path, container.to_string()));
        }
    }
    for (name, container) in [
        (".package-cache", "/usr/local/cargo/.package-cache"),
        (
            ".package-cache-mutate",
            "/usr/local/cargo/.package-cache-mutate",
        ),
    ] {
        let path = cargo.join(name);
        if std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .is_ok()
        {
            volumes.push((path, container.to_string()));
        }
    }
    let global = cargo.join(".global-cache");
    if global.is_file() {
        volumes.push((global, "/usr/local/cargo/.global-cache".to_string()));
    }
    volumes
}

/// The capsule kinds this runtime cannot honour, as an error a role author can
/// act on.
///
/// The graph language knows `capsule browser` and `capsule desktop`, but agentd
/// implements neither: it builds headless shell capsules (`capsule shell`) and
/// service capsules (`capsule service`). Before this check existed, a graph
/// that declared one of them silently got a headless shell capsule, so the
/// declaration had no observable effect. Returning an error keeps the
/// declaration honest: it fails at worker preparation, naming the role, the
/// kind and the graph, and the graph has to change or the capability has to be
/// built.
fn refused_capsule(capsules: &[CapsuleKind], role: &str, graph: &Path) -> Option<anyhow::Error> {
    let refused: Vec<&str> = capsules
        .iter()
        .filter(|kind| matches!(kind, CapsuleKind::Browser | CapsuleKind::Desktop))
        .map(|kind| kind.as_str())
        .collect();
    if refused.is_empty() {
        return None;
    }
    let declared = refused
        .iter()
        .map(|kind| format!("`capsule {kind}`"))
        .collect::<Vec<_>>()
        .join(", ");
    Some(anyhow::anyhow!(
        "role {role} declares {declared} in {}, which this runtime does not provide: agentd \
         builds headless shell capsules (`capsule shell`) and service capsules \
         (`capsule service`) only",
        graph.display()
    ))
}

const RUNTIME_DIR: &str = "/run/foundry";
const ARCHE_KEY_PATH: &str = "/run/foundry/arche_key";
const ARCHE_KNOWN_HOSTS_PATH: &str = "/run/foundry/arche_known_hosts";
const GIT_KEY_PATH: &str = "/run/foundry/git_key";
const GIT_PUBLIC_KEY_PATH: &str = "/run/foundry/git_key.pub";
const GIT_KNOWN_HOSTS_PATH: &str = "/run/foundry/git_known_hosts";
const GIT_URL_PATH: &str = "/run/foundry/git_url";
const GIT_CREDENTIALS_PATH: &str = "/run/foundry/git-credentials";

/// Install the account's Arche SSH key once, for the shell's lifetime.
/// The key is the agent's, not the task's, so task cleanup leaves it alone.
async fn install_arche_credential(
    config: &Config,
    definition: &AgentDefinition,
    token: &str,
    shell: &Arc<dyn Shell>,
) -> anyhow::Result<()> {
    let client = FoundryClient::new(
        &config.foundry_url,
        token,
        definition.project_id.to_string(),
    );
    let credential = client
        .agent_arche_credential(definition.id)
        .await
        .map_err(|error| anyhow::anyhow!("cannot fetch Arche credential: {error}"))?;
    let private_key = credential
        .get("private_key")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| anyhow::anyhow!("Arche credential has no private key"))?;
    let known_hosts = credential
        .get("known_hosts")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| anyhow::anyhow!("Arche credential has no known_hosts"))?;
    let url = credential
        .get("url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());

    shell_ok(
        shell,
        format!("mkdir -p {RUNTIME_DIR} && chmod 700 {RUNTIME_DIR}"),
    )
    .await?;
    // The key itself, and each of its body lines: `cat` prints it line by line, so the
    // whole-key redaction alone would miss everything an output line carries.
    remember_secret(private_key.trim());
    for line in private_key.lines() {
        remember_secret(line);
    }
    upload_text(
        shell,
        ARCHE_KEY_PATH,
        &format!("{}\n", private_key.trim_end()),
    )
    .await?;
    upload_text(shell, ARCHE_KNOWN_HOSTS_PATH, known_hosts).await?;
    shell_ok(
        shell,
        format!(
            "chmod 600 {} {}",
            shell_quote(ARCHE_KEY_PATH),
            shell_quote(ARCHE_KNOWN_HOSTS_PATH)
        ),
    )
    .await?;

    if let Some((host, user, port)) = url.and_then(ssh_target) {
        let mut block = format!(
            "# >>> foundry-arche\nMatch host {host} user {user}\n  IdentityFile {key}\n  UserKnownHostsFile {known}\n  IdentitiesOnly yes\n  StrictHostKeyChecking yes\n",
            key = ARCHE_KEY_PATH,
            known = ARCHE_KNOWN_HOSTS_PATH,
        );
        if port != 22 {
            block.push_str(&format!("  Port {port}\n"));
        }
        block.push_str("# <<< foundry-arche\n");
        shell_ok(
            shell,
            format!(
                "mkdir -p ~/.ssh && chmod 700 ~/.ssh && touch ~/.ssh/config && chmod 600 ~/.ssh/config && \
                 sed -i '/^# >>> foundry-arche$/,/^# <<< foundry-arche$/d' ~/.ssh/config && \
                 printf '%s' {} >> ~/.ssh/config",
                shell_quote(&block)
            ),
        )
        .await?;
    }

    // A project's URL can change when the deployment moves its SSH endpoint,
    // so refresh the workspace remote from the credential.
    if let Some(url) = url {
        let workspace = "/home/project".to_owned();
        let config = format!("{workspace}/.arche/config");
        shell_ok(
            shell,
            format!(
                "if [ -f {} ] && command -v arche >/dev/null 2>&1; then \
                 (cd {} && arche remote add {}); fi",
                shell_quote(&config),
                shell_quote(&workspace),
                shell_quote(url)
            ),
        )
        .await?;
    }
    Ok(())
}

async fn install_git_credential(
    config: &Config,
    definition: &AgentDefinition,
    token: &str,
    shell: &Arc<dyn Shell>,
) -> anyhow::Result<()> {
    let client = FoundryClient::new(
        &config.foundry_url,
        token,
        definition.project_id.to_string(),
    );
    let credential = client
        .agent_git_credential(definition.id)
        .await
        .map_err(|error| anyhow::anyhow!("cannot fetch Git credential: {error}"))?;
    let private_key = credential
        .get("private_key")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| anyhow::anyhow!("Git credential has no private key"))?;
    let public_key = credential
        .get("public_key")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| anyhow::anyhow!("Git credential has no public key"))?;
    let known_hosts = credential
        .get("known_hosts")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| anyhow::anyhow!("Git credential has no known_hosts"))?;
    let url = credential
        .get("url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());

    shell_ok(
        shell,
        format!("mkdir -p {RUNTIME_DIR} && chmod 700 {RUNTIME_DIR}"),
    )
    .await?;
    remember_secret(private_key.trim());
    for line in private_key.lines() {
        remember_secret(line);
    }
    upload_text(
        shell,
        GIT_KEY_PATH,
        &format!("{}\n", private_key.trim_end()),
    )
    .await?;
    upload_text(
        shell,
        GIT_PUBLIC_KEY_PATH,
        &format!("{}\n", public_key.trim_end()),
    )
    .await?;
    upload_text(shell, GIT_KNOWN_HOSTS_PATH, known_hosts).await?;
    shell_ok(
        shell,
        format!(
            "chmod 600 {} {} && chmod 644 {}",
            shell_quote(GIT_KEY_PATH),
            shell_quote(GIT_KNOWN_HOSTS_PATH),
            shell_quote(GIT_PUBLIC_KEY_PATH),
        ),
    )
    .await?;
    if let Some(url) = url {
        upload_text(shell, GIT_URL_PATH, &format!("{url}\n")).await?;
        shell_ok(shell, format!("chmod 644 {}", shell_quote(GIT_URL_PATH))).await?;
    }

    if let Some((host, user, port)) = url.and_then(ssh_target) {
        let mut block = format!(
            "# >>> fornax-git\nMatch host {host} user {user}\n  IdentityFile {key}\n  UserKnownHostsFile {known}\n  IdentitiesOnly yes\n  StrictHostKeyChecking yes\n",
            key = GIT_KEY_PATH,
            known = GIT_KNOWN_HOSTS_PATH,
        );
        if port != 22 {
            block.push_str(&format!("  Port {port}\n"));
        }
        block.push_str("# <<< fornax-git\n");
        shell_ok(
            shell,
            format!(
                "mkdir -p ~/.ssh && chmod 700 ~/.ssh && touch ~/.ssh/config && chmod 600 ~/.ssh/config && \
                 sed -i '/^# >>> fornax-git$/,/^# <<< fornax-git$/d' ~/.ssh/config && \
                 printf '%s' {} >> ~/.ssh/config",
                shell_quote(&block)
            ),
        )
        .await?;
    }
    Ok(())
}

fn ssh_target(url: &str) -> Option<(String, String, u16)> {
    if let Some(rest) = url.strip_prefix("ssh://") {
        let (authority, _) = rest.split_once('/')?;
        let (user, host_port) = authority
            .rsplit_once('@')
            .unwrap_or(("foundry-arche", authority));
        let (host, port) = match host_port.rsplit_once(':') {
            Some((host, port)) => (host, port.parse().ok()?),
            None => (host_port, 22),
        };
        return Some((host.to_owned(), user.to_owned(), port));
    }

    let (user_host, _) = url.split_once(':')?;
    let (user, host) = user_host.rsplit_once('@')?;
    if host.is_empty() {
        return None;
    }
    Some((host.to_owned(), user.to_owned(), 22))
}

/// One shell command may run for at most an hour.
const SHELL_TIMEOUT: Duration = Duration::from_secs(60 * 60);

struct CapsuleShell {
    capsule: LinuxCapsule,
}

#[async_trait]
impl Shell for CapsuleShell {
    async fn upload(&self, local: &Path, container_path: &str) -> Result<(), ToolError> {
        self.capsule
            .upload(local, container_path)
            .await
            .map_err(|error| ToolError::Failed(error.to_string()))
    }

    async fn download(&self, container_path: &str, local: &Path) -> Result<(), ToolError> {
        self.capsule
            .download(container_path, local)
            .await
            .map_err(|error| ToolError::Failed(error.to_string()))
    }

    async fn screenshot(&self) -> Result<Vec<u8>, ToolError> {
        self.capsule
            .screenshot()
            .await
            .map_err(|error| ToolError::Failed(error.to_string()))
    }

    async fn input(&self, input: foundry_agent_runtime::ShellInput) -> Result<(), ToolError> {
        let input = match input {
            foundry_agent_runtime::ShellInput::Move { x, y } => CapsuleInput::Move { x, y },
            foundry_agent_runtime::ShellInput::Click { x, y, button } => {
                CapsuleInput::Click { x, y, button }
            }
            foundry_agent_runtime::ShellInput::Scroll { x, y, delta } => {
                CapsuleInput::Scroll { x, y, delta }
            }
            foundry_agent_runtime::ShellInput::Key { key } => CapsuleInput::Key { key },
            foundry_agent_runtime::ShellInput::Text { text } => CapsuleInput::Text { text },
        };
        self.capsule
            .input(input)
            .await
            .map_err(|error| ToolError::Failed(error.to_string()))
    }

    async fn exec(&self, command: &str) -> Result<ShellOutput, ToolError> {
        // Stream callbacks run outside the worker future, so carry the agent
        // span into them explicitly for per-agent log routing.
        let span = tracing::Span::current();
        let future = self.capsule.exec_streaming(command, move |_stream, line| {
            let _entered = span.enter();
            if !line.is_empty() {
                tracing::info!(target: "foundry_agentd::shell", "{}", redact_log_line(line));
            }
        });
        let output = match tokio::time::timeout(SHELL_TIMEOUT, future).await {
            Ok(result) => result.map_err(|error| ToolError::Failed(error.to_string()))?,
            Err(_) => {
                return Err(ToolError::Failed(
                    "shell command timed out after 1 hour".to_owned(),
                ));
            }
        };
        Ok(ShellOutput {
            exit_code: output.status,
            stdout: output.stdout_string(),
            stderr: output.stderr_string(),
        })
    }
}

/// The capsule-backed capabilities of one agent worker.
///
/// `shell` is `Some` only when the role's graph declares the `shell` capsule.
/// The service capsules and the `service_*` tools are built when the graph
/// declares `shell` or `service` (the service tools need only the workspace and
/// the configured image), and live as long as the worker (not one task), so a
/// service started in one round can still be inspected or stopped in the next.
#[derive(Clone)]
struct AgentCapsules {
    shell: Option<Arc<dyn Shell>>,
    services: Option<Arc<ServiceCapsules>>,
}

/// Agent mode: no durable queue. Scan once on start, then whenever the
/// control plane wakes this worker after a stage change; each scan inspects
/// the tasks where this definition is an active actor and decides what to do.
async fn run_agent_watcher(
    store: Arc<PostgresStore>,
    config: &Config,
    definition: &AgentDefinition,
    token: &str,
    model: Arc<OpenAiCompatibleModel>,
    capsules: AgentCapsules,
    wake: Arc<tokio::sync::Notify>,
) -> anyhow::Result<()> {
    let mut handled: HashMap<Uuid, TaskFingerprint> = HashMap::new();
    loop {
        scan_assigned_tasks(
            Arc::clone(&store),
            config,
            definition,
            token,
            Arc::clone(&model),
            capsules.clone(),
            &mut handled,
        )
        .await;
        tokio::select! {
            _ = wake.notified() => {}
            _ = shutdown_requested() => return Ok(()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TaskFingerprint {
    stage: Option<String>,
    state: String,
    updated_at: i128,
    last_human_comment_id: Option<Uuid>,
}

async fn scan_assigned_tasks(
    store: Arc<PostgresStore>,
    config: &Config,
    definition: &AgentDefinition,
    token: &str,
    model: Arc<OpenAiCompatibleModel>,
    capsules: AgentCapsules,
    handled: &mut HashMap<Uuid, TaskFingerprint>,
) {
    let tasks = match store.assigned_active_tasks(definition.id).await {
        Ok(tasks) => tasks,
        Err(error) => {
            tracing::warn!(error = %error, "cannot list assigned tasks");
            return;
        }
    };
    for task in tasks {
        let fingerprint = TaskFingerprint {
            stage: task.stage.clone(),
            state: task.state.clone(),
            updated_at: task.updated_at.unix_timestamp_nanos(),
            last_human_comment_id: task.last_human_comment_id,
        };
        if handled.get(&task.task_id) == Some(&fingerprint) {
            continue;
        }
        handled.insert(task.task_id, fingerprint);
        let _ = store.agent_process_busy(definition.id).await;
        if let Err(error) = execute_task(
            config,
            definition,
            token,
            Arc::clone(&model),
            capsules.clone(),
            &task,
        )
        .await
        {
            tracing::warn!(task_id = %task.task_id, error = %error, "agent task execution failed");
            // A round that could not start (no credentials, no workspace) is
            // the same silent stop as a node failure: report it the same way.
            let client =
                FoundryClient::new(&config.foundry_url, token, task.project_id.to_string());
            report_task_failure(
                &client,
                task.task_id,
                task.stage.as_deref(),
                &error.to_string(),
            )
            .await;
        }
        let _ = store.agent_process_idle(definition.id).await;
    }
}

/// Dispatcher mode: sweep the task pool on startup and after every task change.
///
/// Assignment is deterministic: agent roles are matched by their
/// `workflow:role` key, human roles use the single eligible candidate. The
/// dispatcher does not call a model.
async fn task_context(client: &FoundryClient, task_id: Uuid, account_id: Uuid) -> Option<String> {
    let task = match client.get_task(task_id).await {
        Ok(task) => task,
        Err(error) => {
            tracing::warn!(task_id = %task_id, error = %error, "cannot load task context");
            return None;
        }
    };
    let account = account_id.to_string();
    let active = task
        .get("actors")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|actors| {
            actors.iter().any(|actor| {
                actor.get("account_id").and_then(serde_json::Value::as_str)
                    == Some(account.as_str())
                    && actor.get("active").and_then(serde_json::Value::as_bool) == Some(true)
            })
        });
    if !active {
        return None;
    }
    let details = json!({
        "id": task.get("id"),
        "title": task.get("title"),
        "workflow": task.get("workflow"),
        "workflow_version": task.get("workflow_version"),
        "state": task.get("state"),
        "stage": task.get("stage"),
        "result": task.get("result"),
        "input": task.get("input"),
        "role_specs": task.get("role_specs"),
        "actors": task.get("actors"),
    });
    serde_json::to_string_pretty(&details).ok()
}

async fn execute_task(
    config: &Config,
    definition: &AgentDefinition,
    token: &str,
    model: Arc<OpenAiCompatibleModel>,
    capsules: AgentCapsules,
    task: &AssignedTask,
) -> anyhow::Result<()> {
    tracing::info!(
        project_id = %task.project_id,
        task_id = %task.task_id,
        stage = ?task.stage,
        state = %task.state,
        "agent task started"
    );
    let client = Arc::new(FoundryClient::new(
        &config.foundry_url,
        token,
        task.project_id.to_string(),
    ));
    let shell = capsules.shell;
    let tools = build_tools(
        &client,
        shell.clone(),
        capsules.services.clone(),
        &definition.role,
    )?;
    let runtime = build_runtime(definition, model, tools)?;

    let mut credential_refresh: Option<GitCredentialRefresher> = None;
    if shell.is_some() {
        let Some(shell) = shell.as_ref() else {
            anyhow::bail!("shell agent has no shell");
        };
        match client.agent_credentials(task.task_id).await {
            Ok(credentials) => {
                let has_git = credentials.get("git").is_some_and(|value| !value.is_null());
                if let Err(error) = inject_task_credentials(shell, &credentials).await {
                    tracing::warn!(
                        task_id = %task.task_id,
                        error = %error,
                        "cannot inject task credentials"
                    );
                    // The same failure as "cannot fetch task credentials" below, and it has
                    // to be reported the same way: `write_git_credential` refuses an entry
                    // without a url/token and `shell_ok` fails when the container refuses the
                    // `mkdir`/`chmod`/`rm`, so a task can reach the run with no usable
                    // credential. Returning the error lets `scan_assigned_tasks` report it
                    // with `report_task_failure`, which writes the task comment and sends
                    // `{stage}:failed`; answering with a warn left the task in its stage with
                    // no operation and no comment.
                    return Err(error);
                }
                credential_refresh = start_git_credential_refresh(
                    Arc::clone(&client),
                    Arc::clone(shell),
                    task.task_id,
                    has_git,
                );
            }
            Err(error) => {
                tracing::warn!(
                    task_id = %task.task_id,
                    error = %error,
                    "cannot fetch task credentials"
                );
                return Err(anyhow::anyhow!("cannot fetch task credentials: {error}"));
            }
        }
    }

    let task_id = task.task_id.to_string();
    // The task credentials are already in the shell at this point, so they are
    // cleared before a round that cannot start is reported.
    let system_prompt = match system_prompt_for(definition) {
        Ok(prompt) => prompt,
        Err(error) => {
            drop(credential_refresh);
            if shell.is_some() {
                clear_task_credentials(shell.as_ref()).await;
            }
            return Err(anyhow::anyhow!(error));
        }
    };
    let mut request = AgentRunRequest::new(
        definition.name.clone(),
        task_id.clone(),
        system_prompt,
        "Inspect the task and decide what to do.",
    )
    .with_project_id(task.project_id.to_string())
    .with_stage(task.stage.clone());
    request.task_input = task.input.clone();
    request.context.push(
        "current_task",
        task_id.clone(),
        format!("task_id = {task_id}"),
    );
    if let Some(details) = task_context(&client, task.task_id, definition.account_id).await {
        request.context.push("task", task_id.clone(), details);
    }

    match runtime.run(request).await {
        Ok(result) => tracing::info!(
            task_id = %task.task_id,
            final = %task_final_log_field(result.final_message.as_deref()),
            "agent task completed"
        ),
        Err(error) => {
            tracing::warn!(
                task_id = %task.task_id,
                error = %task_error_log_field(&error.to_string()),
                "agent task failed"
            );
            report_task_failure(
                &client,
                task.task_id,
                task.stage.as_deref(),
                &error.to_string(),
            )
            .await;
        }
    }

    drop(credential_refresh);
    if shell.is_some() {
        clear_task_credentials(shell.as_ref()).await;
    }
    Ok(())
}

/// Report a failed agent round where the task can see it.
///
/// Two paths reach this: a graph run that ends in an error (a node's own
/// `error(...)` in a `def fn`, a graph build error, a tool bridge error) and an
/// `execute_task` that returns before the run starts (no credentials, no
/// workspace). Neither reaches a stage operation on its own: nothing in the
/// runtime sends one for the role. Logging alone left the task in its stage
/// with no comment and no operation, and the fingerprint in
/// `scan_assigned_tasks`' `handled` map keeps the worker from looking at the
/// same task again - the silent stop `skills/arche.md` and the interaction
/// reviewer prompts tell the model the runtime handles.
///
/// The report is the task comment: it carries `reason` through
/// [`redact_log_line`] (it can quote a failed `shell` call), so the reason always
/// lands where the task can see it. Before writing it this sends the
/// stage-qualified `{stage}:failed`, because the comment has to state what the
/// platform actually did with it - `{stage}:failed` is not a command every
/// workflow accepts:
///
/// - a workflow that declares `failed` in this stage runs that failure exit:
///   `code_develop`'s `merge_request`, `merge` and `resolve` and the four
///   `code_review_lN_full` workflows' `review` do;
/// - a schema-v1 workflow (`crates/domain/src/task/definitions/*.json`, which is
///   what the design flows use) declares no stage `failed`, so the platform
///   reads the qualified name as the reserved task-state command: it parks the
///   task in `failed`, keeps the stage and a `retry` resumes it;
/// - a `.workflow` file (schema v2) whose stage declares no `failed` - e.g.
///   `code_develop`'s `develop`, `review` and `verify`, or every stage of
///   `development_iteration`, `software_development` and `triage` - refuses the
///   operation (`InvalidOperation`), and the comment is then the visible stop.
///
/// Either way a comment lands, which is what keeps a failed round from looking
/// like an idle one.
/// `stage_failed_follows_the_workflow_on_v2_and_parks_the_task_on_v1` pins all
/// three answers against the real transition rules.
async fn report_task_failure(
    client: &FoundryClient,
    task_id: Uuid,
    stage: Option<&str>,
    reason: &str,
) {
    let reason = redact_log_line(reason);
    let stage_name = stage.unwrap_or("unknown");
    // The operation goes first so that the comment can state its real outcome
    // instead of promising a `failed` state (and a `retry`) the platform may
    // refuse. `retry` is only accepted on a failed task, so a refused operation
    // means the task needs a human.
    let outcome = match stage {
        Some(stage) => {
            let operation = format!("{stage}:{}", foundry_domain::FAILED_OPERATION);
            let key = Uuid::now_v7().to_string();
            match client.send_task_operation(task_id, &operation, &key).await {
                Ok(_) => format!(
                    "平台接受了 `{operation}`：本阶段若声明了失败出口，任务已按它转移；否则任务被置为 `failed`，阶段不变，`retry` 从本阶段续跑。"
                ),
                Err(operation_error) => {
                    tracing::warn!(
                        task_id = %task_id,
                        operation = %operation,
                        error = %operation_error,
                        "cannot send the failure operation"
                    );
                    format!(
                        "平台未接受 `{operation}`（{}）：任务留在阶段 `{stage}`，`retry` 只对 `failed` 状态的任务有效，因此需要人工处理。",
                        redact_log_line(&operation_error.to_string())
                    )
                }
            }
        }
        None => "任务没有阶段，阶段限定的失败操作无从发送。".to_string(),
    };
    let body = format!("本轮在阶段 `{stage_name}` 运行时失败。{outcome}\n\n失败原因：{reason}");
    if let Err(comment_error) = client.comment_task(task_id, &body).await {
        tracing::warn!(
            task_id = %task_id,
            error = %comment_error,
            "cannot write the failure comment"
        );
    }
}

///
/// Redacting by shape (the `scheme://user:secret@host` form below) only catches a secret that
/// is *used* in a command. The same secrets sit in files inside the capsule -
/// `/run/foundry/git-credentials` and `/run/foundry/arche_key` - where an ordinary `cat`,
/// `env` or `set -x` prints them verbatim into the output stream, which is logged line by
/// line and is readable by every member of the project. The values are therefore remembered
/// when they are installed and removed from every log line, output included.
fn known_secrets() -> &'static std::sync::Mutex<Vec<String>> {
    static SECRETS: std::sync::OnceLock<std::sync::Mutex<Vec<String>>> = std::sync::OnceLock::new();
    SECRETS.get_or_init(|| std::sync::Mutex::new(Vec::new()))
}

/// Remember a value to redact from logs. Short values are skipped: they would match ordinary
/// text and turn every log line into `***`.
fn remember_secret(value: &str) {
    let value = value.trim();
    if value.len() < 12 {
        return;
    }
    let mut secrets = known_secrets().lock().expect("lock poisoned");
    if !secrets.iter().any(|known| known == value) {
        secrets.push(value.to_owned());
    }
}

/// The single place a log line about a command is produced: every secret this process knows
/// about is removed, URL credentials are removed, and the line is truncated. The shell's
/// command and output go through it, so does the model-supplied command `service_start` logs,
/// and so does the tool bridge's per-call arguments line (`build_runtime` installs this
/// function as the bridge's argument redactor) - one rule for every log line that carries a
/// command, including the one written before any tool sees the text. The task-level lines
/// `execute_task` writes are on the same rule: `agent task failed` redacts the `RunError`
/// text (which carries a failed `tool("shell", ...)` output verbatim) and `agent task
/// completed` redacts the model's final message - see `task_error_log_field` and
/// `task_final_log_field`: every log line in this process that carries a command or a model
/// message goes through this function.
pub(crate) fn redact_log_line(text: &str) -> String {
    let mut text = text.to_owned();
    {
        let secrets = known_secrets().lock().expect("lock poisoned");
        for secret in secrets.iter() {
            if text.contains(secret.as_str()) {
                text = text.replace(secret.as_str(), "***");
            }
        }
    }
    truncate_log_line(&redact_credentials(&text))
}

/// The `final` field of the `agent task completed` line. Redaction runs before the cap: a
/// secret that straddles the 1000-character boundary would be cut in half by a
/// truncation-first order and its prefix would survive in the log, while redacting first
/// turns it into `***` and only then caps the line.
fn task_final_log_field(final_message: Option<&str>) -> String {
    truncate(&redact_log_line(final_message.unwrap_or("")), 1000)
}

/// The `error` field of the `agent task failed` line. A `RunError` carries the tool output
/// verbatim (a failed `tool("shell", ...)` puts its complete stdout/stderr into the message),
/// so it goes through the same rule as the shell's own lines instead of being printed as is.
/// This is the line a project member is most likely to read, so it must not be the one that
/// leaks a remembered secret.
fn task_error_log_field(error: &str) -> String {
    redact_log_line(error)
}

pub(crate) fn redact_credentials(command: &str) -> String {
    let mut out = String::with_capacity(command.len());
    let mut rest = command;
    while let Some(index) = rest.find("://") {
        let (before, after) = rest.split_at(index + 3);
        out.push_str(before);
        let stop = after.find(['@', '/', '"', ' ', '\n']);
        match stop {
            Some(at) if after.as_bytes()[at] == b'@' => {
                out.push_str("***@");
                rest = &after[at + 1..];
            }
            // A URL with no credentials: keep it as written and keep looking.
            // Returning here ended the redaction at the first ordinary URL, so a
            // command like `git clone https://github.com/o/r && git push
            // https://x-access-token:<token>@github.com/o/r` was logged with its
            // token intact.
            Some(end) => {
                out.push_str(&after[..end]);
                rest = &after[end..];
            }
            None => {
                out.push_str(after);
                return out;
            }
        }
    }
    out.push_str(rest);
    out
}

pub(crate) fn truncate_log_line(line: &str) -> String {
    const MAX_CHARS: usize = 4096;
    if line.chars().count() <= MAX_CHARS {
        return line.to_owned();
    }
    let mut truncated: String = line.chars().take(MAX_CHARS).collect();
    truncated.push('…');
    truncated
}

fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

async fn run_shell(shell: &Arc<dyn Shell>, command: String) -> Result<ShellOutput, ToolError> {
    shell.exec(&command).await
}

async fn shell_ok(shell: &Arc<dyn Shell>, command: String) -> Result<(), ToolError> {
    let output = run_shell(shell, command).await?;
    if output.exit_code != Some(0) {
        return Err(ToolError::Failed(output.stderr));
    }
    Ok(())
}

async fn upload_text(
    shell: &Arc<dyn Shell>,
    container_path: &str,
    text: &str,
) -> Result<(), ToolError> {
    // The payload is an agent SSH private key or a git token. Create it 0600 (a
    // plain write would be 0644 under the usual umask) and sweep files a killed
    // process left behind, so a credential never survives on the host.
    sweep_stale_credentials().await;
    let local = std::env::temp_dir().join(format!("foundry-cred-{}", Uuid::now_v7()));
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options
        .open(&local)
        .await
        .map_err(|error| ToolError::Failed(error.to_string()))?;
    let write = async {
        use tokio::io::AsyncWriteExt;
        file.write_all(text.as_bytes())
            .await
            .map_err(|error| ToolError::Failed(error.to_string()))?;
        file.flush()
            .await
            .map_err(|error| ToolError::Failed(error.to_string()))?;
        Ok::<(), ToolError>(())
    }
    .await;
    let result = match write {
        Ok(()) => shell.upload(&local, container_path).await,
        Err(error) => Err(error),
    };
    let _ = tokio::fs::remove_file(&local).await;
    result
}

/// Remove credential files older than an hour: only an abnormal exit leaves one.
async fn sweep_stale_credentials() {
    let dir = std::env::temp_dir();
    let Ok(mut entries) = tokio::fs::read_dir(&dir).await else {
        return;
    };
    let cutoff = std::time::SystemTime::now()
        .checked_sub(std::time::Duration::from_secs(60 * 60))
        .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
    while let Ok(Some(entry)) = entries.next_entry().await {
        if !entry
            .file_name()
            .to_string_lossy()
            .starts_with("foundry-cred-")
        {
            continue;
        }
        let Ok(metadata) = entry.metadata().await else {
            continue;
        };
        if metadata
            .modified()
            .map(|time| time > cutoff)
            .unwrap_or(true)
        {
            continue;
        }
        let _ = tokio::fs::remove_file(entry.path()).await;
    }
}

async fn inject_task_credentials(
    shell: &Arc<dyn Shell>,
    credentials: &Value,
) -> anyhow::Result<()> {
    // A crashed task may have left the previous task's credential behind.
    shell_ok(
        shell,
        format!(
            "mkdir -p {RUNTIME_DIR} && chmod 700 {RUNTIME_DIR} && \
             rm -f {}",
            shell_quote(GIT_CREDENTIALS_PATH)
        ),
    )
    .await?;

    if let Some(git) = credentials.get("git").filter(|value| !value.is_null()) {
        write_git_credential(shell, git).await?;
    }
    Ok(())
}

/// Git is preconfigured with `credential.helper = store --file=...` in the
/// shell image; this is the only file the agent needs, and it is rewritten by
/// the refresh loop before the installation token expires.
async fn write_git_credential(shell: &Arc<dyn Shell>, git: &Value) -> anyhow::Result<()> {
    let url = git.get("url").and_then(Value::as_str).unwrap_or_default();
    let username = git
        .get("username")
        .and_then(Value::as_str)
        .unwrap_or("x-access-token");
    let token = git.get("token").and_then(Value::as_str).unwrap_or_default();
    if url.is_empty() || token.is_empty() {
        anyhow::bail!("git credential is missing url or token");
    }
    let host = url
        .strip_prefix("https://")
        .and_then(|rest| rest.split('/').next())
        .filter(|host| !host.is_empty())
        .ok_or_else(|| anyhow::anyhow!("unsupported git URL: {url}"))?;
    remember_secret(token);
    remember_secret(&format!("https://{username}:{token}@{host}"));
    upload_text(
        shell,
        GIT_CREDENTIALS_PATH,
        &format!("https://{username}:{token}@{host}\n"),
    )
    .await?;
    shell_ok(
        shell,
        format!(
            "chmod 700 {RUNTIME_DIR} && chmod 600 {}",
            shell_quote(GIT_CREDENTIALS_PATH)
        ),
    )
    .await?;
    Ok(())
}

struct GitCredentialRefresher {
    handle: tokio::task::JoinHandle<()>,
}

impl Drop for GitCredentialRefresher {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

/// Refresh the GitHub App installation token before it expires. The agentd
/// session is slid forward by the control plane, so the task can outlive the
/// initial session TTL.
fn start_git_credential_refresh(
    client: Arc<FoundryClient>,
    shell: Arc<dyn Shell>,
    task_id: Uuid,
    has_git: bool,
) -> Option<GitCredentialRefresher> {
    if !has_git {
        return None;
    }
    let handle = tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(30 * 60)).await;
            match client.agent_credentials(task_id).await {
                Ok(credentials) => {
                    if let Some(git) = credentials.get("git").filter(|value| !value.is_null()) {
                        if let Err(error) = write_git_credential(&shell, git).await {
                            tracing::warn!(
                                task_id = %task_id,
                                error = %error,
                                "cannot refresh git credential"
                            );
                        }
                    } else {
                        let _ = shell
                            .exec(&format!("rm -f {}", shell_quote(GIT_CREDENTIALS_PATH)))
                            .await;
                    }
                }
                Err(error) => tracing::warn!(
                    task_id = %task_id,
                    error = %error,
                    "cannot refresh git credential"
                ),
            }
        }
    });
    Some(GitCredentialRefresher { handle })
}

/// Remove task-scoped credentials. The Arche key and known-hosts files
/// belong to the agent account and stay for the shell's lifetime.
async fn clear_task_credentials(shell: Option<&Arc<dyn Shell>>) {
    if let Some(shell) = shell {
        let _ = shell
            .exec(&format!("rm -f {}", shell_quote(GIT_CREDENTIALS_PATH)))
            .await;
    }
}

fn system_prompt_for(definition: &AgentDefinition) -> Result<String, String> {
    let identity = format!(
        "你的身份：\n- agent_id: {}\n- account_id: {}\n- handle: {}\n- name: {}\n- role: {}\n\n",
        definition.id,
        definition.account_id,
        definition.account_handle,
        definition.name,
        definition.role
    );
    Ok(format!("{identity}{}", definition.system_prompt))
}

#[cfg(unix)]
async fn shutdown_requested() {
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .expect("install SIGTERM handler");
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = terminate.recv() => {}
    }
}

#[cfg(not(unix))]
async fn shutdown_requested() {
    let _ = tokio::signal::ctrl_c().await;
}

fn truncate(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_string();
    }
    let mut truncated: String = text.chars().take(limit).collect();
    truncated.push('…');
    truncated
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

fn build_runtime(
    definition: &AgentDefinition,
    model: Arc<OpenAiCompatibleModel>,
    tools: ToolRegistry,
) -> anyhow::Result<AgentRuntime> {
    let relative = foundry_agent_runtime::graph_file_for_role(&definition.role)
        .ok_or_else(|| anyhow::anyhow!("role {} has no agent graph", definition.role))?;
    let model: Arc<dyn graph_lang::llm::ModelGateway + Send + Sync> = model;
    Ok(AgentRuntime::new(
        definition.role.clone(),
        agents_dir().join(relative),
        model,
        Arc::new(tools),
    )
    .with_log_redactor(Arc::new(redact_log_line)))
}

/// Every agent gets the same tools. Whether the shell-backed tools exist depends
/// on the capsule the role's graph declares, not on the agent definition.
///
/// `AgentDefinition::tools` is not a filter here: the field is recorded (the
/// platform writes an empty list) but the runtime registers every tool a shipped
/// instruction may call, and a role's prompt is what keeps it to the ones it
/// needs. The registry follows the instructions: `task_links_list`,
/// `merge_request` and the shell-backed `read_image` are here because a skill or
/// prompt calls them. An implementation no shipped instruction names is deleted
/// rather than left unregistered, because an unreachable tool is not a
/// capability: the retired design-iteration pool tools, the dispatcher's
/// `agents_list`/`agent_assign` module, and `trigger_create`/`trigger_list`.
/// The registry test fails if an instruction starts naming a name this function
/// does not register, and the scan collects every tool-shaped inline name rather
/// than names matching a prefix, so a deleted name coming back in a skill is
/// caught.
///
/// All task actions are also reachable through one `task` tool (`TaskTool`),
/// which is what the agent graphs call. The planner gets `create_child` instead
/// of `spawn_children`; the individual task tools stay registered because the
/// role prompts and skills still name them.
///
/// The graph side is covered the same way: `agents/**/*.graph` calls tools by
/// name (`tool("shell", ...)`), and a name that this function no longer
/// registers makes the whole graph fail at run time. So the regression net has
/// two halves that use the same registry: the instruction scan above
/// (`the_registry_covers_every_tool_name_the_instructions_use`) and the graph
/// scan in `every_role_graph_gets_the_capsule_tools_its_capsules_declare`,
/// which reads each graph's `tool("...")` calls - including the shared
/// libraries it imports - and asserts that every one is in the registry that
/// graph's own capsule declarations produce. Renaming or deleting a tool means
/// updating the skills, the prompts **and** the graphs in the same change.
///
/// The trigger tools were deleted together with the instruction that named
/// them: `skills/design-consistency.md` told the maintenance roles to create the
/// periodic-scan trigger for `design_consistency_maintenance`, but that workflow
/// is on `DISABLED_WORKFLOWS` and `TriggerService::create` answers
/// `422 validation_failed` ("workflow is disabled"), so the call could never
/// succeed. Triggers are created by the platform and by people in the console;
/// an agent has no tool for it.
///
/// The four `service_*` tools (`services.rs`) run a server component in its own
/// capsule on the shared Podman network, so a web/desktop/API client can reach
/// it by container name. They hold a `ServiceCapsules`, which needs the agent's
/// workspace and the configured shell image but not the shell container, so
/// they follow the graph's `capsule shell` or `capsule service` declaration -
/// `shell` and `read_image` follow `capsule shell` alone.
///
/// There is no artifact, browser or desktop tool: no `artifact_*`, `browser` or
/// `desktop_*` implementation exists, so `skills/test-execution.md` runs the
/// client inside the agent's own capsule through `shell` and reads screenshots
/// with `read_image` instead of promising tools the model cannot call. The
/// registry test below fails on any tool-shaped name the shipped instructions
/// use that this function does not register, so that promise cannot drift
/// again; the only names it subtracts are the test's `UNAVAILABLE_TOOL_NAMES`,
/// whose every mention has to read as "the runtime does not have it".
///
/// Registration errors are returned rather than dropped: `ToolRegistry::register`
/// rejects a duplicate name, and the previous `let _ = register(...)` swallowed
/// that error, so the second implementation disappeared from the registry with
/// no signal at all. The registry test pins the resulting behaviour: a rejected
/// duplicate leaves only the first tool.
fn build_tools(
    client: &Arc<FoundryClient>,
    shell: Option<Arc<dyn Shell>>,
    services: Option<Arc<ServiceCapsules>>,
    role: &str,
) -> anyhow::Result<ToolRegistry> {
    let task = TaskTool::new(Arc::clone(client));
    let task = if role == "development_iteration:planner" {
        task.single_child_only()
    } else {
        task
    };
    let mut registrations: Vec<Arc<dyn Tool>> = vec![
        Arc::new(ProjectTool::new(Arc::clone(client))),
        Arc::new(task),
        Arc::new(TaskGetTool::new(Arc::clone(client))),
        Arc::new(TaskAllowedOperationsTool::new(Arc::clone(client))),
        Arc::new(TaskOperationTool::new(Arc::clone(client))),
        Arc::new(TaskCommentTool::new(Arc::clone(client))),
        Arc::new(TaskHistoryTool::new(Arc::clone(client))),
        Arc::new(TaskLinksListTool::new(Arc::clone(client))),
        Arc::new(TaskChildrenTool::new(Arc::clone(client))),
        Arc::new(TaskCreateFollowUpTool::new(Arc::clone(client))),
        Arc::new(TaskAddLinkTool::new(Arc::clone(client))),
        Arc::new(IssueGetTool::new(Arc::clone(client))),
        Arc::new(IssueCommentTool::new(Arc::clone(client))),
        Arc::new(IssueCreateTool::new(Arc::clone(client))),
        Arc::new(IssueListTool::new(Arc::clone(client))),
        Arc::new(IssueTriageBatchTool::new(Arc::clone(client))),
        Arc::new(IssueTriageResultTool::new(Arc::clone(client))),
        Arc::new(IssueTransitionTool::new(Arc::clone(client))),
        Arc::new(DevelopmentPoolBatchTool::new(Arc::clone(client))),
        Arc::new(GitMergeRequestTool::new(Arc::clone(client))),
        Arc::new(MergeRequestTool::new(Arc::clone(client))),
        Arc::new(CodeTool::new(Arc::clone(client))),
    ];
    // The planner's `task` schema offers `create_child` only, so the legacy
    // batch action is not in its registry either.
    if role != "development_iteration:planner" {
        registrations.push(Arc::new(TaskSpawnChildrenTool::new(Arc::clone(client))));
    }
    if let Some(shell) = shell {
        registrations.push(Arc::new(ShellTool::new(Arc::clone(&shell))));
        registrations.push(Arc::new(ReadImageTool::new(shell)));
    }
    if let Some(services) = services {
        registrations.push(Arc::new(ServiceStartTool::new(Arc::clone(&services))));
        registrations.push(Arc::new(ServiceStatusTool::new(Arc::clone(&services))));
        registrations.push(Arc::new(ServiceLogsTool::new(Arc::clone(&services))));
        registrations.push(Arc::new(ServiceStopTool::new(services)));
    }
    register_all(registrations)
}

/// Fills a registry from a registration list, failing on the first duplicate.
///
/// `build_tools` returns the error instead of logging it. `ToolRegistry::register`
/// checks for a duplicate and returns before writing anything, so the old
/// `let _ = register(...)` kept only the first implementation and made the
/// second vanish without a trace.
fn register_all(registrations: Vec<Arc<dyn Tool>>) -> anyhow::Result<ToolRegistry> {
    let mut tools = ToolRegistry::new();
    for tool in registrations {
        tools.register(tool)?;
    }
    Ok(tools)
}

#[cfg(test)]
mod tests {
    use super::*;
    use graph_lang::def::FnNodeDef;
    use std::collections::BTreeSet;

    /// A shell that never runs anything: the registry test only needs the
    /// shell-backed tools to exist, not a capsule to run them in.
    struct NoShell;

    #[async_trait]
    impl Shell for NoShell {
        async fn exec(&self, _command: &str) -> Result<ShellOutput, ToolError> {
            Err(ToolError::Failed("no shell in tests".to_string()))
        }

        async fn upload(&self, _local: &Path, _container_path: &str) -> Result<(), ToolError> {
            Err(ToolError::Failed("no shell in tests".to_string()))
        }
    }

    /// Inline spans that have a tool-name shape but are not tools. Grouped by
    /// what they are, so that a new entry is a decision and not a patch that
    /// makes a red test green. `the_scanner_exclusions_are_not_registered_tools`
    /// fails if one of these is ever registered, and
    /// `the_registry_covers_every_tool_name_the_instructions_use` fails when a
    /// tool-shaped name is neither registered nor listed here, so a new inline
    /// identifier in a skill has to be classified here first.
    const NOT_TOOLS: &[&str] = &[
        // Fields and values the instructions pass to a tool or read from an
        // object: `issue_get`'s argument, Arche object fields, MR fields.
        "app_form",
        "arche_branch",
        "arche_url",
        "base_commit",
        "development_concurrency",
        "display_name",
        "duplicate_of",
        "empty_output",
        "git_branch",
        "git_repository",
        "head_commit",
        "issue_id",
        "known_hosts",
        "media_type",
        "merge_request_id",
        "new_head",
        "released_at",
        "return_value",
        "source_branch",
        "source_commit",
        "target_tip",
        "test_capsule",
        "update_text",
        // `merge_request` actions rather than tool names; the test asserts they
        // are in the registered tool's action enum.
        "create_for_task",
        "delete_branch",
        "get_for_task",
        // A `project` action rather than a tool name; the test asserts it is in
        // that tool's action enum.
        "quality_get",
        // `task` actions rather than tool names; the test asserts they are in
        // that tool's action enum.
        "allowed_operations",
        "assign_agent",
        "bind_actor",
        "bind_comment",
        "bind_issue",
        "spawn_children",
        "unbind_comment",
        "unbind_issue",
        // Workflow-definition vocabulary a skill quotes: the `created` entry
        // key that creates a child from a stage, the child input fields a group
        // task reads, the task field `task_get` reports, and the operations a
        // skill tells the model to send. None of these is a tool.
        "create_child",
        "dispatch_failed",
        "groups_created",
        "no_changes",
        "source_git_commit",
        "target_branch",
        "workflow_version",
        // Workflow, stage, role and group names (`code_develop`,
        // `design_iteration`, `style_inspection`, ...).
        "architecture_design_iteration",
        "code_develop",
        "code_review_l1_full",
        "code_summary_group",
        "cohesion_inspection",
        "conflict_resolution",
        "consistency_inspection",
        "design_baseline",
        "design_change",
        "design_consistency_maintenance",
        "design_correction",
        "design_inspection",
        "design_iteration",
        "detailed_design_iteration",
        "development_iteration",
        "human_review",
        "in_progress",
        "l4_full",
        "logic_inspection",
        "requirements_analysis",
        "structure_survey",
        "structure_synthesis",
        "style_inspection",
        "task_merge_request_creator",
    ];

    /// Single-word tool names that the shape rule below could not recognise on
    /// its own. It is an exception list, not the registry: a new single-word
    /// tool has to be added here, and a multi-word one needs no entry.
    ///
    /// `browser` is here although it is not a tool: the instructions name it to
    /// say the runtime does not have it, and a name the scan cannot shape-match
    /// is dropped from `referenced` altogether - which is how it left the
    /// regression net the moment it moved from the yes-list to a "no such tool"
    /// sentence. It is listed in `UNAVAILABLE_TOOL_NAMES` instead, so the scan
    /// keeps seeing it and
    /// `the_unavailable_tools_the_instructions_name_are_never_registered` pins
    /// both halves: never registered, and only ever written as unavailable.
    const SINGLE_WORD_TOOL_NAMES: &[&str] = &["project", "code", "shell", "browser"];

    /// Tool names that have a tool shape and appear in the shipped instructions
    /// only in a sentence that says the runtime does not have them (no
    /// implementation exists). The registry coverage test subtracts them from
    /// the referenced set, and
    /// `the_unavailable_tools_the_instructions_name_are_never_registered` fails
    /// if one is registered or is named on a line that does not say so.
    const UNAVAILABLE_TOOL_NAMES: &[&str] = &["browser"];

    fn markdown_files(dir: &Path, files: &mut Vec<PathBuf>) {
        for entry in
            std::fs::read_dir(dir).unwrap_or_else(|error| panic!("read {}: {error}", dir.display()))
        {
            let path = entry.expect("directory entry").path();
            if path.is_dir() {
                markdown_files(&path, files);
            } else if path.extension().and_then(|extension| extension.to_str()) == Some("md") {
                files.push(path);
            }
        }
    }

    /// Whether an inline span could be a tool name: a lowercase ASCII
    /// identifier that contains an underscore, or a single-word name from
    /// `SINGLE_WORD_TOOL_NAMES` (`project`/`code`/`shell`/`browser`). The rule is deliberately broad -
    /// `tasks_list`, `tasks_ready_list`, `read_file`, `write_file`,
    /// `edit_file`, `service_start` and `desktop_screenshot` all match it -
    /// because a referenced tool name the scan ignores is the failure the
    /// registry test exists to catch: `read_file` used to pass only because the
    /// scan filtered on prefixes. Non-tools that match it are listed in
    /// `NOT_TOOLS`; a new single-word tool name has to be added to
    /// `SINGLE_WORD_TOOL_NAMES`.
    fn has_tool_name_shape(name: &str) -> bool {
        let identifier = name.starts_with(|c: char| c.is_ascii_lowercase())
            && name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
        identifier && (name.contains('_') || SINGLE_WORD_TOOL_NAMES.contains(&name))
    }

    /// The tool a `code` span names, if it names one.
    ///
    /// A span is normally the tool name alone (`` `task_links_list` ``), but the
    /// instructions also write a whole call in one span
    /// (`` `git_merge_request get_for_task` ``). Both forms name the tool in
    /// their first word, so the first word is what this answers; a span whose
    /// first word is not tool-shaped (`cargo build --release`) answers `None`.
    /// Reading only the whole span would let a typo in the combined form - the
    /// form the prompts use for `git_merge_request` - pass the registry test,
    /// which is the failure the scan exists to catch.
    fn tool_name_in_span(span: &str) -> Option<String> {
        let span = span.trim();
        if has_tool_name_shape(span) {
            return Some(span.to_string());
        }
        let first = span.split_whitespace().next()?;
        has_tool_name_shape(first).then(|| first.to_string())
    }

    /// The tool names the shipped instructions ask a model to call.
    ///
    /// The scan is intentionally shallow: a fenced block is skipped (it holds
    /// shell commands and payloads), then every inline `code` span is asked for
    /// the tool it names (see [`tool_name_in_span`]). It over-approximates - any
    /// other tool-shaped first word has to be listed in `NOT_TOOLS` - because
    /// missing a referenced tool is the failure that matters here.
    fn tool_names_in_markdown(source: &str) -> BTreeSet<String> {
        let mut names = BTreeSet::new();
        let mut in_fence = false;
        for line in source.lines() {
            if line.trim_start().starts_with("```") {
                in_fence = !in_fence;
                continue;
            }
            if in_fence {
                continue;
            }
            let mut rest = line;
            while let Some(start) = rest.find('`') {
                let after = &rest[start + 1..];
                let Some(end) = after.find('`') else {
                    break;
                };
                let span = &after[..end];
                rest = &after[end + 1..];
                if let Some(name) = tool_name_in_span(span)
                    && !NOT_TOOLS.contains(&name.as_str())
                {
                    names.insert(name);
                }
            }
        }
        names
    }

    /// Every shipped instruction the runtime reads, labelled with what an
    /// assertion should print for it: the skills from the runtime's own table,
    /// the prompt files under `agents/prompts` (including the role prompts in
    /// `agents/prompts/control-plane`, which the graphs name as `system`) and
    /// `workflows/agents.md`.
    ///
    /// The skills come from `skills::all()` instead of walking
    /// `crates/agent-runtime/skills`: `skills.rs` decides what an agent
    /// actually receives, and one of its `include_str!`s points outside that
    /// directory (`docs/design/project-document-writing-guide.md`). A directory
    /// walk would silently stop covering it the moment it names a tool, which is
    /// the drift this suite exists to catch.
    fn instruction_sources() -> Vec<(String, String)> {
        let foundry = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");

        let mut sources: Vec<(String, String)> = foundry_agent_runtime::skills::all()
            .iter()
            .map(|skill| (format!("skills/{}", skill.id), skill.prompt.to_string()))
            .collect();

        // Prompts and the workflow description are files the runtime reads
        // directly, so they have no table to derive them from.
        let mut files = Vec::new();
        markdown_files(&foundry.join("agents/prompts"), &mut files);
        files.push(foundry.join("workflows/agents.md"));
        for file in files {
            let source = std::fs::read_to_string(&file)
                .unwrap_or_else(|error| panic!("read {}: {error}", file.display()));
            sources.push((file.display().to_string(), source));
        }
        sources
    }

    fn tool_names_in_instructions() -> BTreeSet<String> {
        let mut names = BTreeSet::new();
        for (_, source) in instruction_sources() {
            names.extend(tool_names_in_markdown(&source));
        }
        names
    }

    /// A `ServiceCapsules` for registry tests: construction touches no capsule
    /// (only `service_start` does), so the tools can be registered without podman.
    fn test_services() -> Arc<ServiceCapsules> {
        ServiceCapsules::new(
            "agent-1".to_string(),
            "registry/foundry-shell:1".to_string(),
            PathBuf::from("/tmp/foundry-test-workspace"),
        )
    }

    fn registered_names(shell: bool) -> BTreeSet<String> {
        registered_names_for(shell, shell)
    }

    /// The registry for one graph's capsule declarations: `shell` and
    /// `services` are what `prepare_worker` passes, which are not the same
    /// condition (`capsule service` alone builds the service capsules but no
    /// shell).
    fn registered_names_for(shell: bool, services: bool) -> BTreeSet<String> {
        let client = Arc::new(FoundryClient::new(
            "http://127.0.0.1:1",
            "test-token",
            "project-1",
        ));
        let shell: Option<Arc<dyn Shell>> = shell.then(|| Arc::new(NoShell) as Arc<dyn Shell>);
        let services = services.then(test_services);
        build_tools(&client, shell, services, "code_develop:task_developer")
            .expect("build_tools registers a unique name for every tool")
            .names()
            .into_iter()
            .collect()
    }

    /// The regression the full-repository review asked for: every tool name a
    /// shipped skill, prompt or `workflows/agents.md` tells a model to call must
    /// resolve in the registry `build_tools` gives the graph. A misspelt or
    /// unregistered name fails here instead of at the model's first call.
    ///
    /// The other half of the same net is
    /// `every_role_graph_gets_the_capsule_tools_its_capsules_declare`, which
    /// checks the names in `agents/**/*.graph` against the registry that each
    /// graph's own capsule declarations produce. This test cannot cover that:
    /// it has no graph, so it uses the widest registry (shell and services).
    #[test]
    fn the_registry_covers_every_tool_name_the_instructions_use() {
        let registered = registered_names(true);
        let referenced = tool_names_in_instructions();
        assert!(
            !referenced.is_empty(),
            "the scan found no tool names at all; it would pass on any typo"
        );

        // Every name the instructions use has to resolve. The only names this
        // test lets past are `UNAVAILABLE_TOOL_NAMES`, and those are not a list
        // of allowed gaps: `the_unavailable_tools_the_instructions_name_are_never_registered`
        // asserts each of them is missing from the registry and is written only
        // in a sentence that says the runtime does not have it.
        let unavailable: BTreeSet<&str> = UNAVAILABLE_TOOL_NAMES.iter().copied().collect();
        let missing: Vec<&String> = referenced
            .difference(&registered)
            .filter(|name| !unavailable.contains(name.as_str()))
            .collect();
        assert!(
            missing.is_empty(),
            "instructions name tools the registry does not have: {missing:?}\n             registered: {registered:?}"
        );

        for name in ["task_links_list", "merge_request", "read_image", "shell"] {
            assert!(
                registered.contains(name),
                "{name} must be registered for an agent whose graph declares a shell"
            );
        }
    }

    /// The coverage test is only as wide as its source list, and the role
    /// prompts under `agents/prompts/control-plane` are the instructions the
    /// graphs attach with `system`. The scan has to read them: a tool name that
    /// moves in a role prompt is otherwise invisible to the registry test.
    #[test]
    fn the_scan_reads_the_shipped_role_prompts() {
        let labels: Vec<String> = instruction_sources()
            .into_iter()
            .map(|(label, _)| label)
            .collect();
        for prompt in [
            "agents/prompts/control-plane/integration-test-l2/system.md",
            "agents/prompts/control-plane/visual-designer/system.md",
        ] {
            assert!(
                labels.iter().any(|label| label.ends_with(prompt)),
                "the scan does not read {prompt}: {labels:?}"
            );
        }
    }

    /// `quality_get`/`quality_set` are `project` actions, not tool names, and
    /// the role prompts write them as `project` actions ("用 `project` 工具的
    /// `quality_get`"). The scanner filters them out, so this pins that they
    /// really are in that tool's action enum instead of being a silently
    /// misclassified tool name.
    #[test]
    fn the_project_actions_the_prompts_use_are_in_the_schema() {
        let client = Arc::new(FoundryClient::new(
            "http://127.0.0.1:1",
            "test-token",
            "project-1",
        ));
        let tools = build_tools(&client, None, None, "code_develop:task_developer")
            .expect("build_tools registers a unique name for every tool");
        let actions: Vec<String> = tools
            .definition("project")
            .expect("project is registered")
            .input_schema["properties"]["action"]["enum"]
            .as_array()
            .expect("the project tool declares its actions")
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect();
        for action in ["quality_get", "quality_set"] {
            assert!(
                actions.contains(&action.to_string()),
                "quality_get/quality_set are project actions; the tool declares {actions:?}"
            );
        }
        // Only `quality_get` is written in the shipped prompts, so only it has to
        // be in the exclusion list; the test above fails if it is ever dropped.
        assert!(
            NOT_TOOLS.contains(&"quality_get"),
            "quality_get is a project action, so the scanner has to filter it"
        );
    }

    /// The names in `UNAVAILABLE_TOOL_NAMES` are the ones the instructions
    /// name only to say the runtime does not have them. The coverage test above
    /// subtracts them, so this one keeps that subtraction honest in both
    /// directions: the scan still sees the name (it was dropped silently while
    /// `browser` had no shape entry), no registry registers it, and every line
    /// that writes it says it is unavailable. Writing "open the url with
    /// browser and take a screenshot" back into a skill as a callable step, or
    /// registering a browser tool, fails here.
    #[test]
    fn the_unavailable_tools_the_instructions_name_are_never_registered() {
        let registered = registered_names(true);
        let without_capsules = registered_names_for(false, false);
        let referenced = tool_names_in_instructions();

        for name in UNAVAILABLE_TOOL_NAMES {
            assert!(
                referenced.contains(*name),
                "the scan no longer sees {name}; an unavailable tool name it cannot \
                 shape-match is a blind spot, not a negative assertion"
            );
            for registry in [&registered, &without_capsules] {
                assert!(
                    !registry.contains(*name),
                    "{name} has no implementation, so no registry may list it: {registry:?}"
                );
            }

            let marker = format!("`{name}`");
            let mut mentions = 0;
            for (label, source) in instruction_sources() {
                let lines: Vec<&str> = source.lines().collect();
                for (index, line) in lines.iter().enumerate() {
                    if !line.contains(&marker) {
                        continue;
                    }
                    mentions += 1;
                    // A sentence that says the runtime lacks the tool is often
                    // wrapped, so the phrase may sit on the previous line (the
                    // role prompts break lines this way).
                    let previous = index
                        .checked_sub(1)
                        .and_then(|previous| lines.get(previous))
                        .copied()
                        .unwrap_or_default();
                    let says_so =
                        |text: &str| text.contains("没有") || text.contains("unknown tool");
                    assert!(
                        says_so(line) || says_so(previous),
                        "{}:{} names {marker} where neither it nor the line above says the \
                         runtime lacks it: {line}",
                        label,
                        index + 1
                    );
                }
            }
            assert!(
                mentions > 0,
                "no instruction mentions {marker}; drop it from UNAVAILABLE_TOOL_NAMES"
            );
        }
    }

    /// The skills write `task_links_list` as a bare call ("find the Issue of the
    /// current task"), and the tool reads the task the agent is running. If
    /// `task_id` becomes required in the schema again, that first step fails for
    /// seven shipped skills, so the shape is pinned next to the coverage test.
    #[test]
    fn the_registry_keeps_the_bare_task_links_list_call_the_skills_write() {
        let client = Arc::new(FoundryClient::new(
            "http://127.0.0.1:1",
            "test-token",
            "project-1",
        ));
        let tools = build_tools(&client, None, None, "code_develop:task_developer")
            .expect("build_tools registers a unique name for every tool");
        let definition = tools
            .definition("task_links_list")
            .expect("task_links_list is registered");

        let required = definition
            .input_schema
            .get("required")
            .and_then(Value::as_array);
        assert!(
            required.is_none_or(|required| required.is_empty()),
            "the skills call task_links_list with no arguments: {:?}",
            definition.input_schema
        );
        assert!(
            definition.description.contains("task the agent is running"),
            "the description has to say where task_id comes from: {}",
            definition.description
        );
    }

    /// `build_tools` returns a registration error instead of dropping it. The
    /// old `let _ = register(...)` swallowed the duplicate error, so only the
    /// first implementation stayed in the registry and the second vanished with
    /// no signal; the assertions below pin that a rejected tool is not listed.
    #[test]
    fn a_duplicate_tool_name_fails_instead_of_overwriting_the_first_tool() {
        let client = Arc::new(FoundryClient::new(
            "http://127.0.0.1:1",
            "test-token",
            "project-1",
        ));
        let registrations: Vec<Arc<dyn Tool>> = vec![
            Arc::new(ProjectTool::new(Arc::clone(&client))),
            Arc::new(ProjectTool::new(Arc::clone(&client))),
        ];
        let error = match register_all(registrations) {
            Ok(_) => panic!("two tools with the same name must fail the whole registry"),
            Err(error) => error,
        };
        assert!(
            error.to_string().contains("project"),
            "the error names the duplicate: {error}"
        );

        let tools = register_all(vec![Arc::new(ProjectTool::new(client)) as Arc<dyn Tool>])
            .expect("a unique name still builds a registry");
        assert_eq!(tools.names(), vec!["project".to_string()]);
    }

    /// No entry of the exclusion list may be a registered tool: that would look
    /// like coverage while the registry test never sees the name.
    #[test]
    fn the_scanner_exclusions_are_not_registered_tools() {
        let registered = registered_names(true);
        for name in NOT_TOOLS {
            assert!(
                !registered.contains(*name),
                "{name} is registered and must not be filtered out of the scan"
            );
        }
    }

    /// The `merge_request` action names the skills pass in `action` are not tool
    /// names; they are asserted against the registered tool's schema so a
    /// renamed action fails here too, together with the fields the skills rely
    /// on for each action.
    ///
    /// The `merge` action used to be missing from this list, so renaming or
    /// deleting it still left the test green while `design_consistency_maintenance`
    /// failed at run time. The `*_for_task` actions intentionally do not require
    /// `task_id`: the tool falls back to the running task, and
    /// `foundry_merge_request`'s tests exercise those two calls against a stub.
    #[test]
    fn the_merge_request_actions_the_instructions_use_are_in_the_schema() {
        let client = Arc::new(FoundryClient::new(
            "http://127.0.0.1:1",
            "test-token",
            "project-1",
        ));
        let tools = build_tools(
            &client,
            Some(Arc::new(NoShell)),
            Some(test_services()),
            "code_develop:task_developer",
        )
        .expect("build_tools registers a unique name for every tool");
        let schema = tools
            .definition("merge_request")
            .expect("merge_request is registered")
            .input_schema;
        let actions: Vec<&str> = schema["properties"]["action"]["enum"]
            .as_array()
            .expect("the merge_request tool declares its actions")
            .iter()
            .filter_map(serde_json::Value::as_str)
            .collect();
        // Every action `skills/design-consistency.md` and `skills/issue-loop.md`
        // call, with the fields their calls pass. This only asserts that the
        // schema declares those properties: whether a skill-written argument set
        // actually reaches the route is exercised end to end in
        // `foundry_merge_request`'s tests, and the skill text itself is checked
        // by `every_skill_create_for_task_call_passes_its_required_fields`
        // below. `merge` and `delete_branch` used to be asserted without their
        // required field, which is how a renamed field could pass.
        let actions_and_fields = [
            (
                "create_for_task",
                vec!["title", "source_branch", "target_branch"],
            ),
            ("get_for_task", vec![]),
            ("merge", vec!["merge_request_id"]),
            ("delete_branch", vec!["branch"]),
        ];
        for (action, fields) in actions_and_fields {
            assert!(
                actions.contains(&action),
                "skills call merge_request {action}; the tool declares {actions:?}"
            );
            for field in fields {
                assert!(
                    schema["properties"].get(field).is_some(),
                    "skills call merge_request {action} with {field}, which the schema does not declare"
                );
            }
        }
        assert!(
            schema["properties"].get("task_id").is_some(),
            "an explicit task_id overrides the running task, so the schema has to keep it"
        );
        let required: Vec<&str> = schema["required"]
            .as_array()
            .expect("the merge_request tool declares its required fields")
            .iter()
            .filter_map(serde_json::Value::as_str)
            .collect();
        assert_eq!(required, vec!["action"], "task_id stays optional");
    }

    /// `create_for_task` requires more than the schema's `required` list:
    /// `foundry_merge_request.rs` reads `title`, `source_branch` and
    /// `target_branch`, and `title` was the field the skill left out, so the
    /// model's first `create_for_task` failed with `missing title`. The schema
    /// test above cannot catch that - a declared property says nothing about
    /// the arguments a skill writes - so this reads the shipped skills and
    /// requires every `create_for_task` call to name the three fields on, or
    /// directly under, the line that writes the call. The call with exactly
    /// those arguments runs against a stub in `foundry_merge_request`'s tests.
    #[test]
    fn every_skill_create_for_task_call_passes_its_required_fields() {
        const REQUIRED: [&str; 3] = ["title", "source_branch", "target_branch"];
        let mut calls = 0;
        for skill in foundry_agent_runtime::skills::all() {
            let lines: Vec<&str> = skill.prompt.lines().collect();
            for (index, line) in lines.iter().enumerate() {
                if !line.contains("create_for_task") {
                    continue;
                }
                calls += 1;
                // The call continues until a blank line, a fence or the next
                // step/bullet at column 0: `design-consistency` writes it as a
                // numbered step with indented bullets, `issue-loop` the same,
                // and `project-document-content-review` as a fenced JSON body.
                let mut end = index + 1;
                while end < lines.len() && end <= index + 12 {
                    let next = lines[end];
                    let nested = next.starts_with("  ") || next.starts_with('\t');
                    if next.trim().is_empty() || next.trim_start().starts_with("```") {
                        break;
                    }
                    if !nested
                        && (next.starts_with("- ")
                            || next.starts_with("* ")
                            || is_markdown_step(next))
                    {
                        break;
                    }
                    end += 1;
                }
                let call = lines[index..end].join("\n");
                for field in REQUIRED {
                    assert!(
                        call.contains(field),
                        "{}:{}: the create_for_task call does not pass {field}:\n{call}",
                        skill.id,
                        index + 1
                    );
                }
            }
        }
        assert!(
            calls >= 4,
            "only {calls} create_for_task calls were found in the shipped skills"
        );
    }

    /// A markdown numbered step ("2. ...") at column 0 ends the window a
    /// `create_for_task` call is read from; indented bullets do not.
    fn is_markdown_step(line: &str) -> bool {
        line.split_once(". ").is_some_and(|(number, _)| {
            !number.is_empty() && number.chars().all(|c| c.is_ascii_digit())
        })
    }

    /// The capsule-backed tools follow the capsule the graph declares: `shell`
    /// and `read_image` need the shell container, the `service_*` tools need
    /// only a service capsule (which `capsule shell` also provides). An agent
    /// that declares neither must not see them; `read_image` and the
    /// `service_*` tools used to be invisible to everyone, which is the other
    /// half of the same bug.
    #[test]
    fn the_capsule_backed_tools_follow_the_capsule_the_graph_declares() {
        let without = registered_names_for(false, false);
        for &name in CAPSULE_TOOL_NAMES {
            assert!(
                !without.contains(name),
                "{name} needs a capsule the graph did not declare"
            );
        }
        assert!(without.contains("task_links_list"));
        assert!(without.contains("merge_request"));

        let with_shell = registered_names_for(true, true);
        for &name in CAPSULE_TOOL_NAMES {
            assert!(
                with_shell.contains(name),
                "{name} must follow a `capsule shell` declaration"
            );
        }

        // `capsule service` on its own: the service tools exist, the shell and
        // the image reader do not (there is no shell container to read from).
        let with_service = registered_names_for(false, true);
        for name in [
            "service_start",
            "service_status",
            "service_logs",
            "service_stop",
        ] {
            assert!(
                with_service.contains(name),
                "{name} must follow a `capsule service` declaration"
            );
        }
        for name in ["shell", "read_image"] {
            assert!(
                !with_service.contains(name),
                "{name} must not appear without a `capsule shell` declaration"
            );
        }
    }

    /// Both capsule kinds mount the same agent home, and only this process
    /// decides its mode. `capsule shell` always went through
    /// `ensure_private_dir`; a graph that declares only `capsule service` used
    /// to leave it to `LinuxCapsule::create`, which just runs `create_dir_all`
    /// and so created it with the process umask (normally 0755). `agent_workspace`
    /// now prepares it for either capsule, so this test pins the 0700 mode.
    #[test]
    fn a_workspace_a_capsule_mounts_is_private() {
        let root = std::env::temp_dir().join(format!(
            "foundry-agentd-the-workspace-a-capsule-mounts-is-private-{}",
            Uuid::now_v7()
        ));
        let workspace = root.join("workspaces").join("agent-1");

        private_workspace(&workspace).expect("the workspace is created");
        assert!(workspace.is_dir(), "{}", workspace.display());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&workspace)
                .expect("metadata")
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o700, "{mode:o}");
        }

        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    /// The tools that need a capsule, with the declaration each one follows.
    const CAPSULE_TOOL_NAMES: &[&str] = &[
        "shell",
        "read_image",
        "service_start",
        "service_status",
        "service_logs",
        "service_stop",
    ];

    /// The registry test above runs `build_tools` with a fabricated shell; these
    /// assertions check the real roles instead. Every graph under `agents/` is
    /// one role, and it is read the way the runtime reads it:
    ///
    /// - its capsule declarations decide which capsule-backed tools exist
    ///   (`shell`/`read_image` follow `capsule shell`, the `service_*` tools
    ///   follow `capsule shell` or `capsule service`), and
    /// - every `tool("...")` call in its script blocks and in the libraries it
    ///   imports has to resolve in that registry, so a tool that was deleted or
    ///   renamed fails here instead of at the model's first call.
    ///
    /// A shipped graph may declare only the capsule kinds this runtime
    /// implements: [`refused_capsule`] turns `capsule browser`/`capsule desktop`
    /// into an error before a worker is built.
    #[tokio::test]
    async fn every_role_graph_gets_the_capsule_tools_its_capsules_declare() {
        let agents = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../agents");
        let mut graphs = Vec::new();
        graph_files(&agents, &mut graphs);
        assert!(
            graphs.len() >= 10,
            "expected the shipped agent graphs under {}, found {graphs:?}",
            agents.display()
        );

        let mut calls = 0usize;
        let mut libraries_seen: BTreeSet<PathBuf> = BTreeSet::new();
        for graph in graphs {
            let capsules = foundry_agent_runtime::graph_runtime::graph_capsules(&graph)
                .await
                .unwrap_or_else(|error| panic!("read {}: {error}", graph.display()));
            assert!(
                refused_capsule(&capsules, "shipped graph", &graph).is_none(),
                "{}: a shipped graph may declare only the capsules this runtime implements; \
                 `capsule browser` and `capsule desktop` make worker preparation fail",
                graph.display()
            );
            let has_shell = capsules.contains(&CapsuleKind::Shell);
            let has_service = capsules.contains(&CapsuleKind::Service);
            let registered = registered_names_for(has_shell, has_shell || has_service);
            for name in ["shell", "read_image"] {
                assert_eq!(
                    registered.contains(name),
                    has_shell,
                    "{}: registry has {name} = {}, graph declares capsule shell = {has_shell}",
                    graph.display(),
                    registered.contains(name)
                );
            }
            for name in [
                "service_start",
                "service_status",
                "service_logs",
                "service_stop",
            ] {
                assert_eq!(
                    registered.contains(name),
                    has_shell || has_service,
                    "{}: registry has {name} = {}, graph declares capsule shell = {has_shell}, capsule service = {has_service}",
                    graph.display(),
                    registered.contains(name)
                );
            }

            let mut visited = BTreeSet::new();
            let scan = graph_reachable_tool_calls(&graph, &mut visited);
            libraries_seen.extend(visited);
            assert!(
                scan.dynamic.is_empty(),
                "{}: a `tool(...)` call whose first argument is not a string literal cannot be \
                 checked against the registry; pass the tool name as a string literal: {:?}",
                graph.display(),
                scan.dynamic
            );
            let missing: Vec<String> = scan
                .names
                .difference(&registered)
                .map(|name| format!("({}, {name})", graph.display()))
                .collect();
            assert!(
                missing.is_empty(),
                "the graph calls tools its capsule declarations do not register \
                 (graph, name): {missing:?}\nregistered: {registered:?}"
            );
            calls += scan.names.len();
        }

        // A scanner that silently stopped matching would leave every assertion
        // above vacuously true, so the scan has to have found calls at all.
        assert!(
            calls > 0,
            "the graph scan found no (graph, tool) pair under {}; the per-graph assertions above \
             would pass on any typo",
            agents.display()
        );

        // A shared library that no graph imports is outside the scan, so its
        // calls would not be checked either.
        let mut libraries = Vec::new();
        library_files(&agents, &mut libraries);
        for library in libraries {
            let canonical = std::fs::canonicalize(&library)
                .unwrap_or_else(|error| panic!("resolve {}: {error}", library.display()));
            assert!(
                libraries_seen.contains(&canonical),
                "{} is not imported by any graph, so its tool calls are outside this scan",
                library.display()
            );
        }
    }

    /// The tool calls one graph or library source makes, as far as a test can
    /// tell without running the graph.
    #[derive(Debug, Default)]
    struct GraphToolScan {
        /// Names the first argument of a `tool("...")` call.
        names: BTreeSet<String>,
        /// `line: text` for every `tool(...)` whose first argument is not a
        /// string literal. Nothing can say which tool it names, so the scan
        /// reports it instead of dropping it: a silent skip would let the
        /// caller believe a dynamic call was checked.
        dynamic: Vec<String>,
    }

    /// The tool names one script body asks the runtime to call.
    ///
    /// A script body is plain Lua, so this follows Lua's lexical rules instead
    /// of searching for `tool(`: `--` line comments, `--[[ ... ]]` block
    /// comments, `"..."`/`'...'` strings (escapes included) and `[[...]]` long
    /// strings are skipped. A commented-out call and the text `tool("...")`
    /// inside a string are therefore not calls, which is what lets the caller
    /// treat every name it collects as a real one.
    ///
    /// The walk works on bytes and never slices the source at an arbitrary
    /// index, so a non-ASCII byte inside a script body (in a comment, say) can
    /// neither be read as a call nor split a `&str` at a char boundary.
    fn script_tool_calls(source: &str) -> GraphToolScan {
        let bytes = source.as_bytes();
        let mut scan = GraphToolScan::default();
        let mut index = 0;
        let mut line = 1;
        while index < bytes.len() {
            let byte = bytes[index];
            if byte == b'\n' {
                line += 1;
                index += 1;
                continue;
            }
            if bytes[index..].starts_with(b"--") {
                index = if lua_long_bracket(bytes, index + 2).is_some() {
                    skip_lua_long_bracket(bytes, index + 2, &mut line)
                } else {
                    skip_lua_line(bytes, index)
                };
                continue;
            }
            if byte == b'"' || byte == b'\'' {
                index = skip_lua_short_string(bytes, index, &mut line);
                continue;
            }
            if byte == b'[' && lua_long_bracket(bytes, index).is_some() {
                index = skip_lua_long_bracket(bytes, index, &mut line);
                continue;
            }
            if byte.is_ascii_alphabetic() || byte == b'_' {
                let start = index;
                while index < bytes.len()
                    && (bytes[index].is_ascii_alphanumeric() || bytes[index] == b'_')
                {
                    index += 1;
                }
                if &bytes[start..index] == b"tool" {
                    let call_line = line;
                    match tool_call_argument(bytes, index) {
                        ToolCallArgument::NoCall => {}
                        ToolCallArgument::Name { name, end } => {
                            scan.names.insert(name);
                            index = end;
                            continue;
                        }
                        ToolCallArgument::Dynamic => scan.dynamic.push(format!(
                            "{call_line}: {}",
                            source.lines().nth(call_line - 1).unwrap_or_default().trim()
                        )),
                    }
                }
                continue;
            }
            index += 1;
        }
        scan
    }

    /// What follows the `tool` identifier in a script body.
    enum ToolCallArgument {
        /// Not a call: the identifier is not followed by `(`.
        NoCall,
        /// A `tool(...)` whose first argument is a string literal, with the
        /// index just past that literal.
        Name { name: String, end: usize },
        /// A `tool(...)` whose first argument is not a string literal.
        Dynamic,
    }

    fn tool_call_argument(bytes: &[u8], after_identifier: usize) -> ToolCallArgument {
        let mut probe = after_identifier;
        while probe < bytes.len() && bytes[probe].is_ascii_whitespace() {
            probe += 1;
        }
        if bytes.get(probe) != Some(&b'(') {
            return ToolCallArgument::NoCall;
        }
        probe += 1;
        while probe < bytes.len() && bytes[probe].is_ascii_whitespace() {
            probe += 1;
        }
        let Some(&quote) = bytes
            .get(probe)
            .filter(|byte| **byte == b'"' || **byte == b'\'')
        else {
            return ToolCallArgument::Dynamic;
        };
        let mut cursor = probe + 1;
        let mut name = String::new();
        while cursor < bytes.len() {
            match bytes[cursor] {
                byte if byte == quote => {
                    return ToolCallArgument::Name {
                        name,
                        end: cursor + 1,
                    };
                }
                // A tool name is a plain identifier; an escape, a space or any
                // other byte means this literal is not a tool name.
                byte if byte.is_ascii_alphanumeric() || byte == b'_' => {
                    name.push(byte as char);
                    cursor += 1;
                }
                _ => return ToolCallArgument::Dynamic,
            }
        }
        ToolCallArgument::Dynamic
    }

    /// The level of a Lua long bracket (`[[` is 0, `[=[` is 1, ...) at `index`.
    fn lua_long_bracket(bytes: &[u8], index: usize) -> Option<usize> {
        if bytes.get(index) != Some(&b'[') {
            return None;
        }
        let mut cursor = index + 1;
        while bytes.get(cursor) == Some(&b'=') {
            cursor += 1;
        }
        (bytes.get(cursor) == Some(&b'[')).then_some(cursor - index - 1)
    }

    fn skip_lua_long_bracket(bytes: &[u8], index: usize, line: &mut usize) -> usize {
        let level = lua_long_bracket(bytes, index).expect("the caller checked the bracket");
        let mut cursor = index + level + 2;
        while cursor < bytes.len() {
            if bytes[cursor] == b'\n' {
                *line += 1;
            }
            if bytes[cursor] == b']' {
                let mut probe = cursor + 1;
                while bytes.get(probe) == Some(&b'=') {
                    probe += 1;
                }
                if probe - cursor - 1 == level && bytes.get(probe) == Some(&b']') {
                    return probe + 1;
                }
            }
            cursor += 1;
        }
        bytes.len()
    }

    fn skip_lua_short_string(bytes: &[u8], index: usize, line: &mut usize) -> usize {
        let quote = bytes[index];
        let mut cursor = index + 1;
        while cursor < bytes.len() {
            match bytes[cursor] {
                b'\\' => cursor += 2,
                b'\n' => {
                    *line += 1;
                    cursor += 1;
                }
                byte if byte == quote => return cursor + 1,
                _ => cursor += 1,
            }
        }
        bytes.len()
    }

    fn skip_lua_line(bytes: &[u8], index: usize) -> usize {
        let mut cursor = index;
        while cursor < bytes.len() && bytes[cursor] != b'\n' {
            cursor += 1;
        }
        cursor
    }

    /// The tool calls and the `import` paths of one graph or library source.
    ///
    /// The source is parsed by the same `graph_lang::def::parse_graph` /
    /// `parse_library` the runtime uses, so only `script """..."""` bodies are
    /// scanned. A `system """..."""` / `user ... """..."""` block is a prompt
    /// for the model, not Lua: a `tool("x")` written inside one is not a call,
    /// and a non-ASCII prompt is never walked as Lua. The imports come from the
    /// same parse, so a commented-out `# import "..."` is not followed.
    fn definition_tool_calls(source: &str, path: &Path) -> (Vec<String>, GraphToolScan) {
        let is_library = path.extension().and_then(|extension| extension.to_str()) == Some("lib");
        let (imports, node_defs) = if is_library {
            let library = graph_lang::def::parse_library(source, path.to_path_buf())
                .unwrap_or_else(|error| panic!("parse {}: {error}", path.display()));
            (library.imports, library.node_defs)
        } else {
            let graph = graph_lang::def::parse_graph(source, path.to_path_buf())
                .unwrap_or_else(|error| panic!("parse {}: {error}", path.display()));
            (graph.imports, graph.node_defs)
        };

        let mut scan = GraphToolScan::default();
        for node in node_defs {
            // Only `def fn` bodies are Lua. A `def llm` body holds prompts and
            // a transform, and a prompt is never executed as a script.
            let Some(function) = node.as_any().downcast_ref::<FnNodeDef>() else {
                continue;
            };
            for script in &function.scripts {
                let calls = script_tool_calls(&script.source);
                scan.names.extend(calls.names);
                scan.dynamic.extend(
                    calls
                        .dynamic
                        .into_iter()
                        .map(|call| format!("{} script line {call}", path.display())),
                );
            }
        }
        (imports, scan)
    }

    /// Every `tool("...")` call a graph can reach: its own script blocks plus
    /// every shared library it imports, transitively. `visited` collects the
    /// files that were read, so the caller can check that no library under
    /// `agents/` stays outside the scan.
    fn graph_reachable_tool_calls(graph: &Path, visited: &mut BTreeSet<PathBuf>) -> GraphToolScan {
        let mut scan = GraphToolScan::default();
        collect_graph_tool_calls(graph, visited, &mut scan);
        scan
    }

    fn collect_graph_tool_calls(
        path: &Path,
        visited: &mut BTreeSet<PathBuf>,
        scan: &mut GraphToolScan,
    ) {
        let path = std::fs::canonicalize(path)
            .unwrap_or_else(|error| panic!("resolve {}: {error}", path.display()));
        if !visited.insert(path.clone()) {
            return;
        }
        let source = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
        let (imports, calls) = definition_tool_calls(&source, &path);
        scan.names.extend(calls.names);
        scan.dynamic.extend(calls.dynamic);
        for import in imports {
            let base = path.parent().unwrap_or_else(|| Path::new("."));
            collect_graph_tool_calls(&base.join(import), visited, scan);
        }
    }

    /// Shared graph-library sources (`*.lib`) under `agents/`: the libraries a
    /// graph can import. A `.lib` is graph DSL, so the same parser reads it.
    fn library_files(dir: &Path, files: &mut Vec<PathBuf>) {
        for entry in
            std::fs::read_dir(dir).unwrap_or_else(|error| panic!("read {}: {error}", dir.display()))
        {
            let path = entry.expect("directory entry").path();
            if path.is_dir() {
                library_files(&path, files);
            } else if path.extension().and_then(|extension| extension.to_str()) == Some("lib") {
                files.push(path);
            }
        }
    }

    /// The prompt files a role graph declares with `system "..."`, resolved the
    /// way `graph-lang` resolves them: relative to the graph file. Inline
    /// `system """..."""` text has no file to check and no shipped graph uses
    /// it.
    fn graph_prompt_files(graph: &Path) -> Vec<PathBuf> {
        let Ok(source) = std::fs::read_to_string(graph) else {
            return Vec::new();
        };
        let Some(dir) = graph.parent() else {
            return Vec::new();
        };
        source
            .lines()
            .filter_map(|line| {
                let rest = line.trim().strip_prefix("system \"")?;
                Some(dir.join(rest.strip_suffix('"')?))
            })
            .collect()
    }

    /// The control-plane prompt shipped for a role, found by the directory
    /// naming the platform already uses (`visual-l2-reviewer`,
    /// `integration-test-l2`, ...). A role without a graph has no `system` lines
    /// to read, and that is exactly the case this scan has to catch, so the
    /// directory convention is the fallback.
    fn shipped_role_prompt(foundry: &Path, workflow: &str, role: &str) -> Option<PathBuf> {
        let prompts = foundry.join("agents/prompts/control-plane");
        if workflow == "integration_test" {
            if let Some(level) = role.strip_prefix("test_l") {
                return Some(prompts.join(format!("integration-test-l{level}/system.md")));
            }
            if role == "finalizer" {
                return Some(foundry.join("agents/prompts/integration_test_finalizer.md"));
            }
            return None;
        }
        let stage = match workflow {
            "requirement_design" => "requirement",
            "interaction_design" => "interaction",
            "visual_design" => "visual",
            "architecture_design" => "architecture",
            "detailed_design" => "detail",
            "code_develop" => "code",
            _ => return None,
        };
        let suffix = if role == "designer" {
            "designer".to_string()
        } else {
            let level = role.strip_prefix('l')?.strip_suffix("_reviewer")?;
            format!("l{level}-reviewer")
        };
        Some(prompts.join(format!("{stage}-{suffix}/system.md")))
    }

    /// The five workflows that write a design space and grade it with the
    /// review ladder.
    const DESIGN_WORKFLOWS: &[&str] = &[
        "requirement_design",
        "interaction_design",
        "visual_design",
        "architecture_design",
        "detailed_design",
    ];

    /// The agent roles of a design workflow that the platform completes
    /// deterministically, so they run no graph (`docs/domain/builtin-workflows.md`,
    /// "确定性运行时（不调用 LLM）").
    const DETERMINISTIC_DESIGN_ROLES: &[&str] = &["finalizer", "merge_request_creator"];

    /// The skills a role composes.
    ///
    /// The shipped docs pin `test-execution` to the product verification roles.
    /// A design workflow's designer and level reviewers work through the `arche`
    /// CLI: their prompts say the workspace and reading discipline live in the
    /// `arche` skill, and that skill names `shell` (one call returns only the
    /// first 64 KiB), so those roles need a `capsule shell` even when their own
    /// prompt never spells the tool name.
    ///
    /// The role list is explicit because the platform's agent definitions record
    /// an empty skill list; a new LLM role in a design workflow therefore has to
    /// be added here, and the completeness assertion in the test below fails when
    /// it is not.
    fn role_skills(workflow: &str, role: &str) -> &'static [&'static str] {
        if workflow == "integration_test" {
            return &["test-execution"];
        }
        if DESIGN_WORKFLOWS.contains(&workflow) && !DETERMINISTIC_DESIGN_ROLES.contains(&role) {
            return &["arche"];
        }
        &[]
    }

    /// The complement of `every_role_graph_gets_the_capsule_tools_its_capsules_declare`:
    /// that test starts from a graph's capsule declarations, this one starts from
    /// the shipped instructions. A role told to use `shell` or `read_image` must
    /// have a graph and that graph must declare `capsule shell`; otherwise
    /// `build_tools` registers neither tool and
    /// `reconcile_platform_agent_definitions` disables the role, which is the
    /// broken chain the product and visual review prompts ran into.
    #[tokio::test]
    async fn roles_whose_instructions_need_a_shell_declare_capsule_shell() {
        use foundry_domain::{RoleKind, TaskWorkflow};

        let foundry =
            std::fs::canonicalize(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../.."))
                .expect("resolve the foundry checkout");
        let agents = foundry.join("agents");
        let display = |path: &Path| {
            let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
            path.strip_prefix(&foundry)
                .unwrap_or(&path)
                .display()
                .to_string()
        };

        let mut checked = Vec::new();
        let mut failures = Vec::new();
        for workflow in foundry_domain::builtin_workflows() {
            let id = workflow.id();
            for role in &workflow.body_ref().roles {
                if role.kind != RoleKind::Agent {
                    continue;
                }
                let graph = agents.join(id).join(format!("{}.graph", role.name));
                let mut sources: Vec<(String, String)> = Vec::new();
                for path in graph_prompt_files(&graph) {
                    if let Ok(text) = std::fs::read_to_string(&path) {
                        sources.push((display(&path), text));
                    }
                }
                if let Some(path) = shipped_role_prompt(&foundry, id, &role.name) {
                    let text = std::fs::read_to_string(&path)
                        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
                    sources.push((display(&path), text));
                }
                for skill_id in role_skills(id, &role.name) {
                    let skill = foundry_agent_runtime::skills::skill(skill_id)
                        .unwrap_or_else(|| panic!("{id}: no shipped skill {skill_id}"));
                    sources.push((format!("skills/{}", skill.id), skill.prompt.to_string()));
                }
                sources.sort();
                sources.dedup();

                let mut triggers = Vec::new();
                for (label, text) in &sources {
                    let names = tool_names_in_markdown(text);
                    for name in ["shell", "read_image"] {
                        if names.contains(name) {
                            triggers.push(format!("{label} names `{name}`"));
                        }
                    }
                }
                triggers.sort();
                triggers.dedup();
                if triggers.is_empty() {
                    continue;
                }

                let needed_by = triggers.join(", ");
                if !graph.is_file() {
                    failures.push(format!(
                        "{id}:{}: missing {} (needed by {needed_by})",
                        role.name,
                        display(&graph)
                    ));
                    continue;
                }
                let capsules = foundry_agent_runtime::graph_runtime::graph_capsules(&graph)
                    .await
                    .unwrap_or_else(|error| panic!("read {}: {error}", graph.display()));
                if !capsules.contains(&graph_lang::def::CapsuleKind::Shell) {
                    failures.push(format!(
                        "{id}:{}: {} does not declare `capsule shell` (needed by {needed_by})",
                        role.name,
                        display(&graph)
                    ));
                    continue;
                }
                checked.push(format!("{id}:{}", role.name));
            }
        }

        assert!(
            failures.is_empty(),
            "roles whose instructions use `shell`/`read_image` but whose graph is missing or \
             does not declare `capsule shell`:\n{}",
            failures.join("\n")
        );

        // A new LLM role in a design workflow must not fall out of this scan: a
        // role without a skill list is never checked, so the test would stay
        // green while the role has no graph. Every agent role that is not a
        // documented deterministic runtime role has to compose a skill.
        let mut unaccounted = Vec::new();
        for workflow in foundry_domain::builtin_workflows() {
            let id = workflow.id();
            if !DESIGN_WORKFLOWS.contains(&id) {
                continue;
            }
            for role in &workflow.body_ref().roles {
                if role.kind != RoleKind::Agent
                    || DETERMINISTIC_DESIGN_ROLES.contains(&role.name.as_str())
                {
                    continue;
                }
                if role_skills(id, &role.name).is_empty() {
                    unaccounted.push(format!("{id}:{}", role.name));
                }
            }
        }
        assert!(
            unaccounted.is_empty(),
            "design-workflow roles with no declared skill list, so their graph and capsule are \
             never checked: {unaccounted:?}"
        );

        for role in [
            "integration_test:test_l2",
            "integration_test:test_l3",
            "integration_test:test_l4",
            "integration_test:test_l5",
            "integration_test:finalizer",
            "requirement_design:designer",
            "requirement_design:l2_reviewer",
            "requirement_design:l3_reviewer",
            "requirement_design:l4_reviewer",
            "requirement_design:l5_reviewer",
            "interaction_design:designer",
            "interaction_design:l2_reviewer",
            "interaction_design:l3_reviewer",
            "interaction_design:l4_reviewer",
            "interaction_design:l5_reviewer",
            "visual_design:designer",
            "visual_design:l2_reviewer",
            "architecture_design:designer",
            "architecture_design:l2_reviewer",
            "detailed_design:designer",
            "detailed_design:l2_reviewer",
        ] {
            assert!(
                checked.iter().any(|name| name == role),
                "the scan no longer finds {role} by its instructions: {checked:?}"
            );
        }
    }

    /// A stage whose only role is one agent still needs someone to send its
    /// operations: `prepare_worker` runs the graph and nothing in the runtime
    /// sends a role's stage operation for it. The review ladder
    /// (`review_l2..l5`) and the `design` stage are exactly that shape, and the
    /// five design workflows' designers and level reviewers ship graphs for
    /// them, so each of those graphs has to name the operation it sends:
    ///
    /// - a review graph carries the deterministic decision node
    ///   (`docs/domain/quality-grading.md` §6: no comment approves, a comment
    ///   inside the blocking budget rejects, one outside it approves with
    ///   comments), and
    /// - a design graph submits its work with `design:completed`.
    ///
    /// The operation may also come from the role's instructions, but only for a
    /// stage whose prompt tells the model to send it: `integration_test`'s
    /// `test_l2:passed` / `failed` and `finalize:done` are written in the role
    /// prompts, not in the graphs. A role without a graph is out of scope here:
    /// `roles_whose_instructions_need_a_shell_declare_capsule_shell` requires a
    /// graph for every design-workflow LLM role, so a missing graph fails there
    /// first.
    #[test]
    fn the_graphs_of_a_single_role_stage_name_the_operation_they_send() {
        use foundry_domain::{RoleKind, TaskWorkflow};

        let foundry =
            std::fs::canonicalize(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../.."))
                .expect("resolve the foundry checkout");
        let agents = foundry.join("agents");
        let display = |path: &Path| {
            let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
            path.strip_prefix(&foundry)
                .unwrap_or(&path)
                .display()
                .to_string()
        };

        let mut checked = Vec::new();
        let mut failures = Vec::new();
        for workflow in foundry_domain::builtin_workflows() {
            let id = workflow.id();
            for stage in &workflow.body_ref().stages {
                if stage.name != "design" && !stage.name.starts_with("review_l") {
                    continue;
                }
                let [role_name] = stage.active_roles.as_slice() else {
                    continue;
                };
                let Some(role) = workflow
                    .body_ref()
                    .roles
                    .iter()
                    .find(|role| &role.name == role_name)
                else {
                    continue;
                };
                if role.kind != RoleKind::Agent {
                    continue;
                }
                let graph = agents.join(id).join(format!("{}.graph", role.name));
                if !graph.is_file() {
                    continue;
                }
                let graph_source = std::fs::read_to_string(&graph)
                    .unwrap_or_else(|error| panic!("read {}: {error}", graph.display()));
                // A `#` line is the graph's own documentation, not a call: a
                // header that mentions `review_l2:rejected` sends nothing.
                let graph_source = graph_source
                    .lines()
                    .filter(|line| !line.trim_start().starts_with('#'))
                    .collect::<Vec<_>>()
                    .join("\n");
                let mut sources = vec![(display(&graph), graph_source)];
                for path in graph_prompt_files(&graph) {
                    if let Ok(text) = std::fs::read_to_string(&path) {
                        sources.push((display(&path), text));
                    }
                }
                if let Some(path) = shipped_role_prompt(&foundry, id, &role.name) {
                    let text = std::fs::read_to_string(&path)
                        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
                    sources.push((display(&path), text));
                }

                let mut missing = Vec::new();
                for operation in &stage.operations {
                    // `started` claims the stage; it is not the exit, and the
                    // shipped graphs leave it to the model like
                    // `code_develop:task_developer` does with `develop:started`.
                    if operation.name == "started" {
                        continue;
                    }
                    let name = format!("{}:{}", stage.name, operation.name);
                    if !sources.iter().any(|(_, text)| text.contains(&name)) {
                        missing.push(name);
                    }
                }
                if !missing.is_empty() {
                    let mut read: Vec<&str> =
                        sources.iter().map(|(label, _)| label.as_str()).collect();
                    read.sort();
                    read.dedup();
                    failures.push(format!(
                        "{id}:{role}: nothing sends {missing:?} (read {read}), so the \
                         stage cannot leave `{stage}`",
                        role = role.name,
                        read = read.join(", "),
                        stage = stage.name
                    ));
                    continue;
                }
                checked.push(format!("{id}:{}", role.name));
            }
        }

        assert!(
            failures.is_empty(),
            "graphs for a stage whose only role they run do not send its operations:\n{}",
            failures.join("\n")
        );
        for role in [
            "requirement_design:designer",
            "requirement_design:l2_reviewer",
            "requirement_design:l5_reviewer",
            "interaction_design:designer",
            "interaction_design:l2_reviewer",
            "interaction_design:l5_reviewer",
            "visual_design:designer",
            "visual_design:l2_reviewer",
            "visual_design:l3_reviewer",
            "visual_design:l4_reviewer",
            "visual_design:l5_reviewer",
            "architecture_design:designer",
            "architecture_design:l2_reviewer",
            "architecture_design:l3_reviewer",
            "architecture_design:l4_reviewer",
            "architecture_design:l5_reviewer",
            "detailed_design:designer",
            "detailed_design:l2_reviewer",
            "detailed_design:l3_reviewer",
            "detailed_design:l4_reviewer",
            "detailed_design:l5_reviewer",
        ] {
            assert!(
                checked.iter().any(|name| name == role),
                "the scan no longer finds {role} as a stage's only agent role: {checked:?}"
            );
        }
    }

    /// Copy one directory tree, so a test can treat it as the image's
    /// `FOUNDRY_AGENT_DIR`.
    fn copy_tree(from: &Path, to: &Path) {
        std::fs::create_dir_all(to)
            .unwrap_or_else(|error| panic!("create {}: {error}", to.display()));
        for entry in std::fs::read_dir(from)
            .unwrap_or_else(|error| panic!("read {}: {error}", from.display()))
        {
            let entry = entry.expect("directory entry");
            let target = to.join(entry.file_name());
            if entry.file_type().expect("file type").is_dir() {
                copy_tree(&entry.path(), &target);
            } else {
                std::fs::copy(entry.path(), &target).unwrap_or_else(|error| {
                    panic!(
                        "copy {} to {}: {error}",
                        entry.path().display(),
                        target.display()
                    )
                });
            }
        }
    }

    /// Resolve `..` and `.` lexically: the path may not exist (yet), so
    /// `canonicalize` is not an option, and the question is only whether the
    /// path stays inside the agent directory.
    fn normalize_path(path: &Path) -> PathBuf {
        use std::path::Component;
        let mut normalized = PathBuf::new();
        for component in path.components() {
            match component {
                Component::ParentDir => {
                    normalized.pop();
                }
                Component::CurDir => {}
                other => normalized.push(other.as_os_str()),
            }
        }
        normalized
    }

    /// The deploy image ships only `agents/`: `deploy/docker/Dockerfile` copies
    /// that one directory and sets `FOUNDRY_AGENT_DIR`. A graph's `system "..."`
    /// path is resolved relative to the graph file and nothing rewrites it at
    /// deploy time, so a prompt that lives outside `agents/` makes the worker
    /// fail to build the graph in the image - a failure the repository checkout
    /// cannot show, because `services/control-plane/prompts` sits next to it.
    ///
    /// The check is the image, not the checkout: copy `agents/` to a temporary
    /// directory, require every file-backed `system` path to stay inside the
    /// copy, and build every graph from there. A prompt that is still outside
    /// `agents/` fails the first assertion and the build.
    #[tokio::test]
    async fn every_graph_builds_from_a_copy_of_the_agent_directory() {
        let agents = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../agents");
        let copy = std::env::temp_dir().join(format!("foundry-agentd-image-{}", Uuid::now_v7()));
        copy_tree(&agents, &copy);
        let copy_root = std::fs::canonicalize(&copy).expect("resolve the copied agent directory");

        let mut shipped = Vec::new();
        graph_files(&agents, &mut shipped);
        let mut graphs = Vec::new();
        graph_files(&copy, &mut graphs);
        assert_eq!(
            graphs.len(),
            shipped.len(),
            "the copy of {} does not hold the same graphs",
            agents.display()
        );
        assert!(graphs.len() >= 31, "found {} graphs", graphs.len());

        for graph in graphs {
            for prompt in graph_prompt_files(&graph) {
                let resolved = normalize_path(&prompt);
                assert!(
                    resolved.starts_with(&copy_root),
                    "{}: `system` path {} leaves the agent directory, so the image does not \
                     ship it",
                    graph.display(),
                    resolved.display()
                );
                assert!(
                    resolved.is_file(),
                    "{}: `system` path {} is missing from the image copy",
                    graph.display(),
                    resolved.display()
                );
            }
            foundry_agent_runtime::graph_runtime::graph_capsules(&graph)
                .await
                .unwrap_or_else(|error| {
                    panic!(
                        "{}: the image copy cannot build this graph: {error}",
                        graph.display()
                    )
                });
        }

        std::fs::remove_dir_all(&copy).expect("cleanup");
    }

    /// Answer `count` requests with `{"ok":true}` and hand the raw requests back.
    async fn answer_requests(count: usize) -> (String, tokio::task::JoinHandle<Vec<String>>) {
        answer_requests_with(vec![("200 OK", "{\"ok\":true}"); count]).await
    }

    /// Answer one request per `(status, body)` pair, in order, and hand the raw
    /// requests back. The failure reporter has to cope with the API refusing its
    /// operation while accepting its comment, so the stub has to answer two
    /// different statuses in one round.
    async fn answer_requests_with(
        answers: Vec<(&'static str, &'static str)>,
    ) -> (String, tokio::task::JoinHandle<Vec<String>>) {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind the stub listener");
        let address = listener.local_addr().expect("stub address");
        let handle = tokio::spawn(async move {
            let mut requests = Vec::new();
            for (status, body) in answers {
                let (mut socket, _) = listener.accept().await.expect("accept the request");
                requests.push(read_http_request(&mut socket).await);
                let response = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket
                    .write_all(response.as_bytes())
                    .await
                    .expect("write the stub response");
                let _ = socket.shutdown().await;
            }
            requests
        });
        (format!("http://{address}"), handle)
    }

    /// Read one HTTP request: the headers, then as many body bytes as
    /// `content-length` announces.
    async fn read_http_request(socket: &mut tokio::net::TcpStream) -> String {
        use tokio::io::AsyncReadExt;
        let mut data = Vec::new();
        let mut buffer = [0u8; 4096];
        loop {
            let read = socket.read(&mut buffer).await.expect("read the request");
            if read == 0 {
                break;
            }
            data.extend_from_slice(&buffer[..read]);
            let text = String::from_utf8_lossy(&data).to_string();
            let Some(headers_end) = text.find("\r\n\r\n") else {
                continue;
            };
            let content_length = text[..headers_end]
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().ok())?
                })
                .unwrap_or(0);
            if data.len() >= headers_end + 4 + content_length {
                break;
            }
        }
        String::from_utf8_lossy(&data).to_string()
    }

    /// A graph node that fails leaves no operation behind, so the task sits in
    /// its stage for ever unless the runtime reports it. `report_task_failure`
    /// is that report: the stage-qualified `{stage}:failed` and one comment
    /// carrying the (redacted) reason together with the operation's outcome.
    /// No capsule or podman is involved: the task API is a local stub.
    #[tokio::test]
    async fn a_failed_agent_round_reports_a_comment_and_the_failed_operation() {
        let task_id = Uuid::now_v7();
        let project_id = Uuid::now_v7();
        // A command failure can quote a credential, so the comment goes through
        // the same redaction as the log line. Use a value long enough for
        // `remember_secret`.
        let secret = "sk-live-0123456789abcdef0123456789abcdef";
        remember_secret(secret);

        let (base, handle) = answer_requests(2).await;
        let client = FoundryClient::new(&base, "token", project_id.to_string());
        let reason =
            format!("agent graph error: cannot snapshot the open review comments: {secret}");
        report_task_failure(&client, task_id, Some("review"), &reason).await;
        let requests = handle.await.expect("the stub answered");

        assert_eq!(requests.len(), 2, "{requests:?}");
        assert!(
            requests[0].starts_with(&format!("POST /api/v1/tasks/{task_id}/operations ")),
            "{}",
            requests[0]
        );
        assert!(
            requests[0].contains("\"operation\":\"review:failed\""),
            "the task has to be sent the platform-level failed operation: {}",
            requests[0]
        );
        assert!(
            requests[1].starts_with(&format!("POST /api/v1/tasks/{task_id}/comments ")),
            "{}",
            requests[1]
        );
        assert!(
            requests[1].contains("`review`") && requests[1].contains("agent graph error"),
            "the task comment has to name the stage and the failure: {}",
            requests[1]
        );
        assert!(
            requests[1].contains("平台接受了"),
            "the comment has to say what the platform did with the operation: {}",
            requests[1]
        );
        assert!(
            !requests[1].contains(secret) && requests[1].contains("***"),
            "the failure comment leaks a secret: {}",
            requests[1]
        );
    }

    /// The other half of the same report: a workflow whose stage declares no
    /// `failed` refuses the operation (see
    /// `stage_failed_follows_the_workflow_on_v2_and_parks_the_task_on_v1`).
    /// The task then keeps its stage and `retry` is not available, so the
    /// comment has to say that instead of promising a retry - and it still has
    /// to land, otherwise the round is the silent stop this reports.
    #[tokio::test]
    async fn a_rejected_failure_operation_still_leaves_a_visible_comment() {
        let task_id = Uuid::now_v7();
        let project_id = Uuid::now_v7();
        let (base, handle) = answer_requests_with(vec![
            (
                "400 Bad Request",
                "{\"error\":\"invalid_operation\",\"message\":\"develop:failed\"}",
            ),
            ("200 OK", "{\"ok\":true}"),
        ])
        .await;
        let client = FoundryClient::new(&base, "token", project_id.to_string());
        report_task_failure(&client, task_id, Some("develop"), "agent graph error: boom").await;
        let requests = handle.await.expect("the stub answered");

        assert_eq!(requests.len(), 2, "{requests:?}");
        assert!(
            requests[0].contains("\"operation\":\"develop:failed\""),
            "{}",
            requests[0]
        );
        assert!(
            requests[1].starts_with(&format!("POST /api/v1/tasks/{task_id}/comments ")),
            "{}",
            requests[1]
        );
        let comment = &requests[1];
        assert!(
            comment.contains("平台未接受") && comment.contains("develop:failed"),
            "the comment has to name the refused operation: {comment}"
        );
        assert!(
            comment.contains("需要人工处理") && !comment.contains("从本阶段续跑"),
            "a refused operation leaves the task without retry, and the comment has to say so: \
             {comment}"
        );
        assert!(
            comment.contains("agent graph error: boom"),
            "the reason has to reach the task: {comment}"
        );
    }

    /// `report_task_failure` states the platform's answer instead of promising
    /// one, and that answer follows the transition rules, not the operation
    /// name. Pinning them here keeps the comment text (`services/agentd`) and
    /// `agents/README.md` honest when the definitions change. Nothing is
    /// stubbed: these are the real transition rules, so the three answers are
    /// the three cases `report_task_failure` has to describe.
    #[tokio::test]
    async fn stage_failed_follows_the_workflow_on_v2_and_parks_the_task_on_v1() {
        let foundry = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");

        // 1. A v2 stage that declares `failed` runs that exit: the review
        //    workflows move the task into their `failed` stage.
        let review = file_workflow(&foundry, "code_review_l2_full");
        let review_task = task_at_stage("code_review_l2_full", "review");
        let review_task_id = review_task.id;
        let exited = send_from_role(&review, review_task, "reviewer", "review:failed")
            .await
            .expect("a review stage declares `failed`");
        assert_eq!(exited.task.id, review_task_id);
        assert_eq!(exited.task.state, foundry_domain::TaskState::Failed);
        assert_eq!(exited.task.stage.as_deref(), Some("failed"));

        // 2. A v2 stage that declares no `failed` refuses it: `develop` has no
        //    failure operation, so nothing about the task changes.
        let code_develop = file_workflow(&foundry, "code_develop");
        let refused = send_from_role(
            &code_develop,
            task_at_stage("code_develop", "develop"),
            "task_developer",
            "develop:failed",
        )
        .await;
        match refused {
            // The stage prefix is stripped before the stage is looked up, so the
            // error names the bare `failed`: `develop` has no such operation.
            Err(foundry_domain::TaskError::InvalidOperation(operation)) => {
                assert_eq!(operation, "failed")
            }
            Err(other) => panic!("unexpected error: {other:?}"),
            Ok(mutation) => panic!(
                "a v2 stage without `failed` accepted the operation and moved the task to {:?}",
                mutation.task.stage
            ),
        }

        // 3. A schema-v1 workflow declares no stage `failed` either, but the
        //    platform reads the qualified name as the task-state command: the
        //    task is `failed` and keeps its stage.
        use foundry_domain::TaskWorkflow as _;
        let design = foundry_domain::builtin_workflows()
            .iter()
            .find(|workflow| workflow.id() == "interaction_design")
            .expect("the interaction_design definition is built in")
            .clone();
        let parked = send_from_role(
            &design,
            task_at_stage("interaction_design", "design"),
            "designer",
            "design:failed",
        )
        .await
        .expect("a schema-v1 workflow accepts the platform-level failed operation");
        assert_eq!(parked.task.state, foundry_domain::TaskState::Failed);
        assert_eq!(parked.task.stage.as_deref(), Some("design"));
    }

    /// Parse one `.workflow` file into the definition the platform would run.
    fn file_workflow(foundry: &Path, name: &str) -> foundry_domain::task::DefinitionWorkflow {
        let source = std::fs::read_to_string(foundry.join(format!("workflows/{name}.workflow")))
            .unwrap_or_else(|error| panic!("read the {name} workflow: {error}"));
        let parsed = foundry_domain::task::definition::dsl::parse_workflow(&source)
            .unwrap_or_else(|error| panic!("parse the {name} workflow: {error}"));
        foundry_domain::task::DefinitionWorkflow::new(parsed.id, parsed.body)
    }

    /// Send `operation` from an active actor holding `role`, and return the
    /// transition. The transition timestamp is the task's own `created_at`, so
    /// the helper never has to name the `time` type (which this binary does not
    /// depend on).
    async fn send_from_role(
        workflow: &dyn foundry_domain::TaskWorkflow,
        task: foundry_domain::TaskDAO,
        role: &str,
        operation: &str,
    ) -> Result<foundry_domain::TaskMutation, foundry_domain::TaskError> {
        let now = task.created_at;
        let account_id = Uuid::now_v7();
        let actor = foundry_domain::TaskActorDAO {
            task_id: task.id,
            role_key: foundry_domain::RoleKey::new(role),
            account_id,
            active: true,
            work: None,
        };
        foundry_domain::task::apply(
            workflow,
            foundry_domain::TaskAggregate {
                task,
                actors: vec![actor],
                dependencies: Vec::new(),
                children: Vec::new(),
            },
            foundry_domain::TaskEvent::Operation {
                operation: foundry_domain::OperationName::new(operation),
                actor_id: account_id,
            },
            None,
            now,
        )
        .await
    }

    /// A running task at `stage`. Built from the aggregate's own JSON shape
    /// rather than `TaskDAO::new`, whose `now: OffsetDateTime` parameter would
    /// make this binary depend on the `time` crate for one test line: the
    /// deserialized `created_at` is the timestamp the transitions get.
    fn task_at_stage(workflow: &str, stage: &str) -> foundry_domain::TaskDAO {
        serde_json::from_value(serde_json::json!({
            "id": Uuid::now_v7(),
            "project_id": Uuid::now_v7(),
            "parent_id": null,
            "workflow": workflow,
            "workflow_version": 1,
            "title": "Task",
            "state": "in_progress",
            "stage": stage,
            "result": null,
            "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-01T00:00:00Z",
        }))
        .expect("build a task at a stage")
    }

    fn graph_files(dir: &Path, files: &mut Vec<PathBuf>) {
        for entry in
            std::fs::read_dir(dir).unwrap_or_else(|error| panic!("read {}: {error}", dir.display()))
        {
            let path = entry.expect("directory entry").path();
            if path.is_dir() {
                graph_files(&path, files);
            } else if path.extension().and_then(|extension| extension.to_str()) == Some("graph") {
                files.push(path);
            }
        }
    }

    /// The graph scan is only as good as its lexer and its notion of "script",
    /// so it has its own cases: a real call in a `script """..."""` body is a
    /// name; a `--` line comment, a `--[[ ]]` block comment, the inside of a
    /// `"..."`/`'...'` string, a `#` DSL comment and a `tool("ghost")` written
    /// inside an inline `system """..."""` prompt are not; a non-ASCII comment
    /// inside a script neither panics nor becomes a name; a commented-out
    /// `# import` is not followed; and a call whose first argument is not a
    /// literal is reported instead of being dropped. No podman and no real
    /// graph file is involved.
    #[test]
    fn the_graph_scanner_reads_calls_and_skips_comments_and_strings() {
        let source = r#"
# code_develop:reviewer  # tool("ghost", {})
# import "ghost.lib"
schema foundry.code.task { "type": "object" }
schema foundry.code.result { "type": "object" }
capsule shell
def fn foundry.code.verify {
  input foundry.code.task
  output foundry.code.result
  script foundry.code.task """
  local a = tool("shell", { command = "true" })
  -- tool("commented_out", {})
  -- 中文注释里的 tool("also_commented_out") 不是调用
  --[[ tool("block_commented_out", {}) ]]
  local b = "tool(\"in_a_string\")"
  local c = 'tool(\'single_quoted\')'
  local d = tool('service_start', {})
  """
}
def llm foundry.code.review {
  input foundry.code.task
  output foundry.code.result
  system """
  这段提示词里写着 tool("ghost")，它是给模型看的文字，不是调用。
  """
}
node foundry.code.verify verify
node foundry.code.review review
entry verify
exit foundry.code.result
edge verify -> review
edge review -> exit
"#;
        let (imports, scan) = definition_tool_calls(source, Path::new("agents/example/main.graph"));
        assert!(
            imports.is_empty(),
            "a commented-out `# import` is not an import: {imports:?}"
        );
        assert_eq!(
            scan.names,
            BTreeSet::from(["service_start".to_string(), "shell".to_string()]),
            "{scan:?}"
        );
        assert!(scan.dynamic.is_empty(), "{scan:?}");

        let dynamic_source = r#"
schema foundry.code.task { "type": "object" }
schema foundry.code.result { "type": "object" }
def fn foundry.code.verify {
  input foundry.code.task
  output foundry.code.result
  script foundry.code.task """
  tool(name, {})
  """
}
node foundry.code.verify verify
entry verify
exit foundry.code.result
edge verify -> exit
"#;
        let (_, dynamic) =
            definition_tool_calls(dynamic_source, Path::new("agents/example/main.graph"));
        assert!(dynamic.names.is_empty(), "{dynamic:?}");
        assert_eq!(dynamic.dynamic.len(), 1, "{dynamic:?}");
        assert!(dynamic.dynamic[0].contains("tool(name"), "{dynamic:?}");
    }

    /// `capsule browser` and `capsule desktop` are declarations this runtime has
    /// no implementation for: `prepare_worker` refuses them instead of building
    /// a headless shell capsule and pretending the declaration was honoured.
    /// `capsule shell` and `capsule service` keep working.
    #[test]
    fn the_capsules_the_runtime_does_not_implement_are_refused() {
        let graph = Path::new("agents/code_develop/task_developer.graph");
        for kind in [CapsuleKind::Browser, CapsuleKind::Desktop] {
            let refused = refused_capsule(&[kind], "code_develop:task_developer", graph)
                .unwrap_or_else(|| panic!("capsule {} must be refused", kind.as_str()));
            let message = refused.to_string();
            assert!(message.contains(kind.as_str()), "{message}");
            assert!(message.contains("code_develop:task_developer"), "{message}");
            assert!(message.contains(&graph.display().to_string()), "{message}");
            assert!(message.contains("does not provide"), "{message}");
        }

        // Declaring a supported capsule next to an unsupported one still fails:
        // the graph cannot be run as declared.
        assert!(
            refused_capsule(
                &[CapsuleKind::Shell, CapsuleKind::Desktop],
                "code_develop:task_developer",
                graph
            )
            .is_some()
        );

        for accepted in [
            vec![],
            vec![CapsuleKind::Shell],
            vec![CapsuleKind::Service],
            vec![CapsuleKind::Shell, CapsuleKind::Service],
        ] {
            assert!(
                refused_capsule(&accepted, "code_develop:task_developer", graph).is_none(),
                "{accepted:?} is implemented, so it must be accepted"
            );
        }
    }

    /// The registry test is only as good as the scanner, so the scanner has its
    /// own case: a one-letter typo is a name, so is a name outside the
    /// `task_`/`issue_` families and a file-tool name, while a fenced
    /// command and a payload field are not.
    #[test]
    fn the_scanner_finds_every_shaped_tool_name_and_skips_fences() {
        let names = tool_names_in_markdown(
            "1. `task_links_listt` 找到当前任务的 Issue。\n\
             2. `tasks_list`、`tasks_ready_list`、`read_file`、`write_file`、`edit_file`、`service_start`。\n\
             3. `issue_id` 是参数，不是工具。\n\
             4. `git_merge_request get_for_task` 是一个调用，工具是第一个词；\n\
                `git_merge_reqeust get_for_task` 里的拼写错误同样是一个名字。\n\
             5. `cargo build --release` 的第一个词不是工具。\n\
             ```bash\n\
             `not_a_tool`\n\
             ```\n",
        );
        for name in [
            "task_links_listt",
            "tasks_list",
            "tasks_ready_list",
            "read_file",
            "write_file",
            "edit_file",
            "service_start",
            "git_merge_request",
            "git_merge_reqeust",
        ] {
            assert!(
                names.contains(name),
                "the scanner dropped {name}: {names:?}"
            );
        }
        assert!(!names.contains("issue_id"));
        assert!(!names.contains("get_for_task"));
        assert!(!names.contains("cargo"));
        assert!(!names.contains("not_a_tool"));
    }

    /// A command line is logged, and only the credential parts may differ from
    /// what the agent typed.
    #[test]
    fn a_credential_is_redacted_even_behind_a_plain_url() {
        assert_eq!(
            redact_credentials(
                "git -C /tmp clone https://github.com/o/r && git push https://x-access-token:s3cret@github.com/o/r"
            ),
            "git -C /tmp clone https://github.com/o/r && git push https://***@github.com/o/r"
        );
        // Several credentialed URLs in one line are all redacted.
        assert_eq!(
            redact_credentials("a https://u:1@h/x b https://u:2@h/y c"),
            "a https://***@h/x b https://***@h/y c"
        );
        // Nothing to redact stays as it is.
        assert_eq!(
            redact_credentials("git clone https://github.com/o/r /home/project"),
            "git clone https://github.com/o/r /home/project"
        );
        assert_eq!(redact_credentials("no url here"), "no url here");
    }

    /// Every log line that carries a command uses `redact_log_line`, so a value
    /// this process remembered as a secret must not survive in it even when it
    /// has no URL shape - `service_start` logs the model's command this way.
    #[test]
    fn a_remembered_secret_never_reaches_a_log_line() {
        remember_secret("token-remembered-for-the-log-test");
        assert_eq!(
            redact_log_line("GIT_TOKEN=token-remembered-for-the-log-test ./server"),
            "GIT_TOKEN=*** ./server"
        );
        // The URL form is removed in the same pass.
        assert_eq!(
            redact_log_line(
                "GIT_TOKEN=token-remembered-for-the-log-test ./server --remote https://user:secret@host/repo"
            ),
            "GIT_TOKEN=*** ./server --remote https://***@host/repo"
        );
    }

    /// The two task-level lines `execute_task` writes are on the same rule: a `RunError`
    /// from a failed `tool("shell", ...)` and the model's final message both carry text that
    /// can hold a remembered secret, and both are read by project members.
    #[test]
    fn a_remembered_secret_never_reaches_a_task_level_log_line() {
        const SECRET: &str = "task-level-log-secret-value";
        remember_secret(SECRET);

        // The failure path: a `RunError` whose text is the shell tool's stdout/stderr.
        let run_error = format!(
            "Graph error: tool failed: cat /run/foundry/git-credentials -> token={SECRET}\n"
        );
        let error_field = task_error_log_field(&run_error);
        assert!(
            !error_field.contains(SECRET),
            "the RunError text reached the log: {error_field}"
        );
        assert_eq!(
            error_field,
            "Graph error: tool failed: cat /run/foundry/git-credentials -> token=***\n"
        );

        // The success path: the model repeats the value in its final message.
        let final_message = format!("I read the credential file, the token is {SECRET}.");
        let final_field = task_final_log_field(Some(&final_message));
        assert!(
            !final_field.contains(SECRET),
            "the final message reached the log: {final_field}"
        );
        assert_eq!(final_field, "I read the credential file, the token is ***.");
        assert_eq!(task_final_log_field(None), "");

        // Redaction happens before the 1000-character cap: a secret that straddles the cut
        // is replaced as a whole instead of leaving its prefix in the log.
        let straddling = format!("{}{SECRET}", "x".repeat(990));
        let straddling_field = task_final_log_field(Some(&straddling));
        assert!(
            !straddling_field.contains(&SECRET[..4]),
            "a truncated secret prefix reached the log: {straddling_field}"
        );
        assert_eq!(straddling_field, format!("{}***", "x".repeat(990)));

        // The line is still capped at 1000 characters.
        let long = format!("{}{SECRET}{}", "y".repeat(990), "z".repeat(2000));
        let long_field = task_final_log_field(Some(&long));
        assert!(!long_field.contains(SECRET));
        assert_eq!(long_field.chars().count(), 1001, "{long_field}");
    }
}
