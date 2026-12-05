//! Creating the agents and definitions a project needs.

use super::*;

use self::prompts::DISPATCH_SYSTEM_PROMPT;
use self::reconcile::reconcile_platform_agent_definitions;

pub async fn ensure_project_agents(
    store: Arc<PostgresStore>,
    supervisor: Arc<AgentSupervisor>,
    base_url: Option<String>,
    model: Option<String>,
    has_api_key: bool,
) {
    loop {
        match AccountRepository::list(store.as_ref(), AccountFilter::default()).await {
            Ok(accounts) if !accounts.is_empty() => break,
            Ok(_) => {}
            Err(error) => {
                tracing::warn!(error = %error, "cannot list accounts for platform agents")
            }
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }

    let base_url = base_url.unwrap_or_else(|| "http://127.0.0.1:11434/v1".to_string());
    let model = model.unwrap_or_else(|| "qwen2.5-coder".to_string());
    match ProjectRepository::list(store.as_ref(), ProjectFilter::default()).await {
        Ok(projects) => {
            for project in projects {
                if let Err(error) = ensure_project_dispatcher(
                    store.as_ref(),
                    &supervisor,
                    project.id,
                    &base_url,
                    &model,
                )
                .await
                {
                    tracing::warn!(
                        project = %project.name,
                        %error,
                        "cannot provision project Task Dispatcher"
                    );
                }
            }
        }
        Err(error) => {
            tracing::warn!(error = %error, "cannot list projects for Task Dispatcher provisioning")
        }
    }

    reconcile_platform_agent_definitions(store.as_ref(), &supervisor, &base_url, &model).await;

    if !has_api_key {
        tracing::warn!(
            "model API key is not set in the Foundry config file; \
             Task Dispatchers are registered but stopped"
        );
        return;
    }
    supervisor.auto_start().await;
}

pub async fn ensure_project_dispatcher(
    store: &PostgresStore,
    supervisor: &Arc<AgentSupervisor>,
    project_id: Uuid,
    base_url: &str,
    model_name: &str,
) -> Result<(), String> {
    let existing = store
        .list_project_agent_definitions(project_id)
        .await
        .map_err(|error| error.to_string())?
        .into_iter()
        .find(|definition| definition.role == DISPATCHER_ROLE);
    if let Some(definition) = existing {
        let command = dispatcher_command(
            project_id,
            definition.name.clone(),
            definition.account_handle.clone(),
            base_url,
            model_name,
        );
        store
            .update_agent_definition(definition.id, &command)
            .await
            .map_err(|error| error.to_string())?;
        if let Err(error) = supervisor.start(definition.id).await {
            tracing::warn!(agent = %definition.name, %error, "cannot start project Task Dispatcher");
        }
        return Ok(());
    }

    let suffix = Uuid::now_v7().simple().to_string();
    let name = format!("Task Dispatcher {}", &suffix[suffix.len() - 8..]);
    let account = ensure_agent_account(store, &name).await?;
    let command = dispatcher_command(
        project_id,
        name.clone(),
        account.handle.clone(),
        base_url,
        model_name,
    );
    let definition = store
        .insert_agent_definition(&command, account.id, &name)
        .await
        .map_err(|error| error.to_string())?;
    tracing::info!(
        agent = %definition.name,
        project_id = %project_id,
        "registered project Task Dispatcher"
    );
    if let Err(error) = supervisor.start(definition.id).await {
        tracing::warn!(agent = %definition.name, %error, "cannot start project Task Dispatcher");
    }
    Ok(())
}

/// The role of the per-project Task Dispatcher. It is not a platform template: this
/// binary creates the definition, so it must be skipped by template reconciliation.
pub(crate) const DISPATCHER_ROLE: &str = "dispatcher";

fn dispatcher_command(
    project_id: Uuid,
    name: String,
    account_handle: String,
    base_url: &str,
    model_name: &str,
) -> CreateAgentDefinition {
    CreateAgentDefinition {
        name,
        account_handle,
        role: DISPATCHER_ROLE.to_string(),
        project_id,
        model_base_url: base_url.to_string(),
        model_name: model_name.to_string(),
        api_key_env: "OPENAI_API_KEY".to_string(),
        system_prompt: DISPATCH_SYSTEM_PROMPT.to_string(),
        tools: vec![
            "tasks_ready_list".to_string(),
            "task_get".to_string(),
            "task_allowed_operations".to_string(),
            "task_operation".to_string(),
            "task_start".to_string(),
            "task_comment".to_string(),
            "task_history".to_string(),
            "task_add_link".to_string(),
            "task_remove_link".to_string(),
            "task_assign_agent".to_string(),
            "task_links_list".to_string(),
            "agents_list".to_string(),
            "agent_templates_list".to_string(),
            "agent_create_for_role".to_string(),
        ],
        shell: false,
        skills: Vec::new(),
        enabled: true,
    }
}

async fn ensure_agent_account(
    store: &PostgresStore,
    display_name: &str,
) -> Result<Account, String> {
    let suffix = Uuid::now_v7().simple().to_string();
    let handle = format!("pm-agent-{}", &suffix[suffix.len() - 8..]);
    let password = new_session_token();
    let hash = hash_password(&password).map_err(|error| error.to_string())?;
    let account = Account::new(
        handle,
        display_name,
        AccountKind::Agent,
        AccountRole::Admin,
        None,
        Some(hash),
    )
    .map_err(|error| error.to_string())?;
    AccountRepository::insert(store, &account, &[])
        .await
        .map_err(|error| error.to_string())?;
    Ok(account)
}
