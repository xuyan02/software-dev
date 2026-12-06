use crate::commands::{
    AddProjectMember, AddProjectMemberByHandle, CreateProject, RemoveProjectMember,
    SetMemberIdentity, SetProjectMemberRole, UpdateProject,
};
use crate::error::ServiceError;
use crate::ports::{
    AccountRepository, ArcheProvisioner, EventSink, GitProvisioner, ProjectFilter,
    ProjectRepository,
};
use crate::task::TaskDispatcher;
use crate::workflow::{WorkflowCatalog, WorkflowLookup};
use foundry_domain::{
    Account, AccountKind, AccountStatus, Actor, DEFAULT_BRANCH, DomainEvent, DomainEventKind,
    Project, ProjectRole, ProjectStatus, TaskDAO, WorkflowOption,
};
use serde::Serialize;
use serde_json::json;
use std::sync::Arc;
use uuid::Uuid;

/// How many projects one `list_visible` answer may carry.
///
/// A project list is a page in the console and a lookup for the session's project, not an
/// export: the cap keeps one request's work tied to the page instead of the installation's
/// history.
pub const PROJECT_LIST_LIMIT: usize = 500;

#[derive(Debug, Clone, Serialize)]
pub struct ProjectMemberView {
    pub account_id: Uuid,
    pub handle: String,
    pub display_name: String,
    pub kind: foundry_domain::AccountKind,
    pub status: AccountStatus,
    pub role: ProjectRole,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProjectDetail {
    pub project: Project,
    pub members: Vec<ProjectMemberView>,
}

pub struct ProjectService<P, A, E> {
    projects: Arc<P>,
    accounts: Arc<A>,
    events: Arc<E>,
    workflows: Arc<dyn WorkflowCatalog>,
    tasks: Arc<dyn TaskDispatcher>,
    arche_repos: Arc<dyn ArcheProvisioner>,
    git_repos: Option<Arc<dyn GitProvisioner>>,
}

impl<P, A, E> ProjectService<P, A, E>
where
    P: ProjectRepository,
    A: AccountRepository,
    E: EventSink,
{
    pub fn new(
        projects: Arc<P>,
        accounts: Arc<A>,
        events: Arc<E>,
        workflows: Arc<dyn WorkflowCatalog>,
        tasks: Arc<dyn TaskDispatcher>,
        arche_repos: Arc<dyn ArcheProvisioner>,
    ) -> Self {
        Self {
            projects,
            accounts,
            events,
            workflows,
            tasks,
            arche_repos,
            git_repos: None,
        }
    }

    /// Provision the project's Fornax-hosted Git repository on creation.
    pub fn with_git_provisioner(mut self, git_repos: Arc<dyn GitProvisioner>) -> Self {
        self.git_repos = Some(git_repos);
        self
    }

    pub async fn create(
        &self,
        actor: Actor,
        command: CreateProject,
    ) -> Result<Project, ServiceError> {
        let account = self.require_account(&actor).await?;
        if account.kind != AccountKind::Human {
            return Err(ServiceError::Unauthorized(
                "only human accounts may create projects".to_string(),
            ));
        }
        if command.root_workflow_id.as_str().trim().is_empty() {
            return Err(ServiceError::Validation(
                "root_workflow_id is required".to_string(),
            ));
        }
        // The root task does not go through `create_task` (the project and its root are
        // inserted together, `insert_with_root`), so the rules that keep a task from
        // pinning a workflow nobody may run had no writer here: the workflow listing
        // filters the dropdown, and `POST /projects` - or the web form - answered an
        // unknown id with 404 instead of naming the candidates.
        //
        // RFC 0005 §6/§8 keeps two kinds of candidates: published platform workflows and
        // published account workflows of the creator. Checking `ENABLED_ROOT_WORKFLOWS`
        // here rejected the second kind outright (the account workflow editor exports no
        // root tasks of its own) and answered an unknown id before the lookup, so the
        // rules are applied after the workflow is resolved: a workflow that does not
        // resolve is a validation error naming the candidates, an unpublished one is the
        // documented 409. A published workflow - platform or the creator's own - may root
        // a project (RFC 0005 §6/§8).
        let reference = match self
            .workflows
            .latest_visible(Some(account.id), &command.root_workflow_id)
            .await?
        {
            WorkflowLookup::Published(reference) => reference,
            WorkflowLookup::Unpublished(id) => {
                return Err(ServiceError::Unpublished(id.to_string()));
            }
            WorkflowLookup::NotFound => {
                return Err(ServiceError::Validation(format!(
                    "workflow {} cannot start a project; use a published platform workflow \
                     ({}) or one of your own published workflows",
                    command.root_workflow_id.as_str(),
                    foundry_domain::ENABLED_ROOT_WORKFLOWS.join(", ")
                )));
            }
        };

        let upstream = command.git_repository.trim().to_string();
        if upstream.is_empty() && self.git_repos.is_none() {
            return Err(ServiceError::Validation(
                "git_repository is required".to_string(),
            ));
        }
        let mut project = Project::new(
            command.name,
            command.description,
            upstream.clone(),
            account.id,
        )
        .map_err(|error| ServiceError::Validation(error.to_string()))?;
        project.git_branch = command
            .git_branch
            .as_deref()
            .map(str::trim)
            .filter(|branch| !branch.is_empty())
            .unwrap_or(DEFAULT_BRANCH)
            .to_owned();
        project.git_upstream = upstream;

        if let Some(git_repos) = &self.git_repos {
            let url = git_repos
                .create_repository(project.id, &project.git_upstream, &project.git_branch)
                .await
                .map_err(ServiceError::Internal)?;
            if url.trim().is_empty() {
                let _ = git_repos.remove_repository(project.id).await;
                return Err(ServiceError::Internal(
                    "Git repository provisioner returned an empty address".to_string(),
                ));
            }
            project.git_repository = url;
        }
        project
            .validate()
            .map_err(|error| ServiceError::Validation(error.to_string()))?;

        let arche_url = self
            .arche_repos
            .create_arche(
                &project.id.to_string(),
                &project.arche_branch,
                &project.git_repository,
            )
            .await
            .map_err(ServiceError::Internal)?;
        if arche_url.trim().is_empty() {
            // The repositories exist now but the project will not, so remove
            // them while their names are still known.
            let _ = self.arche_repos.delete_arche(&project.id.to_string()).await;
            if let Some(git_repos) = &self.git_repos {
                let _ = git_repos.remove_repository(project.id).await;
            }
            return Err(ServiceError::Internal(
                "Arche repository provisioner returned an empty address".to_string(),
            ));
        }
        project.arche_url = arche_url;
        let now = time::OffsetDateTime::now_utc();
        let mut root = TaskDAO::new(
            project.id,
            None,
            reference.workflow_id.clone(),
            reference.version,
            project.name.clone(),
            now,
        );
        project.root_task_id = Some(root.id);
        root.state = foundry_domain::TaskState::Pending;

        let payload = serde_json::to_value(&project)
            .map_err(|error| ServiceError::Internal(error.to_string()))?;
        let events = [
            DomainEvent::new(
                DomainEventKind::ProjectCreated,
                project.id,
                account.actor(),
                payload,
            ),
            DomainEvent::new(
                DomainEventKind::TaskCreated,
                root.id,
                Actor::System,
                json!({
                    "workflow": root.workflow,
                    "workflow_version": root.workflow_version,
                    "title": root.title,
                    "parent_id": null,
                    "dependencies": [],
                }),
            ),
        ];
        if let Err(error) = self
            .projects
            .insert_with_root(&project, &root, &events)
            .await
        {
            // The Arche repository was created before the project row, and its
            // name is this project id: without a row nothing can ever find it
            // again (a retry gets a new id), so undo the provisioning here.
            if let Err(cleanup) = self.arche_repos.delete_arche(&project.id.to_string()).await {
                tracing::warn!(
                    project_id = %project.id,
                    error = %cleanup,
                    "project creation failed and the Arche repository could not be removed"
                );
            }
            return Err(error.into());
        }

        // The project and root Task are committed. Initialization is best
        // effort: the event is durable, so the dispatcher retries it without
        // turning a committed creation into an error.
        if let Err(error) = self.tasks.process(root.id, None).await {
            tracing::warn!(
                task_id = %root.id,
                error = %error,
                "project created but root task initialization failed"
            );
        }
        Ok(project)
    }

    pub async fn root_workflow_candidates(
        &self,
        actor: Actor,
    ) -> Result<Vec<WorkflowOption>, ServiceError> {
        let account = self.require_account(&actor).await?;
        Ok(self.workflows.root_candidates(account.id).await?)
    }

    pub async fn update(
        &self,
        actor: Actor,
        command: UpdateProject,
    ) -> Result<Project, ServiceError> {
        let (account, mut project) = self.require_owner(&actor, command.id).await?;
        let previous_version = project.version;

        // Reactivation happens before edits so an archived project can be
        // restored and renamed in one request. Archiving happens after edits so
        // the edits themselves are still evaluated against an active project.
        if command.status == Some(ProjectStatus::Active) {
            project
                .activate()
                .map_err(|error| ServiceError::Validation(error.to_string()))?;
        }
        if command.name.is_some() || command.description.is_some() || command.git_branch.is_some() {
            project
                .update(command.name, command.description, command.git_branch)
                .map_err(|error| ServiceError::Validation(error.to_string()))?;
        }
        if let Some(skip_human_review) = command.skip_human_review {
            project
                .set_skip_human_review(skip_human_review)
                .map_err(|error| ServiceError::Validation(error.to_string()))?;
        }
        if let Some(development_concurrency) = command.development_concurrency {
            project
                .set_development_concurrency(development_concurrency)
                .map_err(|error| ServiceError::Validation(error.to_string()))?;
        }
        if let Some(test_capsule) = command.test_capsule {
            project
                .set_test_capsule(test_capsule)
                .map_err(|error| ServiceError::Validation(error.to_string()))?;
        }
        if command.arche_url.is_some() || command.git_repository.is_some() {
            project
                .set_repositories(command.arche_url, command.git_repository)
                .map_err(|error| ServiceError::Validation(error.to_string()))?;
        }
        if command.status == Some(ProjectStatus::Archived) {
            project
                .archive()
                .map_err(|error| ServiceError::Validation(error.to_string()))?;
        }

        self.projects.save(&project, previous_version).await?;
        self.emit(DomainEventKind::ProjectUpdated, &project, account.actor())
            .await?;
        Ok(project)
    }

    pub async fn get(&self, actor: Actor, id: Uuid) -> Result<Project, ServiceError> {
        let account = self.require_account(&actor).await?;
        let project = self
            .projects
            .get(id)
            .await?
            .ok_or_else(|| ServiceError::not_found("project", id))?;
        if !account.is_admin() && project.member(account.id).is_none() {
            return Err(ServiceError::Forbidden(
                "you are not a member of this project".to_string(),
            ));
        }
        Ok(project)
    }

    pub async fn delete(&self, actor: Actor, id: Uuid) -> Result<(), ServiceError> {
        let (account, project) = self.require_owner(&actor, id).await?;
        self.projects.delete(project.id, project.version).await?;
        tracing::info!(
            project_id = %project.id,
            actor = %account.handle,
            "project deleted"
        );
        Ok(())
    }

    pub async fn list_visible(&self, actor: Actor) -> Result<Vec<Project>, ServiceError> {
        let account = self.require_account(&actor).await?;
        // The membership condition is part of the query: `list` used to read every project
        // and every member row and then `retain` on membership, so a member's project list
        // cost the whole table. The answer is the same; the rows read are not. A platform
        // administrator still sees every project, so the condition is left out for them.
        let mut projects = self
            .projects
            .list(ProjectFilter {
                member: (!account.is_admin()).then_some(account.id),
                limit: Some(PROJECT_LIST_LIMIT),
                ..Default::default()
            })
            .await?;
        projects.sort_by_key(|project| project.created_at);
        Ok(projects)
    }

    pub async fn detail(&self, actor: Actor, id: Uuid) -> Result<ProjectDetail, ServiceError> {
        let project = self.get(actor, id).await?;
        let ids: Vec<Uuid> = project
            .members
            .iter()
            .map(|member| member.account_id)
            .collect();
        let accounts = self.accounts.get_many(&ids).await?;
        let mut members: Vec<ProjectMemberView> = project
            .members
            .iter()
            .filter_map(|member| {
                accounts
                    .iter()
                    .find(|account| account.id == member.account_id)
                    .map(|account| member_view(account, member.role))
            })
            .collect();
        members.sort_by(|a, b| b.role.cmp(&a.role).then_with(|| a.handle.cmp(&b.handle)));
        Ok(ProjectDetail { project, members })
    }

    pub async fn add_member(
        &self,
        actor: Actor,
        command: AddProjectMember,
    ) -> Result<Project, ServiceError> {
        self.add_member_by_id(actor, command.project_id, command.account_id, command.role)
            .await
    }

    pub async fn add_member_by_handle(
        &self,
        actor: Actor,
        command: AddProjectMemberByHandle,
    ) -> Result<Project, ServiceError> {
        let (account, _) = self.require_owner(&actor, command.project_id).await?;
        let target = self
            .accounts
            .get_by_handle(&command.handle)
            .await?
            .ok_or_else(|| {
                ServiceError::Validation(format!("account {} does not exist", command.handle))
            })?;
        self.add_member_by_id(actor, command.project_id, target.id, command.role)
            .await
            .map_err(|error| match error {
                ServiceError::Unauthorized(_) => {
                    ServiceError::Unauthorized(format!("account {} is not active", account.handle))
                }
                other => other,
            })
    }

    async fn add_member_by_id(
        &self,
        actor: Actor,
        project_id: Uuid,
        account_id: Uuid,
        role: ProjectRole,
    ) -> Result<Project, ServiceError> {
        let (account, mut project) = self.require_owner(&actor, project_id).await?;
        let target = self
            .accounts
            .get(account_id)
            .await?
            .ok_or_else(|| ServiceError::not_found("account", account_id))?;
        if target.status != AccountStatus::Active {
            return Err(ServiceError::Validation(
                "cannot add a suspended account".to_string(),
            ));
        }
        let previous_version = project.version;
        project
            .add_member(account_id, role)
            .map_err(|error| ServiceError::Validation(error.to_string()))?;
        self.projects.save(&project, previous_version).await?;
        self.emit(
            DomainEventKind::ProjectMemberChanged,
            &project,
            account.actor(),
        )
        .await?;
        Ok(project)
    }

    pub async fn set_member_role(
        &self,
        actor: Actor,
        command: SetProjectMemberRole,
    ) -> Result<Project, ServiceError> {
        let (account, mut project) = self.require_owner(&actor, command.project_id).await?;
        let previous_version = project.version;
        project
            .set_member_role(command.account_id, command.role)
            .map_err(|error| ServiceError::Validation(error.to_string()))?;
        self.projects.save(&project, previous_version).await?;
        self.emit(
            DomainEventKind::ProjectMemberChanged,
            &project,
            account.actor(),
        )
        .await?;
        Ok(project)
    }

    pub async fn set_member_identity(
        &self,
        actor: Actor,
        command: SetMemberIdentity,
    ) -> Result<Project, ServiceError> {
        let (account, mut project) = self.require_owner(&actor, command.project_id).await?;
        if project.creator_id() != Some(account.id) {
            return Err(ServiceError::Unauthorized(
                "only the project creator can change their identities".to_string(),
            ));
        }
        if command.identity.trim().is_empty() {
            return Err(ServiceError::Validation("identity is required".to_string()));
        }
        let previous_version = project.version;
        project
            .set_member_identity(account.id, &command.identity, command.enabled)
            .map_err(|error| ServiceError::Validation(error.to_string()))?;
        self.projects.save(&project, previous_version).await?;
        self.emit(
            DomainEventKind::ProjectMemberChanged,
            &project,
            account.actor(),
        )
        .await?;
        Ok(project)
    }

    pub async fn remove_member(
        &self,
        actor: Actor,
        command: RemoveProjectMember,
    ) -> Result<Project, ServiceError> {
        let (account, mut project) = self.require_owner(&actor, command.project_id).await?;
        let previous_version = project.version;
        project
            .remove_member(command.account_id)
            .map_err(|error| ServiceError::Validation(error.to_string()))?;
        self.projects.save(&project, previous_version).await?;
        self.emit(
            DomainEventKind::ProjectMemberChanged,
            &project,
            account.actor(),
        )
        .await?;
        Ok(project)
    }

    async fn require_account(&self, actor: &Actor) -> Result<Account, ServiceError> {
        let account = self
            .accounts
            .get_by_handle(actor.id())
            .await?
            .ok_or_else(|| ServiceError::Unauthorized("unknown account".to_string()))?;
        if account.status != AccountStatus::Active {
            return Err(ServiceError::Unauthorized(
                "account is suspended".to_string(),
            ));
        }
        Ok(account)
    }

    async fn require_owner(
        &self,
        actor: &Actor,
        project_id: Uuid,
    ) -> Result<(Account, Project), ServiceError> {
        let account = self.require_account(actor).await?;
        let project = self
            .projects
            .get(project_id)
            .await?
            .ok_or_else(|| ServiceError::not_found("project", project_id))?;
        if !account.is_admin() && project.role_of(account.id) != Some(ProjectRole::Owner) {
            return Err(ServiceError::Forbidden(
                "project owner role required".to_string(),
            ));
        }
        Ok((account, project))
    }

    async fn emit(
        &self,
        kind: DomainEventKind,
        project: &Project,
        actor: Actor,
    ) -> Result<(), ServiceError> {
        let payload = serde_json::to_value(project)
            .map_err(|error| ServiceError::Internal(error.to_string()))?;
        self.events
            .publish(&[DomainEvent::new(kind, project.id, actor, payload)])
            .await?;
        Ok(())
    }
}

fn member_view(account: &Account, role: ProjectRole) -> ProjectMemberView {
    ProjectMemberView {
        account_id: account.id,
        handle: account.handle.clone(),
        display_name: account.display_name.clone(),
        kind: account.kind,
        status: account.status,
        role,
    }
}

#[async_trait::async_trait]
pub trait ProjectUseCases: Send + Sync {
    async fn create(&self, actor: Actor, command: CreateProject) -> Result<Project, ServiceError>;
    async fn update(&self, actor: Actor, command: UpdateProject) -> Result<Project, ServiceError>;
    async fn delete(&self, actor: Actor, id: Uuid) -> Result<(), ServiceError>;
    async fn get(&self, actor: Actor, id: Uuid) -> Result<Project, ServiceError>;
    async fn list_visible(&self, actor: Actor) -> Result<Vec<Project>, ServiceError>;
    async fn root_workflow_candidates(
        &self,
        actor: Actor,
    ) -> Result<Vec<WorkflowOption>, ServiceError>;
    async fn detail(&self, actor: Actor, id: Uuid) -> Result<ProjectDetail, ServiceError>;
    async fn add_member(
        &self,
        actor: Actor,
        command: AddProjectMember,
    ) -> Result<Project, ServiceError>;
    async fn add_member_by_handle(
        &self,
        actor: Actor,
        command: AddProjectMemberByHandle,
    ) -> Result<Project, ServiceError>;
    async fn set_member_role(
        &self,
        actor: Actor,
        command: SetProjectMemberRole,
    ) -> Result<Project, ServiceError>;
    async fn set_member_identity(
        &self,
        actor: Actor,
        command: SetMemberIdentity,
    ) -> Result<Project, ServiceError>;
    async fn remove_member(
        &self,
        actor: Actor,
        command: RemoveProjectMember,
    ) -> Result<Project, ServiceError>;
}

#[async_trait::async_trait]
impl<P, A, E> ProjectUseCases for ProjectService<P, A, E>
where
    P: ProjectRepository,
    A: AccountRepository,
    E: EventSink,
{
    async fn create(&self, actor: Actor, command: CreateProject) -> Result<Project, ServiceError> {
        ProjectService::create(self, actor, command).await
    }

    async fn update(&self, actor: Actor, command: UpdateProject) -> Result<Project, ServiceError> {
        ProjectService::update(self, actor, command).await
    }

    async fn delete(&self, actor: Actor, id: Uuid) -> Result<(), ServiceError> {
        ProjectService::delete(self, actor, id).await
    }

    async fn get(&self, actor: Actor, id: Uuid) -> Result<Project, ServiceError> {
        ProjectService::get(self, actor, id).await
    }

    async fn list_visible(&self, actor: Actor) -> Result<Vec<Project>, ServiceError> {
        ProjectService::list_visible(self, actor).await
    }

    async fn root_workflow_candidates(
        &self,
        actor: Actor,
    ) -> Result<Vec<WorkflowOption>, ServiceError> {
        ProjectService::root_workflow_candidates(self, actor).await
    }

    async fn detail(&self, actor: Actor, id: Uuid) -> Result<ProjectDetail, ServiceError> {
        ProjectService::detail(self, actor, id).await
    }

    async fn add_member(
        &self,
        actor: Actor,
        command: AddProjectMember,
    ) -> Result<Project, ServiceError> {
        ProjectService::add_member(self, actor, command).await
    }

    async fn add_member_by_handle(
        &self,
        actor: Actor,
        command: AddProjectMemberByHandle,
    ) -> Result<Project, ServiceError> {
        ProjectService::add_member_by_handle(self, actor, command).await
    }

    async fn set_member_role(
        &self,
        actor: Actor,
        command: SetProjectMemberRole,
    ) -> Result<Project, ServiceError> {
        ProjectService::set_member_role(self, actor, command).await
    }

    async fn set_member_identity(
        &self,
        actor: Actor,
        command: SetMemberIdentity,
    ) -> Result<Project, ServiceError> {
        ProjectService::set_member_identity(self, actor, command).await
    }

    async fn remove_member(
        &self,
        actor: Actor,
        command: RemoveProjectMember,
    ) -> Result<Project, ServiceError> {
        ProjectService::remove_member(self, actor, command).await
    }
}
