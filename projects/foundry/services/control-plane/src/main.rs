//! Foundry control plane.
//!
//! Composition root: the only place that knows which adapters are used.
//! Operational state lives in Postgres; migrations run at startup so a fresh
//! database converges before the first request.
//!
//! Bootstrap is interactive: while the account table is empty the service
//! serves only the first-run setup flow. The operator first signs in with the
//! initial account and password from the config file (an authorization
//! identity, not an account), then creates the real first administrator. There
//! is no default account, no auto-created administrator and no default
//! project. Once accounts exist setup is unreachable, and login sessions are
//! the only source of actor identity. Projects are created explicitly by an
//! account; startup never seeds or repairs domain data. One-time storage
//! migrations may move repository refs before the service starts.

use foundry_adapter_policy::DemoPolicy;
use foundry_adapter_postgres::{
    PostgresEventSink, PostgresStore, PostgresTaskDispatcher, PostgresWorkflowCatalog,
    listen_issue_changes,
};
use foundry_api_http::{AppState, SetupState};
use foundry_app::{
    AccountService, AgentAdminUseCases, ArcheGateway, AuthService, GitMergeRequestRepository,
    GitMergeRequestService, IssueService, MergeRequestRepository, MergeRequestService, NewTask,
    ProjectFilter, ProjectRepository, ProjectService, ProjectUseCases, TaskCommand, TaskDispatcher,
    TaskFilter, TaskLinkService, TaskLinkUseCases, TaskRepository, TaskService, TaskUseCases,
    TaskViewer, TriggerService, TriggerUseCases, WorkflowCatalog, WorkflowService,
    WorkflowUseCases,
};
use foundry_domain::{TaskState, WorkflowId};
use foundry_shared::{AgentLogFiles, Config};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

mod agent_admin;
mod agent_credentials;
mod arche;
mod arche_ssh;
mod delivery;
mod git_delivery;
mod git_gateway;
mod git_ssh;
mod github_app;
mod iterations;
mod migrations;
mod platform_agents;
mod project_purge;
mod supervisor;
mod workflow_catalog;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    foundry_shared::init_tracing("foundry=info,tower_http=info");

    let config = Config::from_file()?;
    match &config.config_file {
        Some(path) => tracing::info!(path = %path.display(), "loaded config file"),
        None => match foundry_shared::default_config_path() {
            Some(path) => tracing::info!(
                path = %path.display(),
                "no config file found; using environment and defaults"
            ),
            None => tracing::info!("no config file found; using environment and defaults"),
        },
    }
    if !config.secure_cookies {
        // The session cookie is the only identity a browser holds, and it is handed out
        // without `Secure`: anything that sees the request can replay it for up to
        // `session_ttl_hours`. Say so once at startup, because nothing else in the system
        // can tell whether this deployment is behind TLS.
        tracing::warn!(
            "secure_cookies is disabled: console session cookies travel without `Secure`; \
             enable it (foundry.toml `secure_cookies = true` or FOUNDRY_SECURE_COOKIES=1) \
             wherever the console is reached over TLS"
        );
    }
    let store =
        Arc::new(PostgresStore::connect_with_max_connections(&config.database_url, 5).await?);
    store.migrate().await?;
    migrations::migrate_arche_repositories(store.as_ref(), &config.arche_root).await?;
    store.seed_builtin_workflows().await?;
    let events = Arc::new(PostgresEventSink::new(store.pool().clone()));
    let policy = Arc::new(DemoPolicy);
    let workflow_dir = std::env::var("FOUNDRY_WORKFLOW_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            if Path::new("workflows").is_dir() {
                PathBuf::from("workflows")
            } else {
                PathBuf::from("projects/foundry/workflows")
            }
        });
    match foundry_domain::task::definition::files::load_directory(&workflow_dir) {
        Ok(count) => tracing::info!(
            directory = %workflow_dir.display(),
            count,
            "loaded file-system workflow definitions"
        ),
        Err(error) => tracing::warn!(
            directory = %workflow_dir.display(),
            %error,
            "cannot load file-system workflow definitions"
        ),
    }
    let database_workflows: Arc<dyn WorkflowCatalog> =
        Arc::new(PostgresWorkflowCatalog::new(store.pool().clone()));
    let workflows: Arc<dyn WorkflowCatalog> = Arc::new(
        workflow_catalog::CompositeWorkflowCatalog::new(database_workflows),
    );
    let task_dispatcher: Arc<dyn TaskDispatcher> = Arc::new(PostgresTaskDispatcher::new(
        store.pool().clone(),
        Arc::clone(&workflows),
    ));
    reevaluate_transitions(store.as_ref(), task_dispatcher.as_ref()).await;

    let issues = Arc::new(IssueService::new(
        Arc::clone(&store),
        Arc::clone(&events),
        Arc::clone(&policy),
    ));
    let accounts = Arc::new(AccountService::new(Arc::clone(&store)));
    let arche_ssh_base = config
        .arche_ssh_url
        .clone()
        .unwrap_or_else(|| format!("ssh://foundry-arche@{}", arche::host_ip()));
    tracing::info!(
        ssh = %arche_ssh_base,
        root = %config.arche_root.display(),
        "using Arche repositories"
    );
    let arche_ssh = Arc::new(
        arche_ssh::ArcheSsh::new(
            &foundry_shared::default_foundry_dir(),
            arche_ssh_base.clone(),
            config.arche_root.clone(),
            store.pool().clone(),
        )
        .map_err(|error| anyhow::anyhow!(error))?,
    );
    arche_ssh
        .refresh_authorized_keys()
        .await
        .map_err(|error| anyhow::anyhow!(error))?;
    let arche_repos: Arc<dyn foundry_app::ports::ArcheProvisioner> = Arc::new(
        arche::ArcheRepositoryProvisioner::new(config.arche_root.clone(), &arche_ssh_base),
    );
    let github =
        github_app::GitHubApp::from_config(&config).map_err(|error| anyhow::anyhow!(error))?;
    let github = github.map(Arc::new);
    if github.is_some() {
        tracing::info!("GitHub App credential broker enabled");
    }
    let git_gateway_root = std::env::var("FOUNDRY_GIT_GATEWAY_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|_| foundry_shared::default_foundry_dir().join("git"));
    let git_ssh_base = format!("fornax@{}", arche::host_ip());
    tracing::info!(
        ssh = %git_ssh_base,
        root = %git_gateway_root.display(),
        "using Fornax Git repositories"
    );
    let git_ssh = Arc::new(
        git_ssh::GitSsh::new(
            &foundry_shared::default_foundry_dir(),
            git_ssh_base,
            git_gateway_root.clone(),
            store.pool().clone(),
        )
        .map_err(|error| anyhow::anyhow!(error))?
        .with_github(github.clone()),
    );
    git_ssh.resume_pending().await;
    let git_projects = Arc::new(git_ssh::GitProjects::new(Arc::clone(&git_ssh)));
    let git_provisioner: Arc<dyn foundry_app::GitProvisioner> = git_projects.clone();
    let projects = Arc::new(
        ProjectService::new(
            Arc::clone(&store),
            Arc::clone(&store),
            Arc::clone(&events),
            Arc::clone(&workflows),
            Arc::clone(&task_dispatcher),
            arche_repos,
        )
        .with_git_provisioner(git_provisioner),
    );
    let task_repository: Arc<dyn TaskRepository> = store.clone();
    let task_projects: Arc<dyn ProjectRepository> = store.clone();
    let tasks = Arc::new(
        TaskService::new(
            task_repository,
            Arc::clone(&task_dispatcher),
            Arc::clone(&workflows),
        )
        // Task creation has to see whether the project is archived: an archived project is
        // read-only, and the task creators are one of its write paths.
        .with_projects(task_projects),
    );
    let workflows_admin: Arc<dyn WorkflowUseCases> = Arc::new(WorkflowService::new(
        Arc::clone(&store),
        Arc::clone(&store),
        Arc::clone(&events),
    ));
    let task_links: Arc<dyn TaskLinkUseCases> = Arc::new(TaskLinkService::new(
        Arc::clone(&store),
        Arc::clone(&store),
        Arc::clone(&store),
        Arc::clone(&store),
        Arc::clone(&store),
        Arc::clone(&events),
    ));
    let auth = Arc::new(AuthService::new(
        Arc::clone(&store),
        Arc::clone(&store),
        config.session_ttl_hours,
    ));
    let credential_auth = Arc::clone(&auth);
    let setup_required = accounts.setup_required().await?;
    if setup_required {
        // Without the gate, anyone who can reach the port could claim the
        // first administrator. Refuse to start rather than expose an
        // unauthorized setup window.
        if config
            .bootstrap_password
            .as_deref()
            .filter(|value| !value.is_empty())
            .is_none()
        {
            anyhow::bail!(
                "the account table is empty but no initialization password is configured; \
                 set bootstrap_password in the Foundry config file or \
                 FOUNDRY_BOOTSTRAP_PASSWORD to authorize first-run setup"
            );
        }
        tracing::warn!(
            "no accounts exist; open http://{}/setup, sign in with the configured initial \
             account and password, then create the first administrator",
            config.addr
        );
    } else {
        // Refuse to start an unreachable system: accounts exist but nobody can
        // administer it. Recover by restoring an administrator in the database.
        accounts.require_active_admin().await?;
    }

    let setup = Arc::new(SetupState::new(
        setup_required,
        config.bootstrap_handle.clone(),
        config.bootstrap_name.clone(),
        if setup_required {
            config.bootstrap_password.as_deref()
        } else {
            None
        },
    ));
    let host = if config.addr.ip().is_unspecified() {
        "127.0.0.1".to_string()
    } else {
        config.addr.ip().to_string()
    };
    let agent_logs = Arc::new(AgentLogFiles::new(AgentLogFiles::default_dir()));
    let supervisor = supervisor::AgentSupervisor::new(
        Arc::clone(&store),
        config.database_url.clone(),
        format!("http://{host}:{}", config.addr.port()),
        config.session_ttl_hours,
        config.openai_api_key.clone().unwrap_or_default(),
        config.shell_image.clone(),
        config.desktop_image.clone(),
        Arc::clone(&agent_logs),
    );
    supervisor.reap_orphans().await;
    let agents: Arc<dyn AgentAdminUseCases> = Arc::new(agent_admin::PostgresAgentAdmin::new(
        Arc::clone(&store),
        Arc::clone(&supervisor),
        config
            .openai_base_url
            .clone()
            .unwrap_or_else(|| "http://127.0.0.1:11434/v1".to_string()),
        config
            .openai_model
            .clone()
            .unwrap_or_else(|| "qwen2.5-coder".to_string()),
    ));
    let arche_access = Arc::new(foundry_api_http::ArcheAccess::new(
        config.arche_root.clone(),
    ));
    let arche_gateway: Arc<dyn ArcheGateway> = arche_access.clone();
    let task_use_cases: Arc<dyn TaskUseCases> = tasks.clone();
    let merge_requests = Arc::new(MergeRequestService::new(
        Arc::clone(&store) as Arc<dyn MergeRequestRepository>,
        Arc::clone(&task_use_cases),
        Arc::clone(&task_dispatcher),
        Arc::clone(&workflows),
        Arc::clone(&store) as Arc<dyn foundry_app::AccountRepository>,
        arche_gateway,
    ));
    let git_delivery = Arc::new(git_delivery::GitDeliveryService::new(
        git_gateway_root.clone(),
        github.clone(),
        std::env::var("FOUNDRY_GITLAB_TOKEN").ok(),
    ));
    let git_merge_requests = Arc::new(GitMergeRequestService::with_delivery(
        Arc::clone(&store) as Arc<dyn GitMergeRequestRepository>,
        git_delivery,
    ));
    let trigger_service = Arc::new(TriggerService::new(
        Arc::clone(&store),
        Arc::clone(&store),
        Arc::clone(&store),
        Arc::clone(&tasks),
    ));
    let triggers: Arc<dyn TriggerUseCases> = trigger_service.clone();
    match ProjectRepository::list(store.as_ref(), ProjectFilter::default()).await {
        Ok(projects) => {
            for project in projects {
                if let Err(error) = triggers.ensure_code_optimization(project.id).await {
                    tracing::warn!(
                        project_id = %project.id,
                        %error,
                        "cannot ensure default code-optimization trigger"
                    );
                }
                if let Some(root_id) = project.root_task_id {
                    // File-system root workflows create triage themselves. The
                    // legacy ensure pass only applies to database roots.
                    let file_root = task_use_cases
                        .get(project.id, root_id, TaskViewer::system())
                        .await
                        .is_ok_and(|task| {
                            task.workflow_version
                                >= foundry_domain::task::definition::files::FILE_VERSION_BASE
                        });
                    if file_root {
                        continue;
                    }
                    // Same trap as `ensure_iteration_task`: the default filter leaves `limit`
                    // unset, which the Postgres adapter binds as `limit 100` over
                    // `order by created_at` - the *oldest* hundred tasks. The persistent triage
                    // task of a project with more history than that is invisible, so every
                    // restart created another one and several triage agents worked the same
                    // pool. Ask for the triage tasks of this project and take the newest
                    // unfinished one.
                    let filter = TaskFilter {
                        workflow: Some(WorkflowId::new("triage")),
                        limit: Some(i64::MAX),
                        ..TaskFilter::default()
                    };
                    match task_use_cases
                        .list(project.id, filter, TaskViewer::system())
                        .await
                    {
                        Ok(tasks) => {
                            let has_triage = tasks.iter().any(|task| {
                                task.workflow.as_str() == "triage"
                                    && !matches!(
                                        task.state,
                                        TaskState::Completed | TaskState::Failed
                                    )
                            });
                            if !has_triage
                                && let Some(owner) = project.members.iter().find(|member| {
                                    member.role == foundry_domain::ProjectRole::Owner
                                })
                                && let Err(error) = task_use_cases
                                    .create_task(
                                        project.id,
                                        NewTask {
                                            parent_id: root_id,
                                            workflow: "triage".to_string(),
                                            title: "分诊".to_string(),
                                            description: "常驻分诊任务。".to_string(),
                                            input: serde_json::json!({}),
                                        },
                                        owner.account_id,
                                    )
                                    .await
                            {
                                tracing::warn!(
                                    project_id = %project.id,
                                    %error,
                                    "cannot ensure the persistent triage task"
                                );
                            }
                        }
                        Err(error) => {
                            tracing::warn!(
                                project_id = %project.id,
                                %error,
                                "cannot list tasks to ensure the triage task"
                            );
                        }
                    }
                }
            }
        }
        Err(error) => {
            tracing::warn!(%error, "cannot list projects to ensure default triggers");
        }
    }
    let scheduler = Arc::clone(&trigger_service);
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(30));
        loop {
            interval.tick().await;
            if let Err(error) = scheduler.run_due(time::OffsetDateTime::now_utc()).await {
                tracing::warn!(%error, "trigger scheduler sweep failed");
            }
        }
    });
    let wake_store = Arc::clone(&store);
    let wake_tasks = Arc::clone(&task_use_cases);
    let wake_issues = Arc::clone(&issues);
    let wake_database_url = config.database_url.clone();
    tokio::spawn(async move {
        loop {
            let mut notifications = match listen_issue_changes(&wake_database_url).await {
                Ok(receiver) => receiver,
                Err(error) => {
                    tracing::warn!(%error, "cannot listen for issue changes");
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    continue;
                }
            };
            iterations::reconcile_iterations(
                wake_store.as_ref(),
                wake_tasks.as_ref(),
                wake_issues.as_ref(),
            )
            .await;
            let mut interval = tokio::time::interval(Duration::from_secs(30));
            loop {
                tokio::select! {
                    _ = interval.tick() => {}
                    notification = notifications.recv() => {
                        if notification.is_none() {
                            break;
                        }
                    }
                }
                iterations::reconcile_iterations(
                    wake_store.as_ref(),
                    wake_tasks.as_ref(),
                    wake_issues.as_ref(),
                )
                .await;
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    });
    let project_purger: Arc<dyn foundry_api_http::ProjectPurger> =
        Arc::new(project_purge::ProjectPurger::new(
            Arc::clone(&projects) as Arc<dyn ProjectUseCases>,
            Arc::clone(&store),
            Arc::clone(&supervisor),
            config.arche_root.clone(),
            git_gateway_root.clone(),
            Arc::clone(&agent_logs),
            Arc::clone(&arche_ssh),
            Arc::clone(&git_ssh),
        ));
    let quality: Arc<dyn foundry_app::QualityUseCases> =
        Arc::new(foundry_app::QualityService::new(Arc::clone(&store)));
    let gateway_auth: Arc<dyn foundry_app::AuthUseCases> = auth.clone();
    let gateway_projects: Arc<dyn git_gateway::GitProjectAccess> = projects.clone();
    let git_gateway_state = git_gateway::GitGatewayState::new(
        git_gateway_root.clone(),
        gateway_auth,
        gateway_projects,
        Arc::clone(&git_merge_requests),
    );
    // The task dispatcher loop writes what it cannot do back to the task, so it needs the
    // task use cases as well; `tasks` itself moves into the API state below.
    let task_use_cases: Arc<dyn TaskUseCases> = Arc::clone(&tasks) as Arc<dyn TaskUseCases>;
    let state = AppState {
        issues,
        accounts,
        projects,
        tasks,
        triggers,
        agents,
        quality,
        agent_logs,
        workflows: workflows_admin,
        workflow_catalog: Arc::clone(&workflows),
        code: Arc::new(foundry_api_http::CodeAccess::new(git_gateway_root.clone())),
        code_comments: Arc::new(foundry_app::CodeCommentService::new(Arc::clone(&store))),
        file_scores: Arc::new(foundry_app::FileQualityScoreService::new(Arc::clone(
            &store,
        ))),
        task_links,
        auth,
        setup,
        editor: Arc::new(foundry_api_http::EditorAssets::new(resolve_editor_dir(
            &config.editor_dir,
        ))),
        arche: arche_access,
        merge_requests: Arc::clone(&merge_requests),
        git_merge_requests: Arc::clone(&git_merge_requests),
        project_purger: Some(project_purger),
        git_import: Some(git_projects.clone()),
        secure_cookies: config.secure_cookies,
    };
    let credentials = agent_credentials::CredentialState {
        auth: credential_auth,
        store: Arc::clone(&store),
        github,
        ssh: arche_ssh,
        git_ssh: Arc::clone(&git_ssh),
    };
    let app = foundry_api_http::router(state)
        .merge(agent_credentials::router(credentials))
        .merge(git_gateway::router(git_gateway_state));
    tokio::spawn(delivery::run_merge_request_delivery(
        Arc::clone(&store),
        Arc::clone(&merge_requests),
        task_use_cases,
    ));
    tokio::spawn(run_task_dispatcher(task_dispatcher));

    let listener = tokio::net::TcpListener::bind(config.addr).await?;
    tracing::info!(
        addr = %config.addr,
        "foundry control plane listening"
    );
    let platform_store = Arc::clone(&store);
    let platform_supervisor = Arc::clone(&supervisor);
    let platform_base = config.openai_base_url.clone();
    let platform_model = config.openai_model.clone();
    let platform_has_key = config.openai_api_key.is_some();
    tokio::spawn(async move {
        platform_agents::ensure_project_agents(
            platform_store,
            platform_supervisor,
            platform_base,
            platform_model,
            platform_has_key,
        )
        .await;
    });
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    tracing::info!("http server stopped; stopping agentd processes");
    if tokio::time::timeout(Duration::from_secs(10), supervisor.shutdown_all())
        .await
        .is_err()
    {
        tracing::warn!("agent shutdown timed out");
    }
    Ok(())
}

/// Locate the editor build.
///
/// A relative `editor_dir` is relative to the process working directory, but
/// the documented launch command (`cargo run -p foundry-control-plane` from the
/// workspace root) does not share it. Fall back to the same path under the
/// project root this binary was built from, which covers every launch
/// directory inside the repository.
fn resolve_editor_dir(configured: &Path) -> PathBuf {
    if configured.is_absolute() || configured.is_dir() {
        return configured.to_path_buf();
    }
    let candidate = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(configured);
    if candidate.is_dir() {
        candidate
    } else {
        configured.to_path_buf()
    }
}

#[cfg(unix)]
async fn shutdown_signal() {
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .expect("install SIGTERM handler");
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = terminate.recv() => {}
    }
    tracing::info!("shutdown signal received; waiting for requests and agents to stop");
}

#[cfg(not(unix))]
async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
    tracing::info!("shutdown signal received; waiting for requests and agents to stop");
}

async fn reevaluate_transitions(store: &PostgresStore, dispatcher: &dyn TaskDispatcher) {
    let ids = match store.in_progress_task_ids().await {
        Ok(ids) => ids,
        Err(error) => {
            tracing::warn!(error = %error, "cannot list in-progress tasks for transition recheck");
            return;
        }
    };
    let mut checked = 0;
    for id in ids {
        match dispatcher.process(id, Some(TaskCommand::Reevaluate)).await {
            Ok(()) => checked += 1,
            Err(error) => {
                tracing::warn!(task_id = %id, error = %error, "transition recheck failed");
            }
        }
    }
    tracing::info!(tasks = checked, "startup transition recheck finished");
}

/// Advances task workflows and reconciles durable state into agent
/// activations. Notifications are not persisted; this loop rebuilds missed
/// ones from task state, assignments and Issue comments.
///
/// Only cheap state transitions run here: the merge-request reconciliation and
/// the automatic merges live in `run_merge_request_delivery`, so external I/O
/// cannot delay a tick of this loop.
async fn run_task_dispatcher(dispatcher: Arc<dyn TaskDispatcher>) {
    let mut interval = tokio::time::interval(Duration::from_secs(1));
    loop {
        interval.tick().await;
        match dispatcher.dispatch_ready().await {
            Ok(0) => {}
            Ok(count) => tracing::debug!(count, "woke ready tasks"),
            Err(error) => tracing::warn!(%error, "task scheduler failed"),
        }
        match dispatcher.process_pending(100).await {
            Ok(0) => {}
            Ok(count) => tracing::debug!(count, "processed task trigger partitions"),
            Err(error) => tracing::warn!(%error, "task dispatcher failed"),
        }
    }
}
