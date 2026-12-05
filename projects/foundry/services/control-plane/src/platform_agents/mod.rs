//! Platform-owned agents and templates.
//!
//! Agents are not user-configurable. Each project owns one Task Dispatcher and
//! the agents created from platform templates. The dispatcher assigns task roles
//! inside its own project; if no suitable agent exists, it creates one from a
//! template.

use crate::supervisor::AgentSupervisor;
use foundry_adapter_postgres::PostgresStore;
use foundry_app::{
    AccountFilter, AccountRepository, ProjectFilter, ProjectRepository, hash_password,
    new_session_token,
};
use foundry_domain::{Account, AccountKind, AccountRole, CreateAgentDefinition};
use std::sync::Arc;
use std::time::Duration;

mod prompts;
mod templates;

pub use templates::{template, templates};

use self::prompts::*;
use uuid::Uuid;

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
const ROLES_WITHOUT_MODEL: &[&str] = &[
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

/// Whether an agent started for `role` needs a model API key.
pub fn role_needs_model(role: &str) -> bool {
    !ROLES_WITHOUT_MODEL.contains(&role)
}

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

/// Ensure the project has one dispatcher definition and keep it aligned with
/// the code-owned prompt and tool list.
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
const DISPATCHER_ROLE: &str = "dispatcher";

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

/// Keep agents created from platform templates in sync with the code-owned
/// template. Agent definitions are otherwise frozen at creation time, so a
/// prompt or tool-list fix would never reach an existing agent. A running
/// agentd loads its definition once at startup, so changed agents are
/// restarted to pick up the new prompt, tools and skills.
async fn reconcile_platform_agent_definitions(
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
    AccountRepository::insert(store, &account)
        .await
        .map_err(|error| error.to_string())?;
    Ok(account)
}

#[cfg(test)]
mod tests {
    use super::templates::TEMPLATES;
    use super::*;
    use foundry_domain::{RoleKind, TaskWorkflow};

    #[test]
    fn every_agent_role_has_a_platform_template() {
        let roles = TEMPLATES
            .iter()
            .map(|template| template.role)
            .collect::<std::collections::HashSet<_>>();
        let mut missing = Vec::new();
        for workflow in foundry_domain::builtin_workflows() {
            if foundry_domain::is_disabled_workflow(workflow.id()) {
                continue;
            }
            for role in workflow.roles() {
                if role.kind != RoleKind::Agent {
                    continue;
                }
                let key = format!("{}:{}", workflow.id(), role.name);
                if !roles.contains(key.as_str()) {
                    missing.push(key);
                }
            }
        }
        missing.sort();
        assert!(missing.is_empty(), "missing agent templates: {missing:?}");
    }

    #[test]
    fn a_role_that_starts_without_a_model_is_a_declared_role() {
        // `role_needs_model` answers a question about a role that exists. A name left here
        // after its template went away is not harmless: it keeps saying "this capability
        // still runs", and it was exactly how eight removed workflow roles stayed in the
        // supervisor's copy of this list. The dispatcher is the only role without a
        // template - `ensure_project_dispatcher` creates it.
        let declared = TEMPLATES
            .iter()
            .map(|template| template.role)
            .collect::<std::collections::HashSet<_>>();
        for role in ROLES_WITHOUT_MODEL {
            assert!(
                *role == DISPATCHER_ROLE || declared.contains(role),
                "{role} starts without a model but no template declares it"
            );
        }
    }

    #[test]
    fn a_role_with_a_model_stage_needs_a_model_key() {
        // The complement: the roles whose workflow has an LLM stage must not be in the list,
        // or an unconfigured deployment would start them and every model call would fail.
        for role in [
            "code_develop:developer",
            "goal_clarification:clarifier",
            "triage:triage",
            "design:designer",
        ] {
            assert!(role_needs_model(role), "{role} needs a model");
        }
        assert!(!role_needs_model("code_develop:tester"));
        assert!(!role_needs_model(DISPATCHER_ROLE));
    }

    #[test]
    fn design_style_reviewers_load_the_style_skill() {
        for id in [
            "code-summary-style-reviewer",
            "design-consistency-style-reviewer",
        ] {
            let template = template(id).unwrap_or_else(|| panic!("missing template {id}"));
            assert!(
                template.skills.contains(&"style-review"),
                "{id} must load style-review"
            );
            assert!(
                !template.skills.contains(&"design-writing"),
                "{id} must not load the content writing guide"
            );
        }
    }

    #[test]
    fn every_declared_skill_is_a_code_owned_skill() {
        // `agent_definitions.skills` holds IDs, and `compose_system_prompt` fails the run
        // for an ID the code-owned catalog does not know ("a configured skill must never be
        // silently dropped"). Nothing checked the IDs when they were written or reconciled,
        // so a renamed prompt file made every agent that carries it fail on its first run,
        // while the stored definition looked fine. The catalog is the only source of IDs.
        for template in TEMPLATES {
            for id in template.skills {
                assert!(
                    foundry_agent_runtime::skill(id).is_some(),
                    "{} declares unknown skill {id}",
                    template.id
                );
            }
        }
    }

    #[test]
    fn a_template_that_does_not_ask_for_the_shell_does_not_declare_it() {
        // agentd registers the shell tools only for a definition whose `shell` is true, and
        // `reconcile_platform_agent_definitions` writes this list back into
        // `agent_definitions.tools` on every start: a `"shell"` entry under `shell: false`
        // is dropped by the process while the stored definition keeps advertising the
        // capability to everything that reads it (the agents page, `agents_list`).
        for template in TEMPLATES {
            if template.shell {
                continue;
            }
            assert!(
                !template.tools.contains(&"shell"),
                "{} is shell: false but declares the shell tool",
                template.id
            );
        }
    }

    #[test]
    fn writer_template_loads_the_writing_guide() {
        let writer = template("project-document-writer").expect("writer template");
        assert_eq!(writer.role, WRITER_ROLE);
        assert!(writer.tools.contains(&"shell"));
        assert!(!writer.tools.contains(&"document"));
        assert!(writer.skills.contains(&"arche"));
        assert!(writer.skills.contains(&"project-document-writing-guide"));
        assert!(writer.skills.contains(&"project-document-writing"));
    }

    #[test]
    fn clarifier_template_only_asks() {
        let clarifier = template("clarifier").expect("clarifier template");
        assert!(clarifier.tools.contains(&"issue_comment"));
        assert!(!clarifier.skills.contains(&"project-document-writing-guide"));
    }

    #[test]
    fn style_reviewer_loads_the_style_review_skill() {
        let reviewer = template("brief-style-reviewer").expect("style reviewer template");
        assert!(reviewer.tools.contains(&"shell"));
        assert!(!reviewer.tools.contains(&"document"));
        assert!(reviewer.skills.contains(&"arche"));
        assert!(reviewer.skills.contains(&"style-review"));
    }

    #[test]
    fn requirements_reviewer_templates_use_graph_prompts() {
        for id in [
            "requirements-definition-reviewer",
            "requirements-content-reviewer",
            "style-reviewer",
        ] {
            let reviewer = template(id).expect("requirements reviewer template");
            assert!(!reviewer.tools.contains(&"document"), "{id}");
            assert!(reviewer.skills.is_empty(), "{id}");
            assert!(reviewer.system_prompt.is_empty(), "{id}");
        }
    }

    #[test]
    fn requirements_mr_creator_has_its_tools() {
        let creator = template("requirements-mr-creator").expect("requirements MR creator");
        assert!(!creator.shell);
        assert!(creator.tools.contains(&"merge_request"));
        assert!(creator.tools.contains(&"task_operation"));
    }

    #[test]
    fn requirements_analyst_has_no_attached_skills() {
        let analyst = template("requirements-analyst").expect("requirements analyst template");
        assert!(analyst.skills.is_empty());
        assert!(!analyst.tools.contains(&"document"));
        assert!(analyst.system_prompt.contains("arche help requirement"));
        assert!(analyst.system_prompt.contains("arche help requirement-xxx"));
        assert!(
            analyst
                .system_prompt
                .contains("arche comment list --subtree --open")
        );
        assert!(analyst.system_prompt.contains("不需要提交"));
        assert!(!analyst.system_prompt.contains("锚点"));
        assert!(!analyst.system_prompt.contains("不使用 document 工具"));
    }

    #[test]
    fn requirements_reviewers_load_the_review_skill() {
        for id in ["requirements-reviewer", "feasibility-reviewer"] {
            let reviewer = template(id).expect("requirements reviewer template");
            assert!(
                reviewer.skills.contains(&"requirements-arche-review"),
                "{id} should load the review skill"
            );
            assert!(!reviewer.tools.contains(&"document"));
            assert!(
                reviewer
                    .system_prompt
                    .contains("全部对象读完后才开始写评论"),
                "{id} should require reading every object before commenting"
            );
        }
    }

    #[test]
    fn content_reviewer_loads_the_content_review_skill() {
        let reviewer = template("brief-content-reviewer").expect("content reviewer template");
        assert!(reviewer.tools.contains(&"shell"));
        assert!(reviewer.tools.contains(&"merge_request"));
        assert!(!reviewer.tools.contains(&"document"));
        assert!(reviewer.skills.contains(&"arche"));
        assert!(reviewer.skills.contains(&"project-document-writing-guide"));
        assert!(reviewer.skills.contains(&"project-document-content-review"));
    }

    #[test]
    fn development_and_test_templates_load_their_skills() {
        for (id, role, skill) in [
            ("implementer", "iteration:implementer", "development-record"),
            (
                "development-reviewer",
                "iteration:reviewer",
                "development-review",
            ),
            ("test-executor", "test_execution:executor", "test-execution"),
        ] {
            let template = template(id).expect("development/test template");
            assert_eq!(template.role, role);
            assert!(!template.tools.contains(&"document"));
            assert!(template.skills.contains(&skill));
        }

        let implementer = template("implementer").expect("implementer template");
        assert!(implementer.shell);
        assert!(implementer.tools.contains(&"shell"));
        let reviewer = template("development-reviewer").expect("development reviewer");
        assert!(reviewer.shell);
        assert!(reviewer.tools.contains(&"shell"));
        let executor = template("test-executor").expect("test executor");
        assert!(executor.shell);
        assert!(executor.tools.contains(&"shell"));
        assert!(executor.tools.contains(&"artifact_start"));
        assert!(executor.tools.contains(&"artifact_status"));
        assert!(executor.tools.contains(&"browser"));
        assert!(!executor.tools.contains(&"document"));
    }
}
