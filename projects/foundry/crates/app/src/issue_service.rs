use crate::commands::{
    CommentIssue, ConvertIssueToTask, CreateIssue, DisposeIssue, TransitionIssue,
};
use crate::error::ServiceError;
use crate::ports::{
    Action, ActionContext, EventSink, IssueFilter, IssueRepository, IssueTaskDispatch,
    IssueTaskRequest, PolicyEngine, Resource,
};
use foundry_domain::{
    Actor, DomainEvent, DomainEventKind, Issue, IssueConclusion, IssueConversion, IssueKind,
    IssueStatus, IssueTriage, TransitionEvidence,
};
use std::sync::Arc;
use uuid::Uuid;

/// Issue use cases.
///
/// Issues live in problem space. Creating, discussing and classifying them is
/// cheap; deciding not to act, closing, or confirming a fix is a human
/// disposition unless policy says otherwise.
pub struct IssueService<R, E, P> {
    repository: Arc<R>,
    events: Arc<E>,
    policy: Arc<P>,
    /// Creates the task an issue is converted into. Optional so the issue
    /// module keeps working where no workflow-task module is wired.
    task_dispatch: Option<Arc<dyn IssueTaskDispatch>>,
}

impl<R, E, P> IssueService<R, E, P>
where
    R: IssueRepository,
    E: EventSink,
    P: PolicyEngine,
{
    pub fn new(repository: Arc<R>, events: Arc<E>, policy: Arc<P>) -> Self {
        Self {
            repository,
            events,
            policy,
            task_dispatch: None,
        }
    }

    /// Wires the workflow-task module so disposed issues can become tasks.
    pub fn with_task_dispatch(mut self, task_dispatch: Arc<dyn IssueTaskDispatch>) -> Self {
        self.task_dispatch = Some(task_dispatch);
        self
    }

    pub async fn create(&self, actor: Actor, command: CreateIssue) -> Result<Issue, ServiceError> {
        self.policy.check(&ActionContext {
            actor: actor.clone(),
            action: Action::CreateIssue,
            resource: Resource::Issues,
        })?;

        let mut issue = Issue::new(
            command.project_id,
            command.title,
            command.description,
            command.kind,
            command.source,
            actor.clone(),
        )
        .map_err(|error| ServiceError::Validation(error.to_string()))?;
        issue.severity = command.severity;
        issue.area = command.area;
        issue.labels = command.labels;
        issue.environment = command.environment;
        issue.affected_versions = command.affected_versions;
        issue.reproduction = command.reproduction;
        issue.expected = command.expected;
        issue.actual = command.actual;
        if issue.kind == IssueKind::Bug && issue.severity.is_none() {
            return Err(ServiceError::Validation(
                "bug issues require a severity at intake".to_string(),
            ));
        }
        issue
            .validate()
            .map_err(|error| ServiceError::Validation(error.to_string()))?;
        if let Some(pool) = command.pool {
            issue
                .transition_to(
                    IssueStatus::Pooled,
                    &actor,
                    TransitionEvidence {
                        resolution: None,
                        duplicate_of: None,
                        pool: Some(pool),
                    },
                )
                .map_err(|error| ServiceError::Validation(error.to_string()))?;
        }

        self.repository.insert(&issue).await?;
        self.emit(DomainEventKind::IssueCreated, &issue, actor)
            .await?;
        Ok(issue)
    }

    /// Reads are project-scoped. An issue from another project is reported as
    /// not found so project isolation does not leak existence.
    pub async fn get(&self, project_id: Uuid, id: Uuid) -> Result<Issue, ServiceError> {
        let issue = self
            .repository
            .get(id)
            .await?
            .ok_or_else(|| ServiceError::not_found("issue", id))?;
        if issue.project_id != project_id {
            return Err(ServiceError::not_found("issue", id));
        }
        Ok(issue)
    }

    pub async fn list(
        &self,
        project_id: Uuid,
        filter: IssueFilter,
    ) -> Result<Vec<Issue>, ServiceError> {
        Ok(self.repository.list(project_id, filter).await?)
    }

    pub async fn comment(&self, command: CommentIssue) -> Result<Issue, ServiceError> {
        let mut issue = self.get(command.project_id, command.id).await?;
        check_version(&issue, command.expected_version)?;

        let actor = command.actor;
        self.policy.check(&ActionContext {
            actor: actor.clone(),
            action: Action::CommentIssue,
            resource: Resource::Issue(command.id),
        })?;

        let previous_version = issue.version;
        issue
            .comment(actor.clone(), command.body, command.internal)
            .map_err(|error| ServiceError::Validation(error.to_string()))?;

        self.repository.save(&issue, previous_version).await?;
        self.emit(DomainEventKind::IssueCommented, &issue, actor)
            .await?;
        Ok(issue)
    }

    pub async fn set_triage(
        &self,
        actor: Actor,
        project_id: Uuid,
        id: Uuid,
        triage: IssueTriage,
    ) -> Result<Issue, ServiceError> {
        triage
            .validate()
            .map_err(|error| ServiceError::Validation(error.to_string()))?;
        let mut issue = self.get(project_id, id).await?;
        self.policy.check(&ActionContext {
            actor: actor.clone(),
            action: Action::TriageIssue,
            resource: Resource::Issue(id),
        })?;
        let previous_version = issue.version;
        issue.triage = Some(triage);
        issue.version = issue.version.saturating_add(1);
        issue.updated_at = time::OffsetDateTime::now_utc();
        self.repository.save(&issue, previous_version).await?;
        self.emit(DomainEventKind::IssueUpdated, &issue, actor)
            .await?;
        Ok(issue)
    }

    /// Writes or replaces the disposition conclusion of an open issue.
    ///
    /// A duplicate conclusion must point at another open issue of the same
    /// project; every other conclusion must leave the duplicate target empty.
    pub async fn dispose(&self, command: DisposeIssue) -> Result<Issue, ServiceError> {
        let mut issue = self.get(command.project_id, command.id).await?;
        check_version(&issue, command.expected_version)?;

        let actor = command.actor;
        self.policy.check(&ActionContext {
            actor: actor.clone(),
            action: Action::DispositionIssue,
            resource: Resource::Issue(command.id),
        })?;

        if command.conclusion == IssueConclusion::Duplicate {
            let target_id = command.duplicate_of.ok_or_else(|| {
                ServiceError::Validation(
                    "duplicate_of is required for the duplicate conclusion".to_string(),
                )
            })?;
            if target_id == issue.id {
                return Err(ServiceError::Validation(
                    "an issue cannot be a duplicate of itself".to_string(),
                ));
            }
            let target = self.get(command.project_id, target_id).await?;
            if target.status != IssueStatus::Open {
                return Err(ServiceError::Validation(
                    "duplicate_of must point at an open issue of this project".to_string(),
                ));
            }
        } else if command.duplicate_of.is_some() {
            return Err(ServiceError::Validation(
                "duplicate_of is only allowed for the duplicate conclusion".to_string(),
            ));
        }

        let previous_version = issue.version;
        issue
            .record_conclusion(command.conclusion, command.reason, command.duplicate_of)
            .map_err(|error| ServiceError::Validation(error.to_string()))?;
        self.repository.save(&issue, previous_version).await?;
        self.emit(DomainEventKind::IssueUpdated, &issue, actor)
            .await?;
        Ok(issue)
    }

    /// Turns a disposed issue into a task and records the task id on the issue.
    ///
    /// The task is created first: an orphan task is recoverable, an issue
    /// pointing at a task that was never created is not.
    pub async fn convert_to_task(
        &self,
        command: ConvertIssueToTask,
    ) -> Result<Issue, ServiceError> {
        let mut issue = self.get(command.project_id, command.id).await?;
        check_version(&issue, command.expected_version)?;

        let actor = command.actor;
        self.policy.check(&ActionContext {
            actor: actor.clone(),
            action: Action::ConvertIssue,
            resource: Resource::Issue(command.id),
        })?;

        if issue.conclusion != Some(IssueConclusion::ToTask) {
            return Err(ServiceError::Validation(
                "the issue must be disposed with the to_task conclusion before it becomes a task"
                    .to_string(),
            ));
        }
        if issue.conversion.is_some() {
            return Err(ServiceError::Validation(
                "the issue has already been converted".to_string(),
            ));
        }
        let dispatch = self
            .task_dispatch
            .as_ref()
            .ok_or_else(|| ServiceError::Internal("task dispatch is not configured".to_string()))?;
        let workflow = command.workflow.trim().to_string();
        if workflow.is_empty() {
            return Err(ServiceError::Validation(
                "a workflow is required to convert an issue into a task".to_string(),
            ));
        }
        let task_id = dispatch
            .create_task_for_issue(
                command.project_id,
                IssueTaskRequest {
                    actor_account_id: command.actor_account_id,
                    parent_task_id: command.parent_task_id,
                    workflow,
                    title: issue.title.clone(),
                    description: issue.description.clone(),
                    issue_id: issue.id,
                },
            )
            .await?;

        let previous_version = issue.version;
        issue
            .record_conversion(IssueConversion::Task { task_id })
            .map_err(|error| ServiceError::Validation(error.to_string()))?;
        self.repository.save(&issue, previous_version).await?;
        self.emit(DomainEventKind::IssueUpdated, &issue, actor)
            .await?;
        Ok(issue)
    }

    pub async fn transition(&self, command: TransitionIssue) -> Result<Issue, ServiceError> {
        let mut issue = self.get(command.project_id, command.id).await?;
        let from = issue.status;
        check_version(&issue, command.expected_version)?;

        let actor = command.actor;
        self.policy.check(&ActionContext {
            actor: actor.clone(),
            action: Action::TransitionIssue {
                from,
                to: command.to,
            },
            resource: Resource::Issue(command.id),
        })?;

        let previous_version = issue.version;
        issue
            .transition_to(
                command.to,
                &actor,
                TransitionEvidence {
                    resolution: command.resolution,
                    duplicate_of: command.duplicate_of,
                    pool: command.pool,
                },
            )
            .map_err(|error| ServiceError::InvalidTransition(error.to_string()))?;

        self.repository.save(&issue, previous_version).await?;
        self.emit(DomainEventKind::IssueTransitioned, &issue, actor)
            .await?;
        Ok(issue)
    }

    async fn emit(
        &self,
        kind: DomainEventKind,
        issue: &Issue,
        actor: Actor,
    ) -> Result<(), ServiceError> {
        let payload = serde_json::to_value(issue)
            .map_err(|error| ServiceError::Internal(error.to_string()))?;
        let event = DomainEvent::new(kind, issue.id, actor, payload);
        self.events.publish(&[event]).await?;
        Ok(())
    }
}

fn check_version(issue: &Issue, expected: Option<u32>) -> Result<(), ServiceError> {
    if let Some(expected) = expected
        && expected != issue.version
    {
        return Err(ServiceError::Conflict {
            expected,
            actual: issue.version,
        });
    }
    Ok(())
}

/// Object-safe facade used by HTTP, MCP and the CLI.
#[async_trait::async_trait]
pub trait IssueUseCases: Send + Sync {
    async fn create(&self, actor: Actor, command: CreateIssue) -> Result<Issue, ServiceError>;
    async fn get(&self, project_id: Uuid, id: Uuid) -> Result<Issue, ServiceError>;
    async fn list(&self, project_id: Uuid, filter: IssueFilter)
    -> Result<Vec<Issue>, ServiceError>;
    async fn comment(&self, command: CommentIssue) -> Result<Issue, ServiceError>;
    async fn set_triage(
        &self,
        actor: Actor,
        project_id: Uuid,
        id: Uuid,
        triage: IssueTriage,
    ) -> Result<Issue, ServiceError>;
    async fn dispose(&self, command: DisposeIssue) -> Result<Issue, ServiceError>;
    async fn convert_to_task(&self, command: ConvertIssueToTask) -> Result<Issue, ServiceError>;
    async fn transition(&self, command: TransitionIssue) -> Result<Issue, ServiceError>;
}

#[async_trait::async_trait]
impl<R, E, P> IssueUseCases for IssueService<R, E, P>
where
    R: IssueRepository,
    E: EventSink,
    P: PolicyEngine,
{
    async fn create(&self, actor: Actor, command: CreateIssue) -> Result<Issue, ServiceError> {
        IssueService::create(self, actor, command).await
    }

    async fn get(&self, project_id: Uuid, id: Uuid) -> Result<Issue, ServiceError> {
        IssueService::get(self, project_id, id).await
    }

    async fn list(
        &self,
        project_id: Uuid,
        filter: IssueFilter,
    ) -> Result<Vec<Issue>, ServiceError> {
        IssueService::list(self, project_id, filter).await
    }

    async fn comment(&self, command: CommentIssue) -> Result<Issue, ServiceError> {
        IssueService::comment(self, command).await
    }

    async fn set_triage(
        &self,
        actor: Actor,
        project_id: Uuid,
        id: Uuid,
        triage: IssueTriage,
    ) -> Result<Issue, ServiceError> {
        IssueService::set_triage(self, actor, project_id, id, triage).await
    }

    async fn dispose(&self, command: DisposeIssue) -> Result<Issue, ServiceError> {
        IssueService::dispose(self, command).await
    }

    async fn convert_to_task(&self, command: ConvertIssueToTask) -> Result<Issue, ServiceError> {
        IssueService::convert_to_task(self, command).await
    }

    async fn transition(&self, command: TransitionIssue) -> Result<Issue, ServiceError> {
        IssueService::transition(self, command).await
    }
}
