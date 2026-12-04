//! One managed agent process.
//!
//! The control-plane supervisor starts this binary with `FOUNDRY_AGENT_ID` and
//! a freshly minted `FOUNDRY_TOKEN`. The process loads its definition (model,
//! prompt, tool whitelist) from Postgres, claims only runs addressed to that
//! definition, and records process heartbeat / current run in
//! `agent_processes`.

use async_trait::async_trait;
use clap::Parser;
use foundry_adapter_postgres::{
    AssignedTask, FoundryChange, PostgresStore, listen_foundry_changes, listen_task_changes,
};
use foundry_agent_runtime::{
    AgentCreateForRoleTool, AgentRunRequest, AgentRuntime, AgentTemplatesListTool, AgentsListTool,
    ArchitectureDesignPoolBatchTool, ArtifactLogsTool, ArtifactStartTool, ArtifactStatusTool,
    ArtifactStopTool, BrowserTool, DesignPoolBatchTool, DesktopInputTool, DesktopScreenshotTool,
    DetailedDesignPoolBatchTool, DeterministicMode, DevelopmentPoolBatchTool, EditFileTool,
    FoundryClient, GitMergeRequestTool, InteractionPoolBatchTool, IssueCommentTool,
    IssueCreateTool, IssueGetTool, IssueListTool, IssueTransitionTool, IssueTriageBatchTool,
    IssueTriageResultTool, MergeRequestTool, ProjectTool, ReadFileTool, ReadImageTool,
    RequirementsPoolBatchTool, Shell, ShellOutput, ShellTool, TaskAddLinkTool,
    TaskAllowedOperationsTool, TaskAssignAgentTool, TaskBindActorTool, TaskChildrenTool,
    TaskCommentTool, TaskCreateFollowUpTool, TaskGetTool, TaskHistoryTool, TaskLinksListTool,
    TaskOperationTool, TaskRemoveLinkTool, TaskSpawnChildrenTool, TaskStartTool,
    TasksReadyListTool, TestsPoolBatchTool, ToolError, ToolRegistry, TriggerCreateTool,
    TriggerListTool, VisualPoolBatchTool, WriteFileTool, codesummary, compose_system_prompt,
};
use foundry_domain::{AgentDefinition, CapsuleProfile};
use graph_agent::{
    LlmMessage, LlmParams, LlmRequest, ModelGateway, ModelProfileRef, OpenAiCompatibleConfig,
    OpenAiCompatibleModel, ProviderProfile,
};
use linux_capsule::{Input as CapsuleInput, LinuxCapsule};

mod services;
use serde_json::{Value, json};
use services::{
    ServiceCapsules, ServiceLogsTool, ServiceStartTool, ServiceStatusTool, ServiceStopTool,
};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use uuid::Uuid;

#[derive(Debug, Parser)]
struct Cli {
    /// Postgres connection string. It carries the database password, so the control plane
    /// hands it over in `FOUNDRY_AGENTD_DATABASE_URL`; the flag stays for manual runs.
    #[arg(long)]
    database_url: Option<String>,
    #[arg(long)]
    foundry_url: String,
    /// The agent account's session token. Also readable from
    /// `FOUNDRY_AGENTD_FOUNDRY_TOKEN` - the form the control plane uses.
    #[arg(long)]
    foundry_token: Option<String>,
    #[arg(long)]
    agent_id: Uuid,
    #[arg(long)]
    shell_image: String,
    #[arg(long)]
    desktop_image: String,
    /// The platform model key. Also readable from `FOUNDRY_AGENTD_API_KEY`.
    #[arg(long)]
    api_key: Option<String>,
}

struct Config {
    database_url: String,
    foundry_url: String,
    foundry_token: String,
    agent_id: Uuid,
    shell_image: String,
    desktop_image: String,
    api_key: String,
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
        Ok(Self {
            database_url: secret(cli.database_url, "FOUNDRY_AGENTD_DATABASE_URL")?,
            foundry_url: cli.foundry_url,
            foundry_token: secret(cli.foundry_token, "FOUNDRY_AGENTD_FOUNDRY_TOKEN")?,
            agent_id: cli.agent_id,
            shell_image: cli.shell_image,
            desktop_image: cli.desktop_image,
            api_key: secret(cli.api_key, "FOUNDRY_AGENTD_API_KEY")?,
        })
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    foundry_shared::init_agent_tracing(
        "foundry_agentd=info,foundry_agent_runtime=info,graph_agent=info",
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
    // One process per platform agent; keep each pool small so the whole
    // fleet stays below Postgres max_connections.
    let store =
        Arc::new(PostgresStore::connect_with_max_connections(&config.database_url, 1).await?);

    let definition = store
        .agent_definition(config.agent_id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("agent definition {} not found", config.agent_id))?;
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
    let _ = store.agent_process_idle(config.agent_id).await;

    let heartbeat_store = Arc::clone(&store);
    let heartbeat_id = config.agent_id;
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(15));
        loop {
            interval.tick().await;
            let _ = heartbeat_store.agent_process_heartbeat(heartbeat_id).await;
        }
    });

    tracing::info!(
        agent = %definition.name,
        role = %definition.role,
        shell = definition.shell,
        "agentd started"
    );

    // The integration-test reviewers also drive the product: their prompts
    // promise `desktop_screenshot`/`desktop_input` for desktop deliverables, and
    // a headless capsule answers `NoDesktop`. They get the project's test
    // capsule exactly like the executor.
    let needs_test_capsule = definition.role == "test_execution:executor"
        || definition.role.starts_with("integration_test:");
    let capsule_profile = if needs_test_capsule {
        store
            .project_test_capsule(definition.project_id)
            .await
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or_default()
    } else {
        CapsuleProfile::Cli
    };
    let shell = if definition.shell {
        let shell = create_shell(&config, capsule_profile).await?;
        install_arche_credential(&config, &definition, &shell).await?;
        Some(shell)
    } else {
        None
    };

    if definition.role == "dispatcher" {
        run_dispatcher_watcher(Arc::clone(&store), &config, &definition, model, shell).await?;
        return Ok(());
    }

    run_agent_watcher(Arc::clone(&store), &config, &definition, model, shell).await?;
    Ok(())
}

async fn create_shell(
    config: &Config,
    capsule_profile: CapsuleProfile,
) -> anyhow::Result<Arc<dyn Shell>> {
    let workspace = foundry_shared::default_agent_workspace_dir(&config.agent_id.to_string());
    foundry_shared::ensure_private_dir(&workspace).map_err(|error| {
        anyhow::anyhow!(
            "cannot create agent workspace {}: {error}",
            workspace.display()
        )
    })?;
    let labels = vec![("foundry.agent_id".to_string(), config.agent_id.to_string())];
    let capsule = if capsule_profile == CapsuleProfile::Desktop {
        LinuxCapsule::desktop_with_image_workspace_and_labels(
            config.desktop_image.clone(),
            workspace,
            labels,
        )
        .await?
    } else {
        LinuxCapsule::headless_with_image_workspace_and_labels(
            config.shell_image.clone(),
            workspace,
            labels,
        )
        .await?
    };
    tracing::info!(
        agent_id = %config.agent_id,
        capsule = capsule_profile.as_str(),
        "capsule created"
    );
    Ok(Arc::new(CapsuleShell { capsule }))
}

const RUNTIME_DIR: &str = "/run/foundry";
const ARCHE_KEY_PATH: &str = "/run/foundry/arche_key";
const ARCHE_KNOWN_HOSTS_PATH: &str = "/run/foundry/arche_known_hosts";
const GIT_CREDENTIALS_PATH: &str = "/run/foundry/git-credentials";

/// Install the account's Arche SSH key once, for the shell's lifetime.
/// The key is the agent's, not the task's, so task cleanup leaves it alone.
async fn install_arche_credential(
    config: &Config,
    definition: &AgentDefinition,
    shell: &Arc<dyn Shell>,
) -> anyhow::Result<()> {
    let client = FoundryClient::new(
        &config.foundry_url,
        &config.foundry_token,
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

fn ssh_target(url: &str) -> Option<(String, String, u16)> {
    let rest = url.strip_prefix("ssh://")?;
    let (authority, _) = rest.split_once('/')?;
    let (user, host_port) = authority
        .rsplit_once('@')
        .unwrap_or(("foundry-arche", authority));
    let (host, port) = match host_port.rsplit_once(':') {
        Some((host, port)) => (host, port.parse().ok()?),
        None => (host_port, 22),
    };
    Some((host.to_owned(), user.to_owned(), port))
}

const SHELL_IDLE_TIMEOUT: Duration = Duration::from_secs(5 * 60);

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or_default()
}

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
        tracing::info!(
            target: "foundry_agentd::shell",
            command = %redact_log_line(command),
            "shell command started"
        );
        let last_output = Arc::new(AtomicU64::new(now_millis()));
        let activity = Arc::clone(&last_output);
        let future = self.capsule.exec_streaming(command, move |_stream, line| {
            activity.store(now_millis(), Ordering::Relaxed);
            if !line.is_empty() {
                tracing::info!(target: "foundry_agentd::shell", "{}", redact_log_line(line));
            }
        });
        tokio::pin!(future);
        let output = loop {
            let idle = now_millis().saturating_sub(last_output.load(Ordering::Relaxed));
            let remaining = if idle >= SHELL_IDLE_TIMEOUT.as_millis() as u64 {
                Duration::ZERO
            } else {
                SHELL_IDLE_TIMEOUT - Duration::from_millis(idle)
            };
            if remaining.is_zero() {
                tracing::warn!(
                    target: "foundry_agentd::shell",
                    "shell command idle for 5 minutes; terminating"
                );
                return Err(ToolError::Failed(
                    "shell command timed out after 5 minutes without stdout/stderr".to_owned(),
                ));
            }
            match tokio::time::timeout(remaining, &mut future).await {
                Ok(result) => {
                    break result.map_err(|error| ToolError::Failed(error.to_string()))?;
                }
                Err(_) => {
                    let idle = now_millis().saturating_sub(last_output.load(Ordering::Relaxed));
                    if idle >= SHELL_IDLE_TIMEOUT.as_millis() as u64 {
                        tracing::warn!(
                            target: "foundry_agentd::shell",
                            "shell command idle for 5 minutes; terminating"
                        );
                        return Err(ToolError::Failed(
                            "shell command timed out after 5 minutes without stdout/stderr"
                                .to_owned(),
                        ));
                    }
                }
            }
        };
        tracing::info!(
            target: "foundry_agentd::shell",
            exit_code = ?output.status,
            stdout_bytes = output.stdout.len(),
            stderr_bytes = output.stderr.len(),
            "shell command finished"
        );
        Ok(ShellOutput {
            exit_code: output.status,
            stdout: output.stdout_string(),
            stderr: output.stderr_string(),
        })
    }
}

/// Agent mode: no durable queue. On startup, reconnect and every transient
/// task/Issue notification, inspect the tasks where this definition is an
/// active actor and decide what to do.
async fn run_agent_watcher(
    store: Arc<PostgresStore>,
    config: &Config,
    definition: &AgentDefinition,
    model: Arc<OpenAiCompatibleModel>,
    shell: Option<Arc<dyn Shell>>,
) -> anyhow::Result<()> {
    let mut handled: HashMap<Uuid, TaskFingerprint> = HashMap::new();
    loop {
        let mut notifications = match listen_foundry_changes(&config.database_url).await {
            Ok(receiver) => receiver,
            Err(error) => {
                tracing::warn!(error = %error, "cannot listen for changes; retrying");
                tokio::time::sleep(Duration::from_secs(2)).await;
                continue;
            }
        };
        loop {
            scan_assigned_tasks(
                Arc::clone(&store),
                config,
                definition,
                Arc::clone(&model),
                shell.clone(),
                &mut handled,
                false,
            )
            .await;
            tokio::select! {
                received = notifications.recv() => {
                    match received {
                        None => {
                            tracing::warn!("change listener closed; reconnecting");
                            break;
                        }
                        Some(FoundryChange::Issue) => {
                            scan_assigned_tasks(
                                Arc::clone(&store),
                                config,
                                definition,
                                Arc::clone(&model),
                                shell.clone(),
                                &mut handled,
                                true,
                            )
                            .await;
                        }
                        Some(FoundryChange::Task) => {}
                    }
                }
                _ = shutdown_requested() => return Ok(()),
            }
            tokio::time::sleep(Duration::from_millis(700)).await;
            // One scan sees every current assignment, so merge a burst of
            // notifications instead of scanning once per event.
            while notifications.try_recv().is_ok() {}
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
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
    model: Arc<OpenAiCompatibleModel>,
    shell: Option<Arc<dyn Shell>>,
    handled: &mut HashMap<Uuid, TaskFingerprint>,
    wake_triage: bool,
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
        if !(wake_triage && task.workflow == "triage")
            && handled.get(&task.task_id) == Some(&fingerprint)
        {
            continue;
        }
        handled.insert(task.task_id, fingerprint);
        let _ = store.agent_process_busy(config.agent_id).await;
        if let Err(error) =
            execute_task(config, definition, Arc::clone(&model), shell.clone(), &task).await
        {
            tracing::warn!(task_id = %task.task_id, error = %error, "agent task execution failed");
        }
        let _ = store.agent_process_idle(config.agent_id).await;
    }
}

/// Dispatcher mode: sweep the task pool on startup and after every task change.
///
/// Assignment is deterministic: agent roles are matched by their
/// `workflow:role` key, human roles use the single eligible candidate. The
/// dispatcher does not call a model.
async fn run_dispatcher_watcher(
    store: Arc<PostgresStore>,
    config: &Config,
    definition: &AgentDefinition,
    model: Arc<OpenAiCompatibleModel>,
    _shell: Option<Arc<dyn Shell>>,
) -> anyhow::Result<()> {
    let client = Arc::new(FoundryClient::new(
        &config.foundry_url,
        &config.foundry_token,
        definition.project_id.to_string(),
    ));

    loop {
        let mut notifications = match listen_task_changes(&config.database_url).await {
            Ok(receiver) => receiver,
            Err(error) => {
                tracing::warn!(error = %error, "cannot listen for task changes; retrying");
                tokio::time::sleep(Duration::from_secs(2)).await;
                continue;
            }
        };
        loop {
            let _ = store.agent_process_busy(config.agent_id).await;
            tracing::info!("dispatcher sweep started");
            match dispatch_once(&client, model.as_ref(), definition.project_id).await {
                Ok(()) => tracing::info!("dispatcher sweep finished"),
                Err(error) => tracing::warn!(error = %error, "dispatcher sweep failed"),
            }
            let _ = store.agent_process_idle(config.agent_id).await;

            tokio::select! {
                received = notifications.recv() => {
                    if received.is_none() {
                        tracing::warn!("task change listener closed; reconnecting");
                        break;
                    }
                }
                _ = shutdown_requested() => return Ok(()),
            }
            tokio::time::sleep(Duration::from_millis(700)).await;
            // A sweep reads the whole ready pool, so intermediate signals add
            // nothing. Collapse every notification that arrived during the
            // debounce window into one sweep instead of one per event.
            while notifications.try_recv().is_ok() {}
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// Assign every unbound role of every ready task, then start the tasks whose
/// roles are all bound. Missing agents/templates or human candidates leave the
/// task pending.
async fn dispatch_once(
    client: &FoundryClient,
    model: &dyn ModelGateway,
    project_id: Uuid,
) -> anyhow::Result<()> {
    let tasks = client.ready_tasks(Some(project_id)).await?;
    let Some(tasks) = tasks.as_array() else {
        return Ok(());
    };
    if tasks.is_empty() {
        return Ok(());
    }
    let agents = client.dispatch_agents(Some(project_id)).await?;
    let members = match client.get_project().await {
        Ok(project) => project
            .get("members")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default(),
        Err(error) => {
            tracing::warn!(error = %error, "cannot load project members for dispatch");
            Vec::new()
        }
    };
    let mut assigned_agents: HashMap<String, Uuid> = HashMap::new();
    if let Some(agents) = agents.as_array() {
        for agent in agents {
            let enabled = agent.get("enabled").and_then(Value::as_bool) == Some(true);
            let role = agent.get("role").and_then(Value::as_str);
            let id = agent
                .get("id")
                .and_then(Value::as_str)
                .and_then(|id| id.parse::<Uuid>().ok());
            if let (true, Some(role), Some(id)) = (enabled, role, id) {
                assigned_agents.entry(role.to_string()).or_insert(id);
            }
        }
    }

    for task in tasks {
        let Some(task_id) = task
            .get("task_id")
            .and_then(Value::as_str)
            .and_then(|id| id.parse::<Uuid>().ok())
        else {
            continue;
        };
        let title = task.get("title").and_then(Value::as_str).unwrap_or("");
        let mut complete = true;
        let roles = task
            .get("roles")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for role in &roles {
            let name = role.get("name").and_then(Value::as_str).unwrap_or("");
            let kind = role.get("kind").and_then(Value::as_str).unwrap_or("");
            let assignment = role.get("assignment").and_then(Value::as_str).unwrap_or("");
            if name.is_empty() {
                complete = false;
                continue;
            }
            match kind {
                "agent" => {
                    let bound = role
                        .get("agent")
                        .and_then(|agent| agent.get("enabled"))
                        .and_then(Value::as_bool)
                        == Some(true);
                    if bound {
                        continue;
                    }
                    let role_key = format!("{assignment}:{name}");
                    let agent_id = if let Some(agent_id) = assigned_agents.get(&role_key) {
                        *agent_id
                    } else {
                        let created = match create_agent(client, task_id, &role_key).await {
                            Ok(agent_id) => agent_id,
                            Err(error) => {
                                tracing::warn!(
                                    task_id = %task_id,
                                    title = %title,
                                    role = %role_key,
                                    error = %error,
                                    "cannot create the agent required by a role"
                                );
                                complete = false;
                                continue;
                            }
                        };
                        assigned_agents.insert(role_key.clone(), created);
                        created
                    };
                    if let Err(error) = client.assign_agent(task_id, &role_key, agent_id).await {
                        tracing::warn!(
                            task_id = %task_id,
                            title = %title,
                            role = %role_key,
                            error = %error,
                            "cached agent could not be assigned; creating a fresh one"
                        );
                        // The cached agent may already be busy on another task.
                        // Create a fresh agent for this task and retry once.
                        match create_agent(client, task_id, &role_key).await {
                            Ok(created) => {
                                assigned_agents.insert(role_key.clone(), created);
                                if let Err(error) =
                                    client.assign_agent(task_id, &role_key, created).await
                                {
                                    tracing::warn!(
                                        task_id = %task_id,
                                        title = %title,
                                        role = %role_key,
                                        error = %error,
                                        "cannot assign a fresh agent for a role"
                                    );
                                    complete = false;
                                }
                            }
                            Err(error) => {
                                tracing::warn!(
                                    task_id = %task_id,
                                    title = %title,
                                    role = %role_key,
                                    error = %error,
                                    "cannot create a fresh agent for a busy role"
                                );
                                complete = false;
                            }
                        }
                    }
                }
                "human" => {
                    if role.get("actor").is_some_and(|actor| !actor.is_null()) {
                        continue;
                    }
                    let candidates = role
                        .get("candidates")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    match candidates.as_slice() {
                        [candidate] => {
                            let Some(account_id) =
                                candidate.as_str().and_then(|id| id.parse::<Uuid>().ok())
                            else {
                                complete = false;
                                continue;
                            };
                            if let Err(error) =
                                client.bind_task_actor(task_id, name, account_id).await
                            {
                                tracing::warn!(
                                    task_id = %task_id,
                                    title = %title,
                                    role = %name,
                                    error = %error,
                                    "cannot bind the human required by a role"
                                );
                                complete = false;
                            }
                        }
                        [] => {
                            tracing::warn!(
                                task_id = %task_id,
                                title = %title,
                                role = %name,
                                identity = %assignment,
                                "no human holds the identity required by a role"
                            );
                            complete = false;
                        }
                        _ => {
                            let candidates = candidates
                                .iter()
                                .filter_map(Value::as_str)
                                .filter_map(|id| id.parse::<Uuid>().ok())
                                .collect::<Vec<_>>();
                            match choose_human(model, task, role, &candidates, &members).await {
                                Some(account_id) => {
                                    if let Err(error) =
                                        client.bind_task_actor(task_id, name, account_id).await
                                    {
                                        tracing::warn!(
                                            task_id = %task_id,
                                            title = %title,
                                            role = %name,
                                            error = %error,
                                            "cannot bind the human chosen by the model"
                                        );
                                        complete = false;
                                    }
                                }
                                None => {
                                    tracing::warn!(
                                        task_id = %task_id,
                                        title = %title,
                                        role = %name,
                                        identity = %assignment,
                                        "the model could not choose among human candidates"
                                    );
                                    complete = false;
                                }
                            }
                        }
                    }
                }
                _ => complete = false,
            }
        }
        if complete && let Err(error) = client.start_task(task_id).await {
            tracing::warn!(
                task_id = %task_id,
                title = %title,
                error = %error,
                "cannot start a dispatched task"
            );
        }
    }
    Ok(())
}

async fn create_agent(client: &FoundryClient, task_id: Uuid, role: &str) -> anyhow::Result<Uuid> {
    let templates = client.dispatch_templates(role).await?;
    let template = templates
        .as_array()
        .and_then(|templates| templates.first())
        .and_then(|template| template.get("id"))
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("no agent template for role {role}"))?;
    let created = client
        .create_agent_from_template(task_id, role, template)
        .await?;
    created
        .get("id")
        .and_then(Value::as_str)
        .and_then(|id| id.parse::<Uuid>().ok())
        .ok_or_else(|| anyhow::anyhow!("created agent has no id"))
}

/// Ask the model to choose one human when a role has several candidates.
/// The model only sees the task and the candidate list; it cannot invent a
/// different account.
async fn choose_human(
    model: &dyn ModelGateway,
    task: &Value,
    role: &Value,
    candidates: &[Uuid],
    members: &[Value],
) -> Option<Uuid> {
    let mut labels = Vec::new();
    for candidate in candidates {
        let id = candidate.to_string();
        let member = members
            .iter()
            .find(|member| member.get("account_id").and_then(Value::as_str) == Some(id.as_str()));
        let label = member
            .map(|member| {
                format!(
                    "{} ({}, 项目角色 {})",
                    member
                        .get("display_name")
                        .and_then(Value::as_str)
                        .unwrap_or(""),
                    member.get("handle").and_then(Value::as_str).unwrap_or(""),
                    member.get("role").and_then(Value::as_str).unwrap_or("")
                )
            })
            .unwrap_or_else(|| id.clone());
        labels.push(format!("- {id}: {label}"));
    }
    let title = task.get("title").and_then(Value::as_str).unwrap_or("");
    let description = task
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or("");
    let input = task.get("input").cloned().unwrap_or(Value::Null);
    let role_name = role.get("name").and_then(Value::as_str).unwrap_or("");
    let identity = role.get("assignment").and_then(Value::as_str).unwrap_or("");
    let system = "你是任务调度器。根据任务要求、任务描述和用户输入，在候选者中选择最合适的人。\
                  只能返回候选者列表中的一个 UUID，不要解释，不要返回其他内容。";
    let user = format!(
        "任务：{title}\n描述：{description}\n输入：{input}\n角色：{role_name}\n身份要求：{identity}\n候选者：\n{}\n\
         只返回一个候选者 UUID。",
        labels.join("\n")
    );
    let request = LlmRequest {
        model: ModelProfileRef::new(""),
        params: LlmParams::default(),
        messages: vec![LlmMessage::system(system), LlmMessage::user(user)],
        tools: Vec::new(),
    };
    let response = model.complete(request).await.ok()?;
    let chosen = response.message.content.trim().parse::<Uuid>().ok()?;
    candidates.contains(&chosen).then_some(chosen)
}

/// Fetch the task and its allowed operations when this agent is one of its
/// active actors. The agent should not have to discover its own context with
/// an extra tool call before deciding what to do.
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
        "allowed_operations": task.get("allowed_operations"),
    });
    serde_json::to_string_pretty(&details).ok()
}

async fn execute_task(
    config: &Config,
    definition: &AgentDefinition,
    model: Arc<OpenAiCompatibleModel>,
    shell: Option<Arc<dyn Shell>>,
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
        &config.foundry_token,
        task.project_id.to_string(),
    ));
    let workspace = foundry_shared::default_agent_workspace_dir(&config.agent_id.to_string());
    let services = ServiceCapsules::new(
        config.agent_id.to_string(),
        config.shell_image.clone(),
        workspace,
    );
    // `build_tools`/`build_runtime`/`system_prompt_for` all mean the same thing when they
    // fail - this round did not start - so they report it the same way the credential paths
    // below do. Left as bare `?` they were the one early exit that reported nothing:
    // `scan_assigned_tasks` already recorded the fingerprint, the task's stage/state never
    // changed, and a `design_baseline`/`code_summary_group` task stayed in its stage with a
    // single warn line instead of a visible failure (`build_runtime` refuses "role needs a
    // shell but the definition says `shell = false`", which an admin can save).
    let tools = match build_tools(definition, &client, shell.clone(), services) {
        Ok(tools) => tools,
        Err(error) => {
            finish_unstartable(&client, task, definition).await;
            return Err(error);
        }
    };
    let runtime = match build_runtime(definition, model, tools, shell.clone()) {
        Ok(runtime) => runtime,
        Err(error) => {
            finish_unstartable(&client, task, definition).await;
            return Err(error);
        }
    };

    let mut credential_refresh: Option<GitCredentialRefresher> = None;
    if definition.shell {
        let Some(shell) = shell.as_ref() else {
            finish_unstartable(&client, task, definition).await;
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
                    // credential. Answering that with a warn left the task in its stage with
                    // no operation and no comment, while the sibling branch below sent
                    // `{stage}:failed`.
                    finish_unstartable(&client, task, definition).await;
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
                finish_unstartable(&client, task, definition).await;
                return Err(anyhow::anyhow!("cannot fetch task credentials: {error}"));
            }
        }
    }

    let task_id = task.task_id.to_string();
    // A configured skill that no longer exists fails here (`skills::compose_system_prompt`
    // refuses to drop one silently), and so does a definition whose prompt cannot be read.
    // The task credentials are already in the shell at this point, so they are cleared
    // before the round is reported as not started.
    let system_prompt = match system_prompt_for(definition) {
        Ok(prompt) => prompt,
        Err(error) => {
            drop(credential_refresh);
            if definition.shell {
                clear_task_credentials(shell.as_ref()).await;
            }
            finish_unstartable(&client, task, definition).await;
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

    // Kept for the finishing step below: a deterministic summary graph answers with its last
    // node's output, and that answer is what says whether the group had anything to submit.
    let mut final_message = None;
    let succeeded = match runtime.run(request).await {
        Ok(result) => {
            tracing::info!(
                task_id = %task.task_id,
                final = %truncate(result.final_message.as_deref().unwrap_or(""), 1000),
                "agent task completed"
            );
            final_message = result.final_message;
            true
        }
        Err(error) => {
            tracing::warn!(task_id = %task.task_id, error = %error, "agent task failed");
            false
        }
    };

    drop(credential_refresh);
    if definition.shell {
        clear_task_credentials(shell.as_ref()).await;
    }
    finish_deterministic(
        &client,
        task,
        definition,
        succeeded,
        final_message.as_deref(),
    )
    .await;
    Ok(())
}

/// What a group summary run says about the group it summarised.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GroupSummary {
    /// The group staged design changes, pushed its branch and created its merge request.
    Submitted,
    /// The group submitted a branch whose content it did not change this round: the review
    /// stages would review exactly what they reviewed last time.
    Resubmitted,
    /// The group's design already matched the code: nothing was staged, no branch was
    /// pushed and no merge request was created.
    NothingToSubmit,
    /// The run's answer does not carry the flag (an older runtime, or another workflow).
    Unknown,
}

/// Read the summary graph's answer.
///
/// `VerifyNode` - the last node of the CodeSummary graph - answers
/// `{"next":"done","commit":…,"staged":…,"changed":…,"submitted":…}`, and that JSON is what
/// the run returns. The `submitted` flag had no reader: the finishing step answered
/// `submitted` for every successful run, so a group with nothing to publish entered the review
/// stages for a branch that does not exist, and the merge stage then failed with "no merge
/// request" and retried `summary` for as long as the task existed.
///
/// `changed` is what separates a submission from a resubmission. `submitted` alone cannot: a
/// group that re-enters `summary` for a merge retry, or after a review rejection its
/// summariser answers with "nothing to change", submits the branch the review already saw -
/// and reviewing that again is a loop, not progress. The workflow counts those rounds and
/// gives up on the group in its `failed` stage; a run that does not report `changed` (an older
/// runtime) keeps the old, uncounted behaviour.
fn group_summary_outcome(message: Option<&str>) -> GroupSummary {
    let Some(text) = message else {
        return GroupSummary::Unknown;
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
        return GroupSummary::Unknown;
    };
    match value.get("submitted").and_then(serde_json::Value::as_bool) {
        Some(true) => match value.get("changed").and_then(serde_json::Value::as_bool) {
            Some(false) => GroupSummary::Resubmitted,
            _ => GroupSummary::Submitted,
        },
        Some(false) => GroupSummary::NothingToSubmit,
        None => GroupSummary::Unknown,
    }
}

/// Report a run that never started, for every role whose task has a deterministic finish.
///
/// The three failure paths above (no shell, credentials that cannot be fetched, credentials
/// that cannot be written into the capsule) all mean the same thing to the task: this round
/// did not run. Only some of them used to be reported, so the same cause left a
/// `design_baseline` task sitting in `baseline` with one warn line in the agent log.
async fn finish_unstartable(
    client: &FoundryClient,
    task: &AssignedTask,
    definition: &AgentDefinition,
) {
    finish_deterministic(client, task, definition, false, None).await;
}

/// Report the deterministic finish for a role whose task has one.
///
/// A run that could not start and a run that ran and failed are the same answer to the task
/// (`succeeded = false`), so `execute_task` and `finish_unstartable` share this mapping
/// instead of each spelling out which roles have a finish. `finish_codesummary` itself
/// ignores roles outside `code_summary_group`, which is why the caller does not repeat the
/// workflow and stage guards.
async fn finish_deterministic(
    client: &FoundryClient,
    task: &AssignedTask,
    definition: &AgentDefinition,
    succeeded: bool,
    final_message: Option<&str>,
) {
    if definition.role.ends_with(":summarizer") {
        finish_codesummary(client, task, succeeded, final_message).await;
    }
    if definition.role == "design_baseline:architect" {
        finish_design_baseline(client, task, succeeded).await;
    } else if definition.role.starts_with("design_baseline:") {
        finish_design_baseline_review(client, task, definition, succeeded).await;
    }
}

async fn finish_codesummary(
    client: &FoundryClient,
    task: &AssignedTask,
    succeeded: bool,
    final_message: Option<&str>,
) {
    let operation = match task.workflow.as_str() {
        "code_summary_group" => match (succeeded, group_summary_outcome(final_message)) {
            (false, _) => "failed",
            (true, GroupSummary::Submitted | GroupSummary::Unknown) => "submitted",
            (true, GroupSummary::Resubmitted) => "resubmitted",
            (true, GroupSummary::NothingToSubmit) => "skipped",
        },
        _ => return,
    };
    let stage = task.stage.as_deref().unwrap_or("summary");
    let key = Uuid::now_v7().to_string();
    match client
        .send_task_operation(task.task_id, &format!("{stage}:{operation}"), &key)
        .await
    {
        Ok(_) => tracing::info!(
            task_id = %task.task_id,
            operation = %format!("{stage}:{operation}"),
            "code summary task finished"
        ),
        Err(error) => tracing::warn!(
            task_id = %task.task_id,
            error = %error,
            "cannot finish code summary task"
        ),
    }
}

async fn finish_design_baseline(client: &FoundryClient, task: &AssignedTask, succeeded: bool) {
    if task.workflow.as_str() != "design_baseline" {
        return;
    }
    let Some(stage) = task.stage.as_deref() else {
        return;
    };
    let operation = match (stage, succeeded) {
        ("baseline", true) => "baselined",
        ("fix", true) => "fixed",
        ("baseline" | "fix", false) => "failed",
        _ => return,
    };
    let key = format!(
        "design-baseline-finish:{}:{}:{}",
        task.task_id,
        stage,
        task.updated_at.unix_timestamp_nanos()
    );
    match client
        .send_task_operation(task.task_id, &format!("{stage}:{operation}"), &key)
        .await
    {
        Ok(_) => tracing::info!(
            task_id = %task.task_id,
            operation = %format!("{stage}:{operation}"),
            "design baseline task finished"
        ),
        Err(error) => tracing::warn!(
            task_id = %task.task_id,
            error = %error,
            "cannot finish design baseline task"
        ),
    }
}

async fn finish_design_baseline_review(
    client: &FoundryClient,
    task: &AssignedTask,
    definition: &AgentDefinition,
    succeeded: bool,
) {
    if succeeded
        || task.workflow.as_str() != "design_baseline"
        || !definition.role.starts_with("design_baseline:")
    {
        return;
    }
    let Some(stage) = task.stage.as_deref() else {
        return;
    };
    let key = format!(
        "design-baseline-review-failed:{}:{}:{}",
        task.task_id,
        stage,
        task.updated_at.unix_timestamp_nanos()
    );
    match client
        .send_task_operation(task.task_id, &format!("{stage}:failed"), &key)
        .await
    {
        Ok(_) => tracing::info!(
            task_id = %task.task_id,
            operation = %format!("{stage}:failed"),
            "design baseline review reported failure"
        ),
        Err(error) => tracing::warn!(
            task_id = %task.task_id,
            error = %error,
            "cannot report design baseline review failure"
        ),
    }
}

/// Credential values this process puts into the capsule, so they can be redacted out of the
/// log it writes about itself.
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

/// The single place a log line about the shell is produced: every secret this process knows
/// about is removed, URL credentials are removed, and the line is truncated. Command and
/// output both go through it.
fn redact_log_line(text: &str) -> String {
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

fn redact_credentials(command: &str) -> String {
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

fn truncate_log_line(line: &str) -> String {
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
    let base = format!("{identity}{}", definition.system_prompt);
    compose_system_prompt(&base, &definition.skills).map_err(|error| error.to_string())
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

fn build_runtime(
    definition: &AgentDefinition,
    model: Arc<OpenAiCompatibleModel>,
    tools: ToolRegistry,
    shell: Option<Arc<dyn Shell>>,
) -> anyhow::Result<AgentRuntime> {
    if definition.role == "design_baseline:architect" {
        let shell = shell.ok_or_else(|| {
            anyhow::anyhow!(
                "agent {} is a design baseline agent but has no shell",
                definition.name
            )
        })?;
        let state_dir = foundry_shared::default_foundry_dir()
            .join("state")
            .join("design-baseline");
        foundry_shared::ensure_private_dir(&state_dir).map_err(|error| {
            anyhow::anyhow!(
                "cannot create design baseline state directory {}: {error}",
                state_dir.display()
            )
        })?;
        Ok(AgentRuntime::new_design_baseline(
            model,
            Arc::new(tools),
            shell,
            state_dir,
        ))
    } else if definition.role == "requirements_analysis:analyst" {
        let shell = shell.ok_or_else(|| {
            anyhow::anyhow!(
                "agent {} is a requirements analyst but has no shell",
                definition.name
            )
        })?;
        Ok(AgentRuntime::new_requirement_analysis(
            model,
            Arc::new(tools),
            shell,
        ))
    } else if definition.role == "requirements_analysis:definition_reviewer" {
        let shell = shell.ok_or_else(|| {
            anyhow::anyhow!(
                "agent {} is a format reviewer but has no shell",
                definition.name
            )
        })?;
        Ok(AgentRuntime::new_requirement_definition_review(
            model,
            Arc::new(tools),
            shell,
        ))
    } else if definition.role == "requirements_analysis:content_reviewer" {
        let shell = shell.ok_or_else(|| {
            anyhow::anyhow!(
                "agent {} is a content reviewer but has no shell",
                definition.name
            )
        })?;
        Ok(AgentRuntime::new_requirement_content_review(
            model,
            Arc::new(tools),
            shell,
        ))
    } else if definition.role == "requirements_analysis:style_reviewer" {
        let shell = shell.ok_or_else(|| {
            anyhow::anyhow!(
                "agent {} is a style reviewer but has no shell",
                definition.name
            )
        })?;
        Ok(AgentRuntime::new_requirement_style_review(
            model,
            Arc::new(tools),
            shell,
        ))
    } else if definition.role == "requirements_analysis:merge_request_creator" {
        Ok(AgentRuntime::new_requirements_merge_request(
            model,
            Arc::new(tools),
        ))
    } else if definition.role == "requirement_design:designer" {
        Ok(AgentRuntime::new_requirement_quality_design(
            model,
            Arc::new(tools),
        ))
    } else if let Some(level) = definition
        .role
        .strip_prefix("requirement_design:l")
        .and_then(|rest| rest.strip_suffix("_reviewer"))
        .and_then(|level| level.parse::<u8>().ok())
    {
        Ok(AgentRuntime::new_requirement_quality_review(
            model,
            Arc::new(tools),
            level - 1,
        ))
    } else if definition.role == "requirement_design:finalizer" {
        Ok(AgentRuntime::new_requirement_quality_finalize(
            model,
            Arc::new(tools),
        ))
    } else if definition.role == "requirement_design:merge_request_creator" {
        Ok(AgentRuntime::new_requirements_merge_request(
            model,
            Arc::new(tools),
        ))
    } else if definition.role == "code_develop:developer" {
        Ok(AgentRuntime::new_code_develop(model, Arc::new(tools)))
    } else if let Some(level) = definition
        .role
        .strip_prefix("code_develop:l")
        .and_then(|rest| rest.strip_suffix("_reviewer"))
        .and_then(|level| level.parse::<u8>().ok())
    {
        Ok(AgentRuntime::new_code_quality_review(
            model,
            Arc::new(tools),
            level - 1,
        ))
    } else if definition.role == "code_develop:finalizer" {
        Ok(AgentRuntime::new_code_quality_finalize(
            model,
            Arc::new(tools),
        ))
    } else if definition.role == "integration_test:finalizer" {
        Ok(AgentRuntime::new_integration_test_finalize(
            model,
            Arc::new(tools),
        ))
    } else if definition.role == "architecture_design:designer" {
        Ok(AgentRuntime::new_architecture_quality_design(
            model,
            Arc::new(tools),
        ))
    } else if let Some(level) = definition
        .role
        .strip_prefix("architecture_design:l")
        .and_then(|rest| rest.strip_suffix("_reviewer"))
        .and_then(|level| level.parse::<u8>().ok())
    {
        Ok(AgentRuntime::new_architecture_quality_review(
            model,
            Arc::new(tools),
            level - 1,
        ))
    } else if definition.role == "architecture_design:finalizer" {
        Ok(AgentRuntime::new_architecture_quality_finalize(
            model,
            Arc::new(tools),
        ))
    } else if definition.role == "architecture_design:merge_request_creator" {
        Ok(AgentRuntime::new_architecture_merge_request(
            model,
            Arc::new(tools),
        ))
    } else if definition.role == "detailed_design:designer" {
        Ok(AgentRuntime::new_detail_quality_design(
            model,
            Arc::new(tools),
        ))
    } else if let Some(level) = definition
        .role
        .strip_prefix("detailed_design:l")
        .and_then(|rest| rest.strip_suffix("_reviewer"))
        .and_then(|level| level.parse::<u8>().ok())
    {
        Ok(AgentRuntime::new_detail_quality_review(
            model,
            Arc::new(tools),
            level - 1,
        ))
    } else if definition.role == "detailed_design:finalizer" {
        Ok(AgentRuntime::new_detail_quality_finalize(
            model,
            Arc::new(tools),
        ))
    } else if definition.role == "detailed_design:merge_request_creator" {
        Ok(AgentRuntime::new_detail_merge_request(
            model,
            Arc::new(tools),
        ))
    } else if definition.role == "interaction_design:designer" {
        Ok(AgentRuntime::new_interaction_quality_design(
            model,
            Arc::new(tools),
        ))
    } else if let Some(level) = definition
        .role
        .strip_prefix("interaction_design:l")
        .and_then(|rest| rest.strip_suffix("_reviewer"))
        .and_then(|level| level.parse::<u8>().ok())
    {
        Ok(AgentRuntime::new_interaction_quality_review(
            model,
            Arc::new(tools),
            level - 1,
        ))
    } else if definition.role == "interaction_design:finalizer" {
        Ok(AgentRuntime::new_interaction_quality_finalize(
            model,
            Arc::new(tools),
        ))
    } else if definition.role == "interaction_design:merge_request_creator" {
        Ok(AgentRuntime::new_interaction_merge_request(
            model,
            Arc::new(tools),
        ))
    } else if definition.role == "visual_design:designer" {
        Ok(AgentRuntime::new_visual_quality_design(
            model,
            Arc::new(tools),
        ))
    } else if let Some(level) = definition
        .role
        .strip_prefix("visual_design:l")
        .and_then(|rest| rest.strip_suffix("_reviewer"))
        .and_then(|level| level.parse::<u8>().ok())
    {
        Ok(AgentRuntime::new_visual_quality_review(
            model,
            Arc::new(tools),
            level - 1,
        ))
    } else if definition.role == "visual_design:finalizer" {
        Ok(AgentRuntime::new_visual_quality_finalize(
            model,
            Arc::new(tools),
        ))
    } else if definition.role == "visual_design:merge_request_creator" {
        Ok(AgentRuntime::new_visual_design_merge_request(
            model,
            Arc::new(tools),
        ))
    } else if definition.role.ends_with(":summarizer") {
        let shell = shell.ok_or_else(|| {
            anyhow::anyhow!(
                "agent {} is a CodeSummary agent but has no shell",
                definition.name
            )
        })?;
        // Which round this is comes from the role, not from the shape of the task input: the
        // group round writes to a branch of its own and hands it over as a merge request, the
        // project round commits to the shared `arche_branch`, so "the input did not look like a
        // group" may not quietly pick the second one (`codesummary::Round`).
        let round = if definition.role.starts_with("code_summary_group:") {
            codesummary::Round::Group
        } else {
            codesummary::Round::Project
        };
        Ok(AgentRuntime::new_codesummary(
            model,
            Arc::new(tools),
            shell,
            round,
        ))
    } else if let Some(mode) = deterministic_mode(&definition.role) {
        Ok(AgentRuntime::new_deterministic(
            model,
            mode,
            Arc::new(tools),
            shell,
        ))
    } else if let Some(mode) = hybrid_mode(&definition.role) {
        Ok(AgentRuntime::new_hybrid(
            model,
            mode,
            Arc::new(tools),
            shell,
        ))
    } else {
        Ok(AgentRuntime::new(model, Arc::new(tools)))
    }
}

fn deterministic_mode(role: &str) -> Option<DeterministicMode> {
    match role {
        "code_develop:merge_request_creator" => Some(DeterministicMode::CodeMergeRequestCreator),
        "code_develop:tester" => Some(DeterministicMode::CodeTester),
        "code_develop:merger" => Some(DeterministicMode::CodeMerger),
        "code_summary_group:merger" => Some(DeterministicMode::CodeSummaryMerger),
        "design_consistency_maintenance:scanner" => {
            Some(DeterministicMode::DesignConsistencyScanner)
        }
        "design_iteration:dispatcher" => Some(DeterministicMode::DesignDispatcher),
        "design_iteration:verifier" => Some(DeterministicMode::DesignVerifier),
        "architecture_design_iteration:dispatcher" => {
            Some(DeterministicMode::ArchitectureDesignDispatcher)
        }
        "architecture_design_iteration:verifier" => {
            Some(DeterministicMode::ArchitectureDesignVerifier)
        }
        "detailed_design_iteration:dispatcher" => Some(DeterministicMode::DetailedDesignDispatcher),
        "detailed_design_iteration:verifier" => Some(DeterministicMode::DetailedDesignVerifier),
        "development_iteration:dispatcher" => Some(DeterministicMode::DevelopmentDispatcher),
        "development_iteration:verifier" => Some(DeterministicMode::DevelopmentVerifier),
        "interaction_design_iteration:dispatcher" => {
            Some(DeterministicMode::InteractionDesignDispatcher)
        }
        "interaction_design_iteration:verifier" => {
            Some(DeterministicMode::InteractionDesignVerifier)
        }
        "visual_design_iteration:dispatcher" => Some(DeterministicMode::VisualDesignDispatcher),
        "visual_design_iteration:verifier" => Some(DeterministicMode::VisualDesignVerifier),
        "requirements_iteration:dispatcher" => Some(DeterministicMode::RequirementsDispatcher),
        "requirements_iteration:verifier" => Some(DeterministicMode::RequirementsVerifier),
        "test_iteration:dispatcher" => Some(DeterministicMode::TestDispatcher),
        "test_iteration:verifier" => Some(DeterministicMode::TestVerifier),
        "release:release_manager" => Some(DeterministicMode::ReleaseManager),
        "release:verifier" => Some(DeterministicMode::ReleaseVerifier),
        "release:deployer" => Some(DeterministicMode::ReleaseDeployer),
        "release:observer" => Some(DeterministicMode::ReleaseObserver),
        _ => None,
    }
}

fn hybrid_mode(role: &str) -> Option<DeterministicMode> {
    match role {
        "design_consistency_maintenance:integrator" => {
            Some(DeterministicMode::DesignConsistencyIntegrator)
        }
        "design:design_reviewer" => Some(DeterministicMode::DesignCleanupDesign),
        "design_change:design_reviewer" => Some(DeterministicMode::DesignCleanupDesignChange),
        "design_correction:design_reviewer" => {
            Some(DeterministicMode::DesignCleanupDesignCorrection)
        }
        "design_baseline:integrator" => Some(DeterministicMode::DesignCleanupDesignBaseline),
        _ => None,
    }
}

fn build_tools(
    definition: &AgentDefinition,
    client: &Arc<FoundryClient>,
    shell: Option<Arc<dyn Shell>>,
    services: Arc<ServiceCapsules>,
) -> anyhow::Result<ToolRegistry> {
    let mut tools = ToolRegistry::new();
    let _ = tools.register(Arc::new(ProjectTool::new(Arc::clone(client))));
    if definition.role == "dispatcher" {
        let _ = tools.register(Arc::new(TasksReadyListTool::new(Arc::clone(client))));
        let _ = tools.register(Arc::new(AgentsListTool::new(Arc::clone(client))));
        let _ = tools.register(Arc::new(AgentTemplatesListTool::new(Arc::clone(client))));
        let _ = tools.register(Arc::new(AgentCreateForRoleTool::new(Arc::clone(client))));
        let _ = tools.register(Arc::new(TaskAssignAgentTool::new(Arc::clone(client))));
        let _ = tools.register(Arc::new(TaskStartTool::new(Arc::clone(client))));
        let _ = tools.register(Arc::new(TaskGetTool::new(Arc::clone(client))));
        let _ = tools.register(Arc::new(TaskBindActorTool::new(Arc::clone(client))));
    }
    for tool in &definition.tools {
        match tool.as_str() {
            "task_get" => {
                let _ = tools.register(Arc::new(TaskGetTool::new(Arc::clone(client))));
            }
            "task_allowed_operations" => {
                let _ =
                    tools.register(Arc::new(TaskAllowedOperationsTool::new(Arc::clone(client))));
            }
            "task_operation" => {
                let _ = tools.register(Arc::new(TaskOperationTool::new(Arc::clone(client))));
            }
            "task_comment" => {
                let _ = tools.register(Arc::new(TaskCommentTool::new(Arc::clone(client))));
            }
            "task_history" => {
                let _ = tools.register(Arc::new(TaskHistoryTool::new(Arc::clone(client))));
            }
            "task_children" => {
                let _ = tools.register(Arc::new(TaskChildrenTool::new(Arc::clone(client))));
            }
            "task_spawn_children" => {
                let _ = tools.register(Arc::new(TaskSpawnChildrenTool::new(Arc::clone(client))));
            }
            "task_create_follow_up" => {
                let _ = tools.register(Arc::new(TaskCreateFollowUpTool::new(Arc::clone(client))));
            }
            "task_add_link" => {
                let _ = tools.register(Arc::new(TaskAddLinkTool::new(Arc::clone(client))));
            }
            "task_remove_link" => {
                let _ = tools.register(Arc::new(TaskRemoveLinkTool::new(Arc::clone(client))));
            }
            "task_links_list" => {
                let _ = tools.register(Arc::new(TaskLinksListTool::new(Arc::clone(client))));
            }
            "issue_get" => {
                let _ = tools.register(Arc::new(IssueGetTool::new(Arc::clone(client))));
            }
            "issue_comment" => {
                let _ = tools.register(Arc::new(IssueCommentTool::new(Arc::clone(client))));
            }
            "issue_create" => {
                let _ = tools.register(Arc::new(IssueCreateTool::new(Arc::clone(client))));
            }
            "issue_list" => {
                let _ = tools.register(Arc::new(IssueListTool::new(Arc::clone(client))));
            }
            "issue_triage_batch" => {
                let _ = tools.register(Arc::new(IssueTriageBatchTool::new(Arc::clone(client))));
            }
            "design_pool_batch" => {
                let _ = tools.register(Arc::new(DesignPoolBatchTool::new(Arc::clone(client))));
            }
            "development_pool_batch" => {
                let _ = tools.register(Arc::new(DevelopmentPoolBatchTool::new(Arc::clone(client))));
            }
            "architecture_design_pool_batch" => {
                let _ = tools.register(Arc::new(ArchitectureDesignPoolBatchTool::new(Arc::clone(
                    client,
                ))));
            }
            "detailed_design_pool_batch" => {
                let _ = tools.register(Arc::new(DetailedDesignPoolBatchTool::new(Arc::clone(
                    client,
                ))));
            }
            "interaction_pool_batch" => {
                let _ = tools.register(Arc::new(InteractionPoolBatchTool::new(Arc::clone(client))));
            }
            "visual_pool_batch" => {
                let _ = tools.register(Arc::new(VisualPoolBatchTool::new(Arc::clone(client))));
            }
            "requirements_pool_batch" => {
                let _ =
                    tools.register(Arc::new(RequirementsPoolBatchTool::new(Arc::clone(client))));
            }
            "tests_pool_batch" => {
                let _ = tools.register(Arc::new(TestsPoolBatchTool::new(Arc::clone(client))));
            }
            "issue_transition" => {
                let _ = tools.register(Arc::new(IssueTransitionTool::new(Arc::clone(client))));
            }
            "issue_triage_result" => {
                let _ = tools.register(Arc::new(IssueTriageResultTool::new(Arc::clone(client))));
            }
            "trigger_create" => {
                let _ = tools.register(Arc::new(TriggerCreateTool::new(Arc::clone(client))));
            }
            "trigger_list" => {
                let _ = tools.register(Arc::new(TriggerListTool::new(Arc::clone(client))));
            }
            "merge_request" => {
                let _ = tools.register(Arc::new(MergeRequestTool::new(Arc::clone(client))));
            }
            "git_merge_request" => {
                let _ = tools.register(Arc::new(GitMergeRequestTool::new(Arc::clone(client))));
            }
            "artifact_start" => {
                let shell = shell
                    .clone()
                    .ok_or_else(|| anyhow::anyhow!("artifact_start requires a shell"))?;
                let _ = tools.register(Arc::new(ArtifactStartTool::new(shell)));
            }
            "artifact_status" => {
                let shell = shell
                    .clone()
                    .ok_or_else(|| anyhow::anyhow!("artifact_status requires a shell"))?;
                let _ = tools.register(Arc::new(ArtifactStatusTool::new(shell)));
            }
            "artifact_logs" => {
                let shell = shell
                    .clone()
                    .ok_or_else(|| anyhow::anyhow!("artifact_logs requires a shell"))?;
                let _ = tools.register(Arc::new(ArtifactLogsTool::new(shell)));
            }
            "artifact_stop" => {
                let shell = shell
                    .clone()
                    .ok_or_else(|| anyhow::anyhow!("artifact_stop requires a shell"))?;
                let _ = tools.register(Arc::new(ArtifactStopTool::new(shell)));
            }
            "browser" => {
                let shell = shell
                    .clone()
                    .ok_or_else(|| anyhow::anyhow!("browser requires a shell"))?;
                let _ = tools.register(Arc::new(BrowserTool::new(shell)));
            }
            "desktop_screenshot" => {
                let shell = shell
                    .clone()
                    .ok_or_else(|| anyhow::anyhow!("desktop_screenshot requires a shell"))?;
                let _ = tools.register(Arc::new(DesktopScreenshotTool::new(shell)));
            }
            "desktop_input" => {
                let shell = shell
                    .clone()
                    .ok_or_else(|| anyhow::anyhow!("desktop_input requires a shell"))?;
                let _ = tools.register(Arc::new(DesktopInputTool::new(shell)));
            }
            "service_start" => {
                let _ = tools.register(Arc::new(ServiceStartTool::new(Arc::clone(&services))));
            }
            "service_status" => {
                let _ = tools.register(Arc::new(ServiceStatusTool::new(Arc::clone(&services))));
            }
            "service_logs" => {
                let _ = tools.register(Arc::new(ServiceLogsTool::new(Arc::clone(&services))));
            }
            "service_stop" => {
                let _ = tools.register(Arc::new(ServiceStopTool::new(Arc::clone(&services))));
            }
            _ => {}
        }
    }
    if definition.shell {
        let shell = shell.ok_or_else(|| {
            anyhow::anyhow!(
                "agent {} requires a shell but agentd did not create one",
                definition.name
            )
        })?;
        let _ = tools.register(Arc::new(ShellTool::new(Arc::clone(&shell))));
        let _ = tools.register(Arc::new(ReadFileTool::new(Arc::clone(&shell))));
        let _ = tools.register(Arc::new(ReadImageTool::new(Arc::clone(&shell))));
        let _ = tools.register(Arc::new(WriteFileTool::new(Arc::clone(&shell))));
        let _ = tools.register(Arc::new(EditFileTool::new(shell)));
    }
    Ok(tools)
}

#[cfg(test)]
mod tests {
    use super::*;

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

    /// `submitted` alone cannot say whether the review stages have anything new to look at:
    /// a group that re-enters `summary` without changing its branch submits the design the
    /// review already saw, and the workflow counts those rounds on `resubmitted`.
    #[test]
    fn a_resubmission_is_told_apart_from_a_submission() {
        let answer = |changed: &str| {
            Some(format!(
                r#"{{"next":"done","staged":false,"changed":{changed},"submitted":true}}"#
            ))
        };
        assert_eq!(
            group_summary_outcome(answer("true").as_deref()),
            GroupSummary::Submitted
        );
        assert_eq!(
            group_summary_outcome(answer("false").as_deref()),
            GroupSummary::Resubmitted
        );
        // A runtime that does not report `changed` keeps the old behaviour.
        assert_eq!(
            group_summary_outcome(Some(r#"{"next":"done","submitted":true}"#)),
            GroupSummary::Submitted
        );
        assert_eq!(
            group_summary_outcome(Some(r#"{"next":"done","submitted":false}"#)),
            GroupSummary::NothingToSubmit
        );
        assert_eq!(group_summary_outcome(None), GroupSummary::Unknown);
    }

    #[test]
    fn mechanical_roles_do_not_use_the_llm_runtime() {
        for role in [
            "code_develop:merge_request_creator",
            "code_develop:tester",
            "code_develop:merger",
            "code_summary_group:merger",
            "design_consistency_maintenance:scanner",
            "design_iteration:dispatcher",
            "design_iteration:verifier",
            "architecture_design_iteration:dispatcher",
            "architecture_design_iteration:verifier",
            "detailed_design_iteration:dispatcher",
            "detailed_design_iteration:verifier",
            "development_iteration:dispatcher",
            "development_iteration:verifier",
            "interaction_design_iteration:dispatcher",
            "interaction_design_iteration:verifier",
            "visual_design_iteration:dispatcher",
            "visual_design_iteration:verifier",
            "requirements_iteration:dispatcher",
            "requirements_iteration:verifier",
            "test_iteration:dispatcher",
            "test_iteration:verifier",
            "release:release_manager",
            "release:verifier",
            "release:deployer",
            "release:observer",
        ] {
            assert!(
                deterministic_mode(role).is_some(),
                "{role} should use a deterministic runtime"
            );
        }
        for role in [
            "design_consistency_maintenance:integrator",
            "design:design_reviewer",
            "design_change:design_reviewer",
            "design_correction:design_reviewer",
            "design_baseline:integrator",
        ] {
            assert!(
                hybrid_mode(role).is_some(),
                "{role} should use a hybrid runtime"
            );
        }
        for role in [
            "code_develop:developer",
            "code_develop:code_reviewer",
            "release:approver",
            "triage:triage",
        ] {
            assert!(
                deterministic_mode(role).is_none() && hybrid_mode(role).is_none(),
                "{role} needs judgment and should stay on the LLM runtime"
            );
        }
    }
}
