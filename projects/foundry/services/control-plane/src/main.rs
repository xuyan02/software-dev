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
    REVIEW_SCAN_LIMIT, listen_issue_changes,
};
use foundry_api_http::{AppState, SetupState};
use foundry_app::{
    AccountService, AgentAdminUseCases, ArcheGateway, AuthService, CreateArcheMergeRequest,
    GitMergeRequestRepository, GitMergeRequestService, IssueFilter, IssueService, IssueUseCases,
    MergeRequestRepository, MergeRequestService, NewTask, ProjectFilter, ProjectRepository,
    ProjectService, ProjectUseCases, TaskCommand, TaskDispatcher, TaskFilter, TaskLinkService,
    TaskLinkUseCases, TaskRepository, TaskService, TaskUseCases, TaskViewer, TriggerService,
    TriggerUseCases, WorkflowCatalog, WorkflowService, WorkflowUseCases,
};
use foundry_domain::{OperationName, StageKey, TaskState, WorkflowId};
use foundry_shared::{AgentLogFiles, Config};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

mod agent_admin;
mod agent_credentials;
mod arche;
mod arche_ssh;
mod git_delivery;
mod git_gateway;
mod github_app;
mod platform_agents;
mod project_purge;
mod supervisor;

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
    migrate_arche_repositories(store.as_ref(), &config.arche_root).await?;
    store.seed_builtin_workflows().await?;
    let events = Arc::new(PostgresEventSink::new(store.pool().clone()));
    let policy = Arc::new(DemoPolicy);
    let workflows: Arc<dyn WorkflowCatalog> =
        Arc::new(PostgresWorkflowCatalog::new(store.pool().clone()));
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
    let accounts = Arc::new(AccountService::new(Arc::clone(&store), Arc::clone(&events)));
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
    let projects = Arc::new(ProjectService::new(
        Arc::clone(&store),
        Arc::clone(&store),
        Arc::clone(&events),
        Arc::clone(&workflows),
        Arc::clone(&task_dispatcher),
        arche_repos,
    ));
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
    let github =
        github_app::GitHubApp::from_config(&config).map_err(|error| anyhow::anyhow!(error))?;
    let github = github.map(Arc::new);
    if github.is_some() {
        tracing::info!("GitHub App credential broker enabled");
    }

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
    let git_gateway_root = std::env::var("FOUNDRY_GIT_GATEWAY_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|_| config.arche_root.join("git"));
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
                if let Err(error) = triggers.ensure_daily_check(project.id).await {
                    tracing::warn!(
                        project_id = %project.id,
                        %error,
                        "cannot ensure default daily-check trigger"
                    );
                }
                if let Some(root_id) = project.root_task_id {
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
            reconcile_iterations(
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
                reconcile_iterations(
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
        secure_cookies: config.secure_cookies,
    };
    let credentials = agent_credentials::CredentialState {
        auth: credential_auth,
        store: Arc::clone(&store),
        github,
        ssh: arche_ssh,
    };
    let app = foundry_api_http::router(state)
        .merge(agent_credentials::router(credentials))
        .merge(git_gateway::router(git_gateway_state));
    tokio::spawn(run_task_dispatcher(
        task_dispatcher,
        Arc::clone(&store),
        Arc::clone(&merge_requests),
        task_use_cases,
    ));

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

/// Ensure exactly one long-lived iteration task exists for each non-empty
/// Issue pool, and wake it when it is waiting for work.
#[derive(Clone, Copy)]
struct IterationSpec {
    workflow: &'static str,
    pool: &'static str,
    title: &'static str,
    description: &'static str,
}

const ITERATIONS: &[IterationSpec] = &[
    IterationSpec {
        workflow: "requirements_iteration",
        pool: "requirements",
        title: "需求设计迭代",
        description: "处理需求池中的 Issue。",
    },
    IterationSpec {
        workflow: "interaction_design_iteration",
        pool: "interaction",
        title: "交互设计迭代",
        description: "处理交互池中的 Issue。",
    },
    IterationSpec {
        workflow: "visual_design_iteration",
        pool: "visual",
        title: "视觉设计迭代",
        description: "处理视觉设计池中的 Issue。",
    },
    IterationSpec {
        workflow: "architecture_design_iteration",
        pool: "architecture_design",
        title: "架构设计迭代",
        description: "处理架构设计池中的 Issue。",
    },
    IterationSpec {
        workflow: "detailed_design_iteration",
        pool: "detailed_design",
        title: "详细设计迭代",
        description: "处理详细设计池中的 Issue。",
    },
    IterationSpec {
        workflow: "development_iteration",
        pool: "development",
        title: "开发迭代",
        description: "处理开发池中的 Issue。",
    },
    IterationSpec {
        workflow: "test_iteration",
        pool: "tests",
        title: "测试迭代",
        description: "处理测试池中的 Issue。",
    },
];

async fn reconcile_iterations(
    store: &PostgresStore,
    tasks: &dyn TaskUseCases,
    issues: &dyn IssueUseCases,
) {
    let projects = match ProjectRepository::list(store, ProjectFilter::default()).await {
        Ok(projects) => projects,
        Err(error) => {
            tracing::warn!(%error, "cannot list projects to reconcile iterations");
            return;
        }
    };
    for project in projects {
        let Some(root_id) = project.root_task_id else {
            continue;
        };
        let Some(owner) = project
            .members
            .iter()
            .find(|member| member.role == foundry_domain::ProjectRole::Owner)
        else {
            continue;
        };
        // Only pooled Issues can answer this question, so only they are read: the filter is
        // what keeps this reconcile - which runs per project on start, on every issue change
        // and every 30s - from reading the project's whole Issue history to compute a set of
        // at most seven pool names.
        let pooled_filter = IssueFilter {
            status: Some(foundry_domain::IssueStatus::Pooled),
            ..IssueFilter::default()
        };
        let pooled = match issues.list(project.id, pooled_filter).await {
            Ok(issues) => issues
                .into_iter()
                .filter_map(|issue| issue.pool.map(|pool| pool.as_str()))
                .collect::<std::collections::BTreeSet<_>>(),
            Err(error) => {
                tracing::warn!(project_id = %project.id, %error, "cannot list pooled Issues");
                continue;
            }
        };
        let root = match tasks.get(project.id, root_id, TaskViewer::system()).await {
            Ok(root) => Some(root),
            Err(error) => {
                tracing::warn!(project_id = %project.id, %error, "cannot read project root task");
                None
            }
        };
        // Projects started before the iteration split keep an old root task.
        // Its `created` block does not run again, so backfill the current
        // iterations here. Only active `software_development` roots get the
        // full set; other roots create an iteration when its pool has work.
        let backfill = root.as_ref().is_some_and(|root| {
            root.workflow.as_str() == "software_development"
                && !matches!(root.state, TaskState::Completed | TaskState::Failed)
        });
        for spec in ITERATIONS {
            if !backfill && !pooled.contains(spec.pool) {
                continue;
            }
            ensure_iteration_task(
                tasks,
                project.id,
                root_id,
                owner.account_id,
                spec,
                pooled.contains(spec.pool),
            )
            .await;
        }
    }
}

async fn ensure_iteration_task(
    tasks: &dyn TaskUseCases,
    project_id: uuid::Uuid,
    root_id: uuid::Uuid,
    owner_id: uuid::Uuid,
    spec: &IterationSpec,
    has_work: bool,
) {
    // The default filter leaves `limit` unset, which the Postgres adapter binds as `limit 100`
    // over `order by created_at` - the *oldest* hundred tasks of the project. A project that has
    // been through more than 100 rounds of this workflow never saw its current iteration task,
    // so `active` came out `None` and every reconcile pass created another one: several
    // iteration tasks then ran in parallel on the same pool. Ask for the whole history and take
    // the newest unfinished task.
    let filter = TaskFilter {
        workflow: Some(WorkflowId::new(spec.workflow)),
        limit: Some(i64::MAX),
        ..TaskFilter::default()
    };
    let active = match tasks.list(project_id, filter, TaskViewer::system()).await {
        Ok(tasks) => tasks
            .into_iter()
            .filter(|task| task.state != TaskState::Completed)
            .max_by_key(|task| task.created_at),
        Err(error) => {
            tracing::warn!(%project_id, %error, "cannot list iteration tasks");
            return;
        }
    };
    let Some(task) = active else {
        if let Err(error) = tasks
            .create_task(
                project_id,
                NewTask {
                    parent_id: root_id,
                    workflow: spec.workflow.to_string(),
                    title: spec.title.to_string(),
                    description: spec.description.to_string(),
                    input: serde_json::json!({}),
                },
                owner_id,
            )
            .await
        {
            tracing::warn!(%project_id, workflow = spec.workflow, %error, "cannot create iteration task");
        }
        return;
    };
    if !has_work || task.stage.as_ref().map(StageKey::as_str) != Some("waiting") {
        return;
    }
    let Some(actor) = task
        .actors
        .iter()
        .find(|actor| actor.role_key.as_str() == "dispatcher" && actor.active)
    else {
        tracing::warn!(task_id = %task.id, "waiting iteration has no active dispatcher");
        return;
    };
    if let Err(error) = tasks
        .send_operation(
            project_id,
            task.id,
            actor.account_id,
            OperationName::new("waiting:work_arrived"),
            format!("wake:{}", uuid::Uuid::now_v7()),
        )
        .await
    {
        tracing::warn!(task_id = %task.id, %error, "cannot wake waiting iteration");
    }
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

/// Bring existing Arche repositories up to the current structure before any
/// agent starts: rename the legacy `source` ref and commit the interaction
/// skeleton that older repositories only have in their worktree.
async fn migrate_arche_repositories(store: &PostgresStore, root: &Path) -> anyhow::Result<()> {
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

fn arche_branch(workflow: &str, task_id: uuid::Uuid) -> Option<String> {
    match workflow {
        "goal_clarification" => Some(format!("project-document-{task_id}")),
        "requirements_analysis" => Some(format!("requirements/{task_id}")),
        "requirement_design" => Some(format!("requirements/{task_id}")),
        "interaction_design" => Some(format!("interaction/{task_id}")),
        "visual_design" => Some(format!("visual/{task_id}")),
        "architecture_design" => Some(format!("architecture/{task_id}")),
        "detailed_design" => Some(format!("detail/{task_id}")),
        "design" => Some(format!("design/{task_id}")),
        "design_change" => Some(format!("design-change/{task_id}")),
        "design_correction" => Some(format!("design-correction/{task_id}")),
        "design_baseline" => Some(format!("design-baseline/{task_id}")),
        _ => None,
    }
}

/// How often the reconciliation below retries a task it cannot open a merge request for at
/// the loop's own rate (once per second) before it slows down and says so on the task.
const MAX_ARCHIVE_MERGE_REQUEST_ATTEMPTS: u32 = 20;

/// Once the fast retries are used up, how long the reconciliation waits before trying the
/// same task again. The failures it reports need a human to change the repository (create
/// the source branch, push a commit, rebase), so giving up for good would leave the task in
/// `human_review` with no merge request and no path back: the person fixes the branch, and
/// the next back-off tick picks the task up. `agentd` and this process can restart at any
/// time, which would otherwise be the only way to re-arm the count.
const ARCHIVE_MERGE_REQUEST_BACKOFF: Duration = Duration::from_secs(300);

/// One task's attempts at getting its missing merge request created: the count decides when
/// the failure is recorded on the task (once, at the cap), the timestamp provides the
/// back-off above.
#[derive(Default)]
struct MissingMergeRequestAttempts {
    attempts: u32,
    last_attempt: Option<Instant>,
}

/// Every task that changes the Arche repository must have a merge request before
/// a human can approve it. Reviewers normally create it; this reconciliation
/// closes the gap when an LLM reviewer forgets.
///
/// The failures `create_for_task` reports here are validation failures that do not heal on
/// their own (`源分支不存在`, `source branch has no new commit`, `rebase before opening the
/// merge request`, `当前账号不是这个任务的活动 actor`) - exactly the cases this function
/// exists for. It runs once per second, so an unconditional retry hammered the gateway and
/// wrote one `warn` per second per stuck task, and the person waiting on the task saw only
/// "waiting for approval with nothing to approve". Attempts are counted per task, the fast
/// retries stop after `MAX_ARCHIVE_MERGE_REQUEST_ATTEMPTS`, the retries then continue at
/// `ARCHIVE_MERGE_REQUEST_BACKOFF`, and the failure is recorded on the task itself *once* -
/// on the attempt that reaches the cap - so the notice stays the first thing a reader sees
/// instead of one of hundreds of identical copies.
async fn ensure_arche_merge_requests(
    store: &PostgresStore,
    merge_requests: &MergeRequestService,
    tasks: &Arc<dyn TaskUseCases>,
    attempts: &mut std::collections::HashMap<uuid::Uuid, MissingMergeRequestAttempts>,
) {
    let rows = match store.arche_human_review_tasks(REVIEW_SCAN_LIMIT).await {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(%error, "cannot list arche human review tasks");
            return;
        }
    };
    // Only tasks that are still waiting need a count: one that got its merge request (or
    // left `human_review`) starts from zero if it ever comes back.
    let waiting: Vec<uuid::Uuid> = rows.iter().map(|row| row.0).collect();
    attempts.retain(|id, _| waiting.contains(id));
    for (task_id, project_id, workflow, acceptor_id) in rows {
        let Ok(Some(project)) = ProjectRepository::get(store, project_id).await else {
            continue;
        };
        match merge_requests
            .for_task_review(&project, task_id, TaskViewer::system())
            .await
        {
            Ok(Some(_)) => continue,
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(%error, %task_id, "cannot read task merge request");
                continue;
            }
        }
        let Some(source_branch) = arche_branch(&workflow, task_id) else {
            continue;
        };
        // Slow down instead of stopping: the whole point of the notice below is that a
        // person changes the repository, and this is the only path that creates the missing
        // merge request, so it has to keep looking.
        if let Some(previous) = attempts.get(&task_id)
            && previous.attempts >= MAX_ARCHIVE_MERGE_REQUEST_ATTEMPTS
            && previous
                .last_attempt
                .is_some_and(|last| last.elapsed() < ARCHIVE_MERGE_REQUEST_BACKOFF)
        {
            continue;
        }
        let title = format!("Arche repository change: {}", project.name);
        let description = format!("{workflow} 任务的设计空间修改，等待人类审批合入。");
        if let Err(error) = merge_requests
            .create_for_task(
                &project,
                task_id,
                acceptor_id,
                CreateArcheMergeRequest {
                    title,
                    description,
                    source_branch: source_branch.clone(),
                    target_branch: project.arche_branch.clone(),
                },
            )
            .await
        {
            // The count stops at the cap, and the notice below is tied to *reaching* it
            // rather than to every attempt: the slow retries go on for as long as the task
            // stays in `human_review` (that is the point of the back-off), so writing the
            // same comment on each of them grew the task's comment list without bound
            // (one every 300 s, ~288 a day) and buried the first failure - the one that
            // names the branch a person has to fix - under hundreds of copies. Now the
            // notice (and the `error` line) appears exactly once per task, on the attempt
            // that reaches the cap, and a later successful creation re-arms it.
            let (attempt, reached_cap_now) = {
                let state = attempts.entry(task_id).or_default();
                state.last_attempt = Some(Instant::now());
                let before = state.attempts;
                state.attempts = (state.attempts + 1).min(MAX_ARCHIVE_MERGE_REQUEST_ATTEMPTS);
                (state.attempts, before < MAX_ARCHIVE_MERGE_REQUEST_ATTEMPTS)
            };
            if reached_cap_now && attempt >= MAX_ARCHIVE_MERGE_REQUEST_ATTEMPTS {
                tracing::error!(
                    %error,
                    %task_id,
                    workflow,
                    attempt,
                    "cannot create the missing arche merge request; retrying slowly"
                );
                let notice = format!(
                    "无法为这个任务创建设计空间合并请求（已尝试 {attempt} 次，最后一次原因：{error}）。\n\
                     任务停在 `human_review`，但没有可审批的合并请求；请在项目里检查源分支 `{source_branch}` \
                     是否存在、是否包含目标分支 `{target}` 的最新提交。控制面每 {seconds} 秒会再试一次，\
                     修好分支后不需要重启服务，也不需要重新运行审批。",
                    target = project.arche_branch,
                    seconds = ARCHIVE_MERGE_REQUEST_BACKOFF.as_secs(),
                );
                if let Err(comment_error) = tasks
                    .add_comment(
                        project_id,
                        task_id,
                        acceptor_id,
                        notice,
                        TaskViewer::system(),
                    )
                    .await
                {
                    tracing::warn!(
                        %comment_error,
                        %task_id,
                        "cannot record the missing arche merge request on the task"
                    );
                }
            } else if attempt >= MAX_ARCHIVE_MERGE_REQUEST_ATTEMPTS {
                // Already at the cap: the task carries the notice, and a retry every
                // `ARCHIVE_MERGE_REQUEST_BACKOFF` is not news.
                tracing::debug!(
                    %error,
                    %task_id,
                    workflow,
                    attempt,
                    "cannot create missing arche merge request; retrying slowly"
                );
            } else {
                tracing::warn!(
                    %error,
                    %task_id,
                    workflow,
                    attempt,
                    "cannot create missing arche merge request; retrying"
                );
            }
            continue;
        }
        attempts.remove(&task_id);
    }
}

/// How often the automatic design merge is retried before it gives up (and
/// leaves the merge request open for a human).
const MAX_AUTO_MERGE_ATTEMPTS: u32 = 20;

/// Advances task workflows and reconciles durable state into agent
/// activations. Notifications are not persisted; this loop rebuilds missed
/// ones from task state, assignments and Issue comments.
async fn run_task_dispatcher(
    dispatcher: Arc<dyn TaskDispatcher>,
    store: Arc<PostgresStore>,
    merge_requests: Arc<MergeRequestService>,
    tasks: Arc<dyn TaskUseCases>,
) {
    let mut interval = tokio::time::interval(Duration::from_secs(1));
    // Some failures never heal on their own: the source branch moved after the merge
    // request was recorded, the target branch is no longer the expected head, or the
    // approved content changed. The loop retries once per second, so these used to be
    // retried for ever at `debug!` - which this process filters out - and the task
    // stayed in `human_review` with nothing anywhere saying why. Attempts are counted
    // per merge request and reported at `warn` (then once at `error`), so a stuck
    // auto-merge is visible and stops hammering the repository.
    let mut merge_attempts: std::collections::HashMap<uuid::Uuid, u32> =
        std::collections::HashMap::new();
    // Same reason as `merge_attempts`, for the reconciliation above.
    let mut missing_merge_requests: std::collections::HashMap<
        uuid::Uuid,
        MissingMergeRequestAttempts,
    > = std::collections::HashMap::new();
    loop {
        interval.tick().await;
        ensure_arche_merge_requests(
            store.as_ref(),
            merge_requests.as_ref(),
            &tasks,
            &mut missing_merge_requests,
        )
        .await;
        match store.pending_auto_design_merges(REVIEW_SCAN_LIMIT).await {
            Ok(rows) => {
                let pending: Vec<uuid::Uuid> = rows.iter().map(|row| row.1).collect();
                merge_attempts.retain(|id, _| pending.contains(id));
                for (project_id, merge_request_id, owner_id) in rows {
                    let attempts = merge_attempts.entry(merge_request_id).or_insert(0);
                    if *attempts >= MAX_AUTO_MERGE_ATTEMPTS {
                        continue;
                    }
                    *attempts += 1;
                    let attempt = *attempts;
                    let Ok(Some(project)) =
                        ProjectRepository::get(store.as_ref(), project_id).await
                    else {
                        continue;
                    };
                    let mut failed: Option<String> = None;
                    if let Err(error) = merge_requests
                        .approve(&project, merge_request_id, owner_id)
                        .await
                    {
                        failed = Some(format!("approval: {error}"));
                    }
                    if failed.is_none()
                        && let Err(error) = merge_requests
                            .merge(&project, merge_request_id, owner_id)
                            .await
                    {
                        failed = Some(format!("merge: {error}"));
                    }
                    if let Some(reason) = failed {
                        if attempt >= MAX_AUTO_MERGE_ATTEMPTS {
                            tracing::error!(
                                project_id = %project_id,
                                merge_request_id = %merge_request_id,
                                attempt,
                                reason,
                                "auto design merge keeps failing; no longer retrying it"
                            );
                        } else {
                            tracing::warn!(
                                project_id = %project_id,
                                merge_request_id = %merge_request_id,
                                attempt,
                                reason,
                                "auto design merge failed; retrying"
                            );
                        }
                    }
                }
            }
            Err(error) => tracing::warn!(%error, "auto design merge scan failed"),
        }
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
