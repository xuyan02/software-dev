//! Admin service for managed agents.
//!
//! Agents are code-defined and project-owned. The Task Dispatcher uses this surface to list
//! agents/templates and to create/assign agents for unassigned task roles.
//! Human users do not configure agents.

use crate::platform_agents;
use crate::supervisor::AgentSupervisor;
use foundry_adapter_postgres::PostgresStore;
use foundry_app::{
    AccountRepository, AgentAdminUseCases, ServiceError, TaskRepository, WorkflowCatalog,
    hash_password, new_session_token,
};
use foundry_domain::{
    Account, AccountKind, AccountRole, AccountStatus, Actor, AgentDefinition, AgentOverview,
    AgentTemplateView, AssignAgentToTask, CreateAgentDefinition, CreateAgentFromTemplate,
    ReadyTaskView, RoleKind, WorkflowVersionRef,
};
use std::sync::Arc;
use uuid::Uuid;

/// Random suffix for a generated agent handle.
///
/// UUID v7 starts with a millisecond timestamp, so its leading bytes repeat for
/// tens of seconds. Use the random tail instead; otherwise every agent created
/// in the same time window collides on `accounts.handle`.
fn agent_handle_suffix() -> String {
    let suffix = Uuid::now_v7().simple().to_string();
    suffix[suffix.len() - 8..].to_string()
}

pub struct PostgresAgentAdmin {
    store: Arc<PostgresStore>,
    supervisor: Arc<AgentSupervisor>,
    workflows: Arc<dyn WorkflowCatalog>,
    model_base_url: String,
    model_name: String,
}

impl PostgresAgentAdmin {
    pub fn new(
        store: Arc<PostgresStore>,
        supervisor: Arc<AgentSupervisor>,
        workflows: Arc<dyn WorkflowCatalog>,
        model_base_url: String,
        model_name: String,
    ) -> Self {
        Self {
            store,
            supervisor,
            workflows,
            model_base_url,
            model_name,
        }
    }

    async fn require_admin(&self, actor: &Actor) -> Result<Account, ServiceError> {
        let account = AccountRepository::get_by_handle(self.store.as_ref(), actor.id())
            .await?
            .ok_or_else(|| ServiceError::Unauthorized("unknown account".to_string()))?;
        if account.status != AccountStatus::Active || account.role != AccountRole::Admin {
            return Err(ServiceError::Forbidden(
                "agent management requires an active administrator".to_string(),
            ));
        }
        Ok(account)
    }

    /// A human platform administrator.
    ///
    /// `require_admin` answers "does this actor hold the admin role", and every managed agent
    /// account does: it is created with `AccountRole::Admin` so it can call this surface at
    /// all. That made the role check alone a check that any agent passed, so an agent of one
    /// project could read another project's agents and create agents in it. The platform-wide
    /// answers (`project_id` omitted) are for people, so they ask for this instead.
    fn is_human_admin(account: &Account) -> bool {
        account.kind == AccountKind::Human && account.role == AccountRole::Admin
    }

    /// The project a write or a project-scoped read is allowed to touch.
    ///
    /// A human administrator may act on any project. An agent may act only inside the project
    /// that owns it (the definition created for it carries `project_id`); anything else is
    /// another project's agents and tasks.
    async fn require_project_scope(
        &self,
        account: &Account,
        project_id: Uuid,
    ) -> Result<(), ServiceError> {
        if Self::is_human_admin(account) {
            return Ok(());
        }
        let owned = self
            .store
            .list_project_agent_definitions(project_id)
            .await?
            .iter()
            .any(|definition| definition.account_id == account.id);
        if owned {
            return Ok(());
        }
        Err(ServiceError::Forbidden(format!(
            "{} may only manage agents of its own project",
            account.handle
        )))
    }

    /// Refuse a platform-wide question asked by an agent.
    ///
    /// `agents`/`overview`/`ready_tasks` answer for a project when `project_id` is given and
    /// for the whole installation otherwise; the second form is an administrator's view.
    fn require_project_or_admin(
        account: &Account,
        project_id: Option<Uuid>,
    ) -> Result<(), ServiceError> {
        if project_id.is_some() || Self::is_human_admin(account) {
            return Ok(());
        }
        Err(ServiceError::Forbidden(
            "listing every project's agents requires a project or a human administrator"
                .to_string(),
        ))
    }

    /// Validate a `workflow:role` key against the task's workflow and the
    /// workflow's role kind.
    async fn validate_task_role(
        &self,
        task_id: Uuid,
        role: &str,
    ) -> Result<(Uuid, String, String), ServiceError> {
        let task = TaskRepository::get(self.store.as_ref(), task_id)
            .await?
            .ok_or_else(|| ServiceError::not_found("task", task_id))?;
        let (workflow_id, role_name) = role
            .split_once(':')
            .ok_or_else(|| ServiceError::Validation("role must be workflow:role".to_string()))?;
        if workflow_id != task.workflow.as_str() {
            return Err(ServiceError::Validation(format!(
                "task {task_id} uses workflow {}, not {workflow_id}",
                task.workflow.as_str()
            )));
        }
        let definition = self
            .workflows
            .pinned(&WorkflowVersionRef {
                workflow_id: task.workflow.clone(),
                version: task.workflow_version,
            })
            .await?
            .ok_or_else(|| {
                ServiceError::NotFoundNamed {
                    kind: "workflow",
                    id: format!("{}@{}", task.workflow, task.workflow_version),
                }
            })?;
        match definition
            .roles()
            .iter()
            .find(|spec| spec.name == role_name)
            .map(|spec| spec.kind)
        {
            Some(RoleKind::Agent) => {}
            Some(RoleKind::Human) => {
                return Err(ServiceError::Validation(format!(
                    "role {role_name} in {workflow_id} is not an agent role"
                )));
            }
            None => {
                return Err(ServiceError::Validation(format!(
                    "workflow {workflow_id} does not declare role {role_name}"
                )));
            }
        }
        Ok((
            task.project_id,
            workflow_id.to_string(),
            role_name.to_string(),
        ))
    }
}

#[async_trait::async_trait]
impl AgentAdminUseCases for PostgresAgentAdmin {
    async fn overview(
        &self,
        actor: Actor,
        project_id: Option<Uuid>,
    ) -> Result<AgentOverview, ServiceError> {
        let account = self.require_admin(&actor).await?;
        Self::require_project_or_admin(&account, project_id)?;
        if let Some(project_id) = project_id {
            self.require_project_scope(&account, project_id).await?;
        }
        let definitions = self.store.list_agent_definitions().await?;
        let Some(project_id) = project_id else {
            return Ok(AgentOverview {
                definitions,
                bindings: self.store.list_agent_bindings().await?,
                processes: self.store.list_agent_processes().await?,
            });
        };
        // Every agent belongs to exactly one project.
        let definitions: Vec<_> = definitions
            .into_iter()
            .filter(|definition| definition.project_id == project_id)
            .collect();
        let definition_ids: std::collections::HashSet<_> =
            definitions.iter().map(|definition| definition.id).collect();
        Ok(AgentOverview {
            definitions,
            bindings: self
                .store
                .list_agent_bindings()
                .await?
                .into_iter()
                .filter(|binding| binding.project_id == project_id)
                .collect(),
            processes: self
                .store
                .list_agent_processes()
                .await?
                .into_iter()
                .filter(|process| definition_ids.contains(&process.agent_definition_id))
                .collect(),
        })
    }

    async fn definition(&self, actor: Actor, id: Uuid) -> Result<AgentDefinition, ServiceError> {
        let account = AccountRepository::get_by_handle(self.store.as_ref(), actor.id())
            .await?
            .ok_or_else(|| ServiceError::Unauthorized("unknown account".to_string()))?;
        if account.status != AccountStatus::Active {
            return Err(ServiceError::Forbidden(
                "agent definition requires an active account".to_string(),
            ));
        }
        let definition = self
            .store
            .agent_definition(id)
            .await?
            .ok_or_else(|| ServiceError::not_found("agent", id))?;
        if definition.account_id == account.id || Self::is_human_admin(&account) {
            return Ok(definition);
        }
        Err(ServiceError::Forbidden(
            "an agent may only read its own definition".to_string(),
        ))
    }

    async fn agents(
        &self,
        actor: Actor,
        project_id: Option<Uuid>,
    ) -> Result<Vec<AgentDefinition>, ServiceError> {
        let account = self.require_admin(&actor).await?;
        Self::require_project_or_admin(&account, project_id)?;
        match project_id {
            Some(project_id) => {
                self.require_project_scope(&account, project_id).await?;
                Ok(self
                    .store
                    .list_project_agent_definitions(project_id)
                    .await?)
            }
            None => Ok(self.store.list_agent_definitions().await?),
        }
    }

    async fn ready_tasks(
        &self,
        actor: Actor,
        project_id: Option<Uuid>,
    ) -> Result<Vec<ReadyTaskView>, ServiceError> {
        let account = self.require_admin(&actor).await?;
        Self::require_project_or_admin(&account, project_id)?;
        if let Some(project_id) = project_id {
            self.require_project_scope(&account, project_id).await?;
        }
        Ok(self.store.list_ready_tasks(project_id).await?)
    }

    async fn templates(
        &self,
        actor: Actor,
        role: Option<String>,
    ) -> Result<Vec<AgentTemplateView>, ServiceError> {
        self.require_admin(&actor).await?;
        Ok(platform_agents::templates()
            .iter()
            .filter(|template| role.as_deref().is_none_or(|role| template.role == role))
            .map(|template| AgentTemplateView {
                id: template.id.to_string(),
                name: template.name.to_string(),
                role: template.role.to_string(),
                description: template.description.to_string(),
            })
            .collect())
    }

    async fn create_from_template(
        &self,
        actor: Actor,
        command: CreateAgentFromTemplate,
    ) -> Result<AgentDefinition, ServiceError> {
        let account = self.require_admin(&actor).await?;
        let (project_id, workflow_id, role_name) = self
            .validate_task_role(command.task_id, &command.role)
            .await?;
        self.require_project_scope(&account, project_id).await?;
        let template = platform_agents::template_for_role(&command.template_id, &command.role)
            .ok_or_else(|| {
                ServiceError::Validation(format!(
                    "unknown agent template {} for {}",
                    command.template_id, command.role
                ))
            })?;
        if template.role != command.role {
            return Err(ServiceError::Validation(format!(
                "template {} fills {}, not {}",
                template.id, template.role, command.role
            )));
        }
        let short = agent_handle_suffix();
        let handle = format!("agent-{short}");
        let password = new_session_token();
        let hash = hash_password(&password)?;
        let account = Account::new(
            handle.clone(),
            template.name.to_string(),
            AccountKind::Agent,
            AccountRole::Member,
            None,
            Some(hash),
        )
        .map_err(|error| ServiceError::Validation(error.to_string()))?;

        let name = format!("{} {short}", template.name);
        // The account, its project membership and its definition are written in one
        // transaction (and the "this project already has one for the role" check runs inside
        // it): an account whose definition failed to insert is a login nobody can use, and
        // the check-then-insert used to let two Dispatchers create two agents for one role.
        let definition = self
            .store
            .create_project_agent(
                &account,
                project_id,
                &CreateAgentDefinition {
                    name: name.clone(),
                    account_handle: handle,
                    role: command.role.clone(),
                    project_id,
                    model_base_url: self.model_base_url.clone(),
                    model_name: self.model_name.clone(),
                    api_key_env: "OPENAI_API_KEY".to_string(),
                    system_prompt: template.system_prompt.to_string(),
                    tools: template.tools.iter().map(|tool| tool.to_string()).collect(),
                    shell: template.shell,
                    skills: template
                        .skills
                        .iter()
                        .map(|skill| skill.to_string())
                        .collect(),
                    enabled: true,
                },
                &name,
            )
            .await?;
        if let Err(error) = self.supervisor.start(definition.id).await {
            tracing::warn!(
                agent = %definition.name,
                workflow = %workflow_id,
                role = %role_name,
                error = %error,
                "could not start the agent for this role"
            );
        }
        Ok(definition)
    }

    async fn assign_task(
        &self,
        actor: Actor,
        command: AssignAgentToTask,
    ) -> Result<(), ServiceError> {
        let account = self.require_admin(&actor).await?;
        let (project_id, _workflow_id, _role_name) = self
            .validate_task_role(command.task_id, &command.role)
            .await?;
        self.require_project_scope(&account, project_id).await?;
        let definition = self
            .store
            .agent_definition(command.agent_definition_id)
            .await?
            .ok_or_else(|| ServiceError::not_found("agent", command.agent_definition_id))?;
        if !definition.enabled {
            return Err(ServiceError::Validation(format!(
                "agent {} is disabled",
                definition.name
            )));
        }
        if definition.role != command.role {
            return Err(ServiceError::Validation(format!(
                "agent {} fills {}, not {}",
                definition.name, definition.role, command.role
            )));
        }
        if definition.project_id != project_id {
            return Err(ServiceError::Validation(format!(
                "agent {} belongs to another project",
                definition.name
            )));
        }
        self.store
            .ensure_project_member(project_id, definition.account_id)
            .await?;
        self.store
            .assign_task(command.task_id, &command.role, definition.id)
            .await
            .map_err(|error| match error {
                // "agent is already assigned to another active task" is a
                // normal busy condition, not an internal failure. The
                // dispatcher should pick another agent instead of seeing 500.
                foundry_app::RepoError::Invalid(message) => ServiceError::Validation(message),
                other => ServiceError::Repository(other),
            })?;
        if let Err(error) = self.supervisor.start(definition.id).await {
            tracing::warn!(
                agent = %definition.name,
                error = %error,
                "assigned agent but could not start it"
            );
        }
        Ok(())
    }

    async fn start(&self, actor: Actor, id: Uuid) -> Result<(), ServiceError> {
        self.require_admin(&actor).await?;
        self.supervisor
            .start(id)
            .await
            .map_err(ServiceError::Validation)
    }

    async fn stop(&self, actor: Actor, id: Uuid) -> Result<(), ServiceError> {
        self.require_admin(&actor).await?;
        self.supervisor
            .stop(id)
            .await
            .map_err(ServiceError::Validation)
    }

    async fn restart(&self, actor: Actor, id: Uuid) -> Result<(), ServiceError> {
        self.require_admin(&actor).await?;
        self.supervisor
            .restart(id)
            .await
            .map_err(ServiceError::Validation)
    }
}

#[cfg(test)]
mod tests {
    use super::{PostgresAgentAdmin, agent_handle_suffix};
    use foundry_app::ServiceError;
    use foundry_domain::{Account, AccountKind, AccountRole};
    use uuid::Uuid;

    fn account(kind: AccountKind, role: AccountRole) -> Account {
        Account::new("actor", "Actor", kind, role, None, Some("hash".to_string())).unwrap()
    }

    #[test]
    fn only_a_human_administrator_may_ask_platform_wide_questions() {
        let human_admin = account(AccountKind::Human, AccountRole::Admin);
        let agent_admin = account(AccountKind::Agent, AccountRole::Admin);
        let human_member = account(AccountKind::Human, AccountRole::Member);

        assert!(PostgresAgentAdmin::is_human_admin(&human_admin));
        // A managed agent is stored as an administrator so it can reach this surface at all,
        // which is exactly why the role alone cannot decide the platform-wide answers.
        assert!(!PostgresAgentAdmin::is_human_admin(&agent_admin));
        assert!(!PostgresAgentAdmin::is_human_admin(&human_member));

        assert!(PostgresAgentAdmin::require_project_or_admin(&human_admin, None).is_ok());
        assert!(PostgresAgentAdmin::require_project_or_admin(&human_member, None).is_err());
        assert!(matches!(
            PostgresAgentAdmin::require_project_or_admin(&agent_admin, None),
            Err(ServiceError::Forbidden(_))
        ));
        // With a project named, the project scope decides instead.
        assert!(
            PostgresAgentAdmin::require_project_or_admin(&agent_admin, Some(Uuid::now_v7()))
                .is_ok()
        );
    }

    #[test]
    fn agent_handle_suffix_is_random_in_the_same_time_window() {
        let suffix = agent_handle_suffix();
        assert_eq!(suffix.len(), 8);
        assert!(
            suffix
                .chars()
                .all(|character| character.is_ascii_hexdigit())
        );

        let next = agent_handle_suffix();
        assert_ne!(suffix, next);
    }
}
