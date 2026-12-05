//! Keeping the stored agent definitions in step with the template table.

use super::*;
use foundry_domain::CreateAgentDefinition;

/// Roles that run no LLM node.
///
/// They have to start when the operator has not configured a model key yet,
/// because their graphs are deterministic. Every other role comes from a
/// template that has an LLM node.
pub(crate) const ROLES_WITHOUT_MODEL: &[&str] = &["development_iteration:inspector"];

pub fn role_needs_model(role: &str) -> bool {
    !ROLES_WITHOUT_MODEL.contains(&role)
}

pub(crate) async fn reconcile_platform_agent_definitions(
    store: &PostgresStore,
    supervisor: &Arc<AgentSupervisor>,
    base_url: &str,
    model_name: &str,
) {
    let definitions = match store.list_agent_definitions().await {
        Ok(definitions) => definitions,
        Err(error) => {
            tracing::warn!(error = %error, "cannot list agent definitions for reconciliation");
            return;
        }
    };
    for definition in definitions {
        let Some(template) = templates().iter().find(|template| {
            definition.role == template.role
                && (definition.name == template.name
                    || definition.name.starts_with(&format!("{} ", template.name)))
        }) else {
            // Templates are the only source of agent roles (`create_from_template` and
            // the dispatcher's `agent_create_for_role` both go through them), so a
            // definition whose role no template declares belongs to a removed
            // capability - `project-assessor` went away with the assessment stage. It
            // is not managed by this binary any more: no workflow assigns it a role,
            // `list_ready_tasks` never returns it, yet `auto_start` starts every enabled
            // definition, so each affected project kept a running agentd and capsule
            // that could never get work. Retire the definition (the account and its
            // history stay) and stop the process.
            if definition.enabled {
                tracing::info!(
                    agent_id = %definition.id,
                    role = %definition.role,
                    "disabling an agent definition whose role has no platform template"
                );
                if let Err(error) = store
                    .set_agent_definition_enabled(definition.id, false)
                    .await
                {
                    tracing::warn!(
                        agent_id = %definition.id,
                        %error,
                        "cannot disable an agent definition without a template"
                    );
                } else {
                    let _ = supervisor.stop(definition.id).await;
                }
            }
            continue;
        };
        let tools_match = definition
            .tools
            .iter()
            .map(String::as_str)
            .eq(template.tools.iter().copied());
        let skills_match = definition
            .skills
            .iter()
            .map(String::as_str)
            .eq(template.skills.iter().copied());
        let shell_match = definition.shell == template.shell;
        if definition.system_prompt == template.system_prompt
            && tools_match
            && skills_match
            && shell_match
        {
            continue;
        }
        let command = CreateAgentDefinition {
            name: definition.name.clone(),
            account_handle: definition.account_handle.clone(),
            role: definition.role.clone(),
            project_id: definition.project_id,
            model_base_url: base_url.to_string(),
            model_name: model_name.to_string(),
            api_key_env: definition.api_key_env.clone(),
            system_prompt: template.system_prompt.to_string(),
            tools: template.tools.iter().map(|tool| tool.to_string()).collect(),
            shell: template.shell,
            skills: template
                .skills
                .iter()
                .map(|skill| skill.to_string())
                .collect(),
            enabled: definition.enabled,
        };
        match store.update_agent_definition(definition.id, &command).await {
            Ok(()) => {
                tracing::info!(
                    agent = %definition.name,
                    role = %definition.role,
                    "reconciled platform agent definition from template"
                );
                if definition.enabled
                    && let Err(error) = supervisor.restart(definition.id).await
                {
                    tracing::warn!(
                        agent = %definition.name,
                        error = %error,
                        "cannot restart agent after definition reconciliation"
                    );
                }
            }
            Err(error) => tracing::warn!(
                agent = %definition.name,
                error = %error,
                "cannot reconcile platform agent definition"
            ),
        }
    }
}
