//! Creating the agents and definitions a project needs.

use super::*;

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
    reconcile_platform_agent_definitions(store.as_ref(), &supervisor, &base_url, &model).await;

    if !has_api_key {
        tracing::warn!(
            "model API key is not set in the Foundry config file; \
             agents are registered but stopped"
        );
        return;
    }
    supervisor.auto_start().await;
}
