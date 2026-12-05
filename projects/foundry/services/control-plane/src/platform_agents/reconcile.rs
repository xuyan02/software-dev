//! Keeping the stored agent definitions in step with the template table.

use super::*;

use self::provision::DISPATCHER_ROLE;

/// Roles that run no LLM node: deterministic stages and the per-project Task Dispatcher.
///
/// They have to start when the operator has not configured a model key yet, otherwise a
/// new project cannot reach assessment and open the human clarification Issue.
///
/// The list lives next to [`TEMPLATES`] because a role exists here only as a template -
/// the dispatcher is the one role this binary creates itself (`ensure_project_dispatcher`).
/// A name no template declares belongs to a capability that was removed: on start,
/// `reconcile_platform_agent_definitions` disables such a definition, so it can never need
/// a model. Keeping the list in the supervisor let it name eight roles that no template
/// had declared any more, and nothing failed when a role was renamed.
pub(crate) const ROLES_WITHOUT_MODEL: &[&str] = &[
    DISPATCHER_ROLE,
    "code_develop:merge_request_creator",
    "code_develop:tester",
    "code_develop:merger",
    "code_develop:finalizer",
    "integration_test:finalizer",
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
    "requirement_design:finalizer",
    "requirement_design:merge_request_creator",
    "release:release_manager",
    "release:verifier",
    "release:deployer",
    "release:observer",
];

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
        // The per-project Task Dispatcher is created by this binary (`dispatcher_command`)
        // and has no template on purpose. Reading "no template" as "the capability is
        // gone" disabled every project's dispatcher on each start - and `start` refuses a
        // disabled definition - so no task was ever assigned or started again.
        if definition.role == DISPATCHER_ROLE {
            continue;
        }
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
