//! Project-scoped triggers. A trigger creates a Task either on a schedule or
//! when a user runs it manually.

use async_trait::async_trait;
use foundry_domain::{
    AccountStatus, Actor, ProjectRole, Trigger, TriggerRun, TriggerRunReason, TriggerSchedule,
};
use serde_json::{Value, json};
use std::sync::Arc;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{
    AccountRepository, NewTask, ProjectRepository, RepoError, ServiceError, TaskUseCases,
    TaskViewer,
};

/// How long a continuous trigger waits before polling again after a run that
/// found no work. Productive runs re-arm immediately, so a busy pool keeps
/// running back-to-back while an idle project only checks once per hour.
const CONTINUOUS_IDLE_BACKOFF_MINUTES: i64 = 60;
/// How long a scheduled trigger that failed waits before it is due again.
const FAILED_RUN_BACKOFF_MINUTES: i64 = 15;

/// Workflows that a trigger may start. Triggers are intentionally limited to
/// known inspection/quality tasks.
pub const SCHEDULABLE_WORKFLOWS: &[&str] = &[
    "style_inspection",
    "logic_inspection",
    "cohesion_inspection",
    "consistency_inspection",
    "design_inspection",
    "design_consistency_maintenance",
    "daily_check",
];

#[derive(Debug, Clone)]
pub struct CreateTrigger {
    pub project_id: Uuid,
    pub name: String,
    pub description: String,
    pub workflow_id: String,
    pub input: Value,
    pub schedule: String,
    pub title_template: String,
    pub description_template: String,
    pub created_by_id: Uuid,
}

#[derive(Debug, Clone)]
pub struct UpdateTrigger {
    pub project_id: Uuid,
    pub id: Uuid,
    pub name: Option<String>,
    pub description: Option<String>,
    pub input: Option<Value>,
    pub schedule: Option<String>,
    pub title_template: Option<String>,
    pub description_template: Option<String>,
    pub enabled: Option<bool>,
}

#[async_trait]
pub trait TriggerRepository: Send + Sync {
    async fn insert(&self, trigger: &Trigger) -> Result<(), RepoError>;
    async fn save(&self, trigger: &Trigger, expected_version: u32) -> Result<(), RepoError>;
    async fn get(&self, project_id: Uuid, id: Uuid) -> Result<Option<Trigger>, RepoError>;
    async fn list(&self, project_id: Uuid) -> Result<Vec<Trigger>, RepoError>;
    async fn delete(
        &self,
        project_id: Uuid,
        id: Uuid,
        expected_version: u32,
    ) -> Result<(), RepoError>;
    async fn list_due(&self, now: OffsetDateTime) -> Result<Vec<Trigger>, RepoError>;
    async fn insert_run(&self, run: &TriggerRun) -> Result<(), RepoError>;
    async fn runs(&self, project_id: Uuid, trigger_id: Uuid) -> Result<Vec<TriggerRun>, RepoError>;
    /// The newest run of a trigger, or `None` when it never ran.
    ///
    /// Separate from [`TriggerRepository::runs`] because the callers that ask "did the last
    /// round finish productive work" (`continuous_run_is_idle`) must not read the whole
    /// history: `trigger_runs` is append-only and a continuous trigger re-arms the moment its
    /// run ends, so `runs` grows with uptime and reading it once per 30 s sweep made the scan
    /// cost proportional to the trigger's age.
    async fn latest_run(
        &self,
        project_id: Uuid,
        trigger_id: Uuid,
    ) -> Result<Option<TriggerRun>, RepoError>;
    async fn has_active_run(&self, trigger_id: Uuid) -> Result<bool, RepoError>;
}

#[async_trait]
pub trait TriggerUseCases: Send + Sync {
    async fn list(&self, actor: Actor, project_id: Uuid) -> Result<Vec<Trigger>, ServiceError>;
    async fn get(
        &self,
        actor: Actor,
        project_id: Uuid,
        id: Uuid,
    ) -> Result<Option<Trigger>, ServiceError>;
    async fn create(&self, actor: Actor, command: CreateTrigger) -> Result<Trigger, ServiceError>;
    async fn update(&self, actor: Actor, command: UpdateTrigger) -> Result<Trigger, ServiceError>;
    async fn delete(&self, actor: Actor, project_id: Uuid, id: Uuid) -> Result<(), ServiceError>;
    async fn run(
        &self,
        actor: Actor,
        project_id: Uuid,
        id: Uuid,
    ) -> Result<TriggerRun, ServiceError>;
    async fn runs(
        &self,
        actor: Actor,
        project_id: Uuid,
        id: Uuid,
    ) -> Result<Vec<TriggerRun>, ServiceError>;

    /// Deterministically create the default daily-check trigger for a project
    /// if it is missing. Safe to call repeatedly.
    async fn ensure_daily_check(&self, project_id: Uuid) -> Result<Option<Trigger>, ServiceError>;

    /// Deterministically create the default design-iteration trigger for a
    /// project if it is missing. Safe to call repeatedly.
    async fn ensure_design_iteration(
        &self,
        project_id: Uuid,
    ) -> Result<Option<Trigger>, ServiceError>;

    /// Deterministically create the default development-iteration trigger for
    /// a project if it is missing. Safe to call repeatedly.
    async fn ensure_development_iteration(
        &self,
        project_id: Uuid,
    ) -> Result<Option<Trigger>, ServiceError>;

    /// Deterministically create the default continuous-feedback trigger for a
    /// project if it is missing. Safe to call repeatedly.
    async fn ensure_feedback_cycle(
        &self,
        project_id: Uuid,
    ) -> Result<Option<Trigger>, ServiceError>;

    async fn ensure_requirements_iteration(
        &self,
        project_id: Uuid,
    ) -> Result<Option<Trigger>, ServiceError>;

    async fn ensure_test_iteration(
        &self,
        project_id: Uuid,
    ) -> Result<Option<Trigger>, ServiceError>;
}

pub struct TriggerService<TR, P, A, T> {
    triggers: Arc<TR>,
    projects: Arc<P>,
    accounts: Arc<A>,
    tasks: Arc<T>,
}

impl<TR, P, A, T> TriggerService<TR, P, A, T>
where
    TR: TriggerRepository,
    P: ProjectRepository,
    A: AccountRepository,
    T: TaskUseCases,
{
    pub fn new(triggers: Arc<TR>, projects: Arc<P>, accounts: Arc<A>, tasks: Arc<T>) -> Self {
        Self {
            triggers,
            projects,
            accounts,
            tasks,
        }
    }

    async fn require_role(
        &self,
        actor: &Actor,
        project_id: Uuid,
        minimum: ProjectRole,
    ) -> Result<(), ServiceError> {
        let account = self
            .accounts
            .get_by_handle(actor.id())
            .await?
            .ok_or_else(|| ServiceError::Unauthorized("unknown actor".to_string()))?;
        let project = self
            .projects
            .get(project_id)
            .await?
            .ok_or_else(|| ServiceError::not_found("project", project_id))?;
        // A suspended account is a governance decision, not a stale membership: every other
        // service refuses one before looking at roles (`TaskLinkService::require_account`,
        // `WorkflowService::require_account`). Without this check a suspended member could
        // still read, create, change, delete and run project triggers - including `run`,
        // which starts real tasks.
        if account.status != AccountStatus::Active {
            return Err(ServiceError::Unauthorized(
                "account is suspended".to_string(),
            ));
        }
        if account.is_admin() {
            return Ok(());
        }
        // An agent account is judged by the role it was given, exactly like a person. The
        // early return here used to accept any agent that was merely a member, so a Viewer
        // agent could create, change, delete and run project triggers - `minimum` is the only
        // authorization this service performs, and a role the owner lowered had no effect.
        let role = project
            .role_of(account.id)
            .ok_or_else(|| ServiceError::Forbidden("not a project member".to_string()))?;
        if role < minimum {
            return Err(ServiceError::Forbidden(
                "project role does not allow this trigger action".to_string(),
            ));
        }
        Ok(())
    }

    pub async fn list(&self, actor: Actor, project_id: Uuid) -> Result<Vec<Trigger>, ServiceError> {
        self.require_role(&actor, project_id, ProjectRole::Viewer)
            .await?;
        Ok(self.triggers.list(project_id).await?)
    }

    pub async fn get(
        &self,
        actor: Actor,
        project_id: Uuid,
        id: Uuid,
    ) -> Result<Option<Trigger>, ServiceError> {
        self.require_role(&actor, project_id, ProjectRole::Viewer)
            .await?;
        Ok(self.triggers.get(project_id, id).await?)
    }

    pub async fn create(
        &self,
        actor: Actor,
        command: CreateTrigger,
    ) -> Result<Trigger, ServiceError> {
        self.require_role(&actor, command.project_id, ProjectRole::Maintainer)
            .await?;
        if !SCHEDULABLE_WORKFLOWS.contains(&command.workflow_id.as_str()) {
            return Err(ServiceError::Validation(format!(
                "workflow cannot be triggered: {}",
                command.workflow_id
            )));
        }
        // The list above still carries `design_consistency_maintenance`, which is on
        // `DISABLED_WORKFLOWS`: creating such a trigger answered 201 and then failed on every
        // scheduler tick (`create_task` refuses a disabled workflow, `next_run_at` only moves
        // on success, so the trigger stayed due forever without a run record or a log line).
        if foundry_domain::is_disabled_workflow(command.workflow_id.as_str()) {
            return Err(ServiceError::Validation(format!(
                "workflow is disabled: {}",
                command.workflow_id
            )));
        }
        // `Trigger::run` records `trigger_id`/`trigger_name`/`trigger_reason` on the task input
        // and documents them as always present, but only an object can carry them. Anything
        // else was stored as-is and the fields were silently dropped.
        let input = match command.input {
            Value::Null => json!({}),
            Value::Object(object) => Value::Object(object),
            other => {
                return Err(ServiceError::Validation(format!(
                    "trigger input must be a JSON object, got {other}"
                )));
            }
        };
        let trigger = Trigger::new(
            command.project_id,
            command.name,
            command.description,
            command.workflow_id,
            input,
            command.schedule,
            command.title_template,
            if command.description_template.trim().is_empty() {
                "由触发器 {trigger} 启动。".to_string()
            } else {
                command.description_template
            },
            actor,
            command.created_by_id,
        )
        .map_err(|error| ServiceError::Validation(error.to_string()))?;
        self.triggers.insert(&trigger).await?;
        Ok(trigger)
    }

    pub async fn update(
        &self,
        actor: Actor,
        command: UpdateTrigger,
    ) -> Result<Trigger, ServiceError> {
        self.require_role(&actor, command.project_id, ProjectRole::Maintainer)
            .await?;
        let mut trigger = self
            .triggers
            .get(command.project_id, command.id)
            .await?
            .ok_or_else(|| ServiceError::not_found("trigger", command.id))?;
        let previous = trigger.version;
        if let Some(name) = command.name {
            trigger.name = name;
        }
        if let Some(description) = command.description {
            trigger.description = description;
        }
        if let Some(input) = command.input {
            if !input.is_object() {
                return Err(ServiceError::Validation(format!(
                    "trigger input must be a JSON object, got {input}"
                )));
            }
            trigger.input = input;
        }
        if let Some(schedule) = command.schedule {
            trigger.schedule = schedule;
            trigger.next_run_at = TriggerSchedule::parse(&trigger.schedule)
                .and_then(|schedule| schedule.next_after(OffsetDateTime::now_utc()))
                .map_err(|error| ServiceError::Validation(error.to_string()))?;
        }
        if let Some(title) = command.title_template {
            trigger.title_template = title;
        }
        if let Some(description) = command.description_template {
            trigger.description_template = description;
        }
        if let Some(enabled) = command.enabled {
            trigger.enabled = enabled;
        }
        trigger
            .validate()
            .map_err(|error| ServiceError::Validation(error.to_string()))?;
        trigger.touch();
        self.triggers.save(&trigger, previous).await?;
        Ok(trigger)
    }

    pub async fn delete(
        &self,
        actor: Actor,
        project_id: Uuid,
        id: Uuid,
    ) -> Result<(), ServiceError> {
        self.require_role(&actor, project_id, ProjectRole::Maintainer)
            .await?;
        let trigger = self
            .triggers
            .get(project_id, id)
            .await?
            .ok_or_else(|| ServiceError::not_found("trigger", id))?;
        self.triggers
            .delete(project_id, id, trigger.version)
            .await?;
        Ok(())
    }

    pub async fn run(
        &self,
        actor: Actor,
        project_id: Uuid,
        id: Uuid,
    ) -> Result<TriggerRun, ServiceError> {
        self.require_role(&actor, project_id, ProjectRole::Member)
            .await?;
        self.run_trigger(project_id, id, TriggerRunReason::Manual, actor)
            .await
    }

    pub async fn runs(
        &self,
        actor: Actor,
        project_id: Uuid,
        id: Uuid,
    ) -> Result<Vec<TriggerRun>, ServiceError> {
        self.require_role(&actor, project_id, ProjectRole::Viewer)
            .await?;
        self.triggers
            .runs(project_id, id)
            .await
            .map_err(ServiceError::from)
    }

    pub async fn ensure_daily_check(
        &self,
        project_id: Uuid,
    ) -> Result<Option<Trigger>, ServiceError> {
        let project = self
            .projects
            .get(project_id)
            .await?
            .ok_or_else(|| ServiceError::not_found("project", project_id))?;
        let owner_id = project
            .members
            .iter()
            .find(|member| member.role == ProjectRole::Owner)
            .map(|member| member.account_id)
            .ok_or_else(|| {
                ServiceError::Validation("project has no owner for default trigger".to_string())
            })?;
        let owner = self
            .accounts
            .get(owner_id)
            .await?
            .ok_or_else(|| ServiceError::not_found("account", owner_id))?;
        let existing = self.triggers.list(project_id).await?;
        if let Some(trigger) = existing
            .iter()
            .find(|trigger| trigger.workflow_id == "daily_check")
        {
            // Upgrade the system-created default without touching a trigger
            // the project has customized.
            let legacy_descriptions = [
                "按计划运行代码-设计一致性检查和设计检查。",
                "按计划运行设计检查。",
                "按计划运行需求、技术设计、代码、测试和产品检查。",
            ];
            let legacy_templates = ["运行代码-设计一致性和设计检查。", "运行设计检查。"];
            if trigger.name == "日常检查"
                && legacy_descriptions.contains(&trigger.description.as_str())
                && legacy_templates.contains(&trigger.description_template.as_str())
            {
                return self
                    .update(
                        owner.actor(),
                        UpdateTrigger {
                            project_id,
                            id: trigger.id,
                            name: None,
                            description: Some(
                                "按计划运行需求设计、技术设计、代码和日常测试检查。".to_string(),
                            ),
                            input: None,
                            schedule: None,
                            title_template: None,
                            description_template: Some("运行全面日常检查。".to_string()),
                            enabled: None,
                        },
                    )
                    .await
                    .map(Some);
            }
            return Ok(Some(trigger.clone()));
        }
        let trigger = Trigger::new(
            project_id,
            "日常检查",
            "按计划运行需求设计、技术设计、代码和日常测试检查。",
            "daily_check",
            json!({}),
            "daily@09:00",
            "日常检查",
            "运行全面日常检查。",
            owner.actor(),
            owner.id,
        )
        .map_err(|error| ServiceError::Validation(error.to_string()))?;
        self.triggers.insert(&trigger).await?;
        Ok(Some(trigger))
    }

    pub async fn ensure_design_iteration(
        &self,
        project_id: Uuid,
    ) -> Result<Option<Trigger>, ServiceError> {
        let project = self
            .projects
            .get(project_id)
            .await?
            .ok_or_else(|| ServiceError::not_found("project", project_id))?;
        let owner_id = project
            .members
            .iter()
            .find(|member| member.role == ProjectRole::Owner)
            .map(|member| member.account_id)
            .ok_or_else(|| {
                ServiceError::Validation("project has no owner for default trigger".to_string())
            })?;
        let owner = self
            .accounts
            .get(owner_id)
            .await?
            .ok_or_else(|| ServiceError::not_found("account", owner_id))?;
        let existing = self.triggers.list(project_id).await?;
        if let Some(trigger) = existing
            .iter()
            .find(|trigger| trigger.workflow_id == "design_iteration")
        {
            if trigger.schedule == "every:10080"
                && trigger.name == "设计迭代"
                && trigger.description == "按计划从设计池启动一轮设计迭代。"
                && trigger.description_template == "从设计池选批并处理。"
            {
                return self
                    .update(
                        owner.actor(),
                        UpdateTrigger {
                            project_id,
                            id: trigger.id,
                            name: None,
                            description: Some(
                                "只要有设计任务就持续运行，空闲后定期检查。".to_string(),
                            ),
                            input: None,
                            schedule: Some("continuous".to_string()),
                            title_template: None,
                            description_template: None,
                            enabled: None,
                        },
                    )
                    .await
                    .map(Some);
            }
            return Ok(Some(trigger.clone()));
        }
        let trigger = Trigger::new(
            project_id,
            "设计迭代",
            "只要有设计任务就持续运行，空闲后定期检查。",
            "design_iteration",
            json!({}),
            "continuous",
            "设计迭代",
            "从设计池选批并处理。",
            owner.actor(),
            owner.id,
        )
        .map_err(|error| ServiceError::Validation(error.to_string()))?;
        self.triggers.insert(&trigger).await?;
        Ok(Some(trigger))
    }

    pub async fn ensure_feedback_cycle(
        &self,
        project_id: Uuid,
    ) -> Result<Option<Trigger>, ServiceError> {
        let project = self
            .projects
            .get(project_id)
            .await?
            .ok_or_else(|| ServiceError::not_found("project", project_id))?;
        let owner_id = project
            .members
            .iter()
            .find(|member| member.role == ProjectRole::Owner)
            .map(|member| member.account_id)
            .ok_or_else(|| {
                ServiceError::Validation("project has no owner for default trigger".to_string())
            })?;
        let owner = self
            .accounts
            .get(owner_id)
            .await?
            .ok_or_else(|| ServiceError::not_found("account", owner_id))?;
        let existing = self.triggers.list(project_id).await?;
        if let Some(trigger) = existing
            .iter()
            .find(|trigger| trigger.workflow_id == "feedback_cycle")
        {
            return Ok(Some(trigger.clone()));
        }
        let trigger = Trigger::new(
            project_id,
            "反馈审计",
            "定期检查需求、设计、代码、测试和产品试用反馈。",
            "feedback_cycle",
            json!({}),
            "every:10080",
            "反馈审计",
            "运行持续反馈检查。",
            owner.actor(),
            owner.id,
        )
        .map_err(|error| ServiceError::Validation(error.to_string()))?;
        self.triggers.insert(&trigger).await?;
        Ok(Some(trigger))
    }

    pub async fn ensure_development_iteration(
        &self,
        project_id: Uuid,
    ) -> Result<Option<Trigger>, ServiceError> {
        let project = self
            .projects
            .get(project_id)
            .await?
            .ok_or_else(|| ServiceError::not_found("project", project_id))?;
        let owner_id = project
            .members
            .iter()
            .find(|member| member.role == ProjectRole::Owner)
            .map(|member| member.account_id)
            .ok_or_else(|| {
                ServiceError::Validation("project has no owner for default trigger".to_string())
            })?;
        let owner = self
            .accounts
            .get(owner_id)
            .await?
            .ok_or_else(|| ServiceError::not_found("account", owner_id))?;
        let existing = self.triggers.list(project_id).await?;
        if let Some(trigger) = existing
            .iter()
            .find(|trigger| trigger.workflow_id == "development_iteration")
        {
            if trigger.schedule == "every:10080"
                && trigger.name == "开发迭代"
                && trigger.description == "按计划从开发池启动一轮开发迭代。"
                && trigger.description_template == "从开发池选批并处理。"
            {
                return self
                    .update(
                        owner.actor(),
                        UpdateTrigger {
                            project_id,
                            id: trigger.id,
                            name: None,
                            description: Some(
                                "只要有开发任务就持续运行，空闲后定期检查。".to_string(),
                            ),
                            input: None,
                            schedule: Some("continuous".to_string()),
                            title_template: None,
                            description_template: None,
                            enabled: None,
                        },
                    )
                    .await
                    .map(Some);
            }
            return Ok(Some(trigger.clone()));
        }
        let trigger = Trigger::new(
            project_id,
            "开发迭代",
            "只要有开发任务就持续运行，空闲后定期检查。",
            "development_iteration",
            json!({}),
            "continuous",
            "开发迭代",
            "从开发池选批并处理。",
            owner.actor(),
            owner.id,
        )
        .map_err(|error| ServiceError::Validation(error.to_string()))?;
        self.triggers.insert(&trigger).await?;
        Ok(Some(trigger))
    }

    pub async fn ensure_requirements_iteration(
        &self,
        project_id: Uuid,
    ) -> Result<Option<Trigger>, ServiceError> {
        self.ensure_continuous_iteration(
            project_id,
            "requirements_iteration",
            "需求设计迭代",
            "只要有需求议题就持续运行，空闲后定期检查。",
            "需求设计迭代",
            "从需求池选批并处理。",
        )
        .await
    }

    pub async fn ensure_test_iteration(
        &self,
        project_id: Uuid,
    ) -> Result<Option<Trigger>, ServiceError> {
        self.ensure_continuous_iteration(
            project_id,
            "test_iteration",
            "测试迭代",
            "只要有测试议题就持续运行，空闲后定期检查。",
            "测试迭代",
            "从测试池选批并处理。",
        )
        .await
    }

    async fn ensure_continuous_iteration(
        &self,
        project_id: Uuid,
        workflow_id: &str,
        name: &str,
        description: &str,
        title_template: &str,
        description_template: &str,
    ) -> Result<Option<Trigger>, ServiceError> {
        let project = self
            .projects
            .get(project_id)
            .await?
            .ok_or_else(|| ServiceError::not_found("project", project_id))?;
        let owner_id = project
            .members
            .iter()
            .find(|member| member.role == ProjectRole::Owner)
            .map(|member| member.account_id)
            .ok_or_else(|| {
                ServiceError::Validation("project has no owner for default trigger".to_string())
            })?;
        let owner = self
            .accounts
            .get(owner_id)
            .await?
            .ok_or_else(|| ServiceError::not_found("account", owner_id))?;
        let existing = self.triggers.list(project_id).await?;
        if let Some(trigger) = existing
            .iter()
            .find(|trigger| trigger.workflow_id == workflow_id)
        {
            return Ok(Some(trigger.clone()));
        }
        let trigger = Trigger::new(
            project_id,
            name,
            description,
            workflow_id,
            json!({}),
            "continuous",
            title_template,
            description_template,
            owner.actor(),
            owner.id,
        )
        .map_err(|error| ServiceError::Validation(error.to_string()))?;
        self.triggers.insert(&trigger).await?;
        Ok(Some(trigger))
    }

    /// Run every enabled trigger whose `next_run_at` is due. The scheduler
    /// calls this sequentially; no run overlaps.
    pub async fn run_due(&self, now: OffsetDateTime) -> Result<usize, ServiceError> {
        let due = self.triggers.list_due(now).await?;
        let mut started = 0;
        for trigger in due {
            if self
                .triggers
                .has_active_run(trigger.id)
                .await
                .unwrap_or(true)
            {
                continue;
            }
            // One broken continuous trigger must not end the sweep: `continuous` triggers keep
            // `next_run_at` in the past, `list_due` orders by it, so a `?` here stopped every
            // sweep at the same trigger and no other project's due trigger ever started.
            // The schedule is compared through the parsed value: `update` writes the
            // string as given, so `"continuous "` reached this line as a non-continuous
            // trigger and skipped the idle back-off for ever.
            if matches!(
                TriggerSchedule::parse(&trigger.schedule),
                Ok(TriggerSchedule::Continuous)
            ) {
                match self.continuous_run_is_idle(&trigger).await {
                    Ok(true) => {
                        if let Err(error) = self.back_off_continuous(trigger.clone(), now).await {
                            tracing::warn!(
                                trigger_id = %trigger.id,
                                %error,
                                "cannot back off an idle continuous trigger"
                            );
                        }
                        continue;
                    }
                    Ok(false) => {}
                    Err(error) => {
                        tracing::warn!(
                            trigger_id = %trigger.id,
                            %error,
                            "cannot read the last run of a continuous trigger; skipping it"
                        );
                        continue;
                    }
                }
            }
            let actor = Actor::System;
            match self
                .run_trigger(
                    trigger.project_id,
                    trigger.id,
                    TriggerRunReason::Scheduled,
                    actor,
                )
                .await
            {
                Ok(_) => started += 1,
                Err(error) => {
                    // A scheduled run that fails keeps `next_run_at` in the past, so this
                    // trigger is due again on the next sweep. Without a log and without
                    // moving the time forward, a permanently un-runnable trigger (disabled
                    // workflow, archived project, no root task) retried every 30 seconds
                    // for ever and left nothing behind in the run list or the logs.
                    tracing::warn!(
                        trigger_id = %trigger.id,
                        %error,
                        "scheduled trigger run failed; backing it off"
                    );
                    if let Err(error) = self.back_off_failed_scheduled(trigger.clone(), now).await {
                        tracing::warn!(
                            trigger_id = %trigger.id,
                            %error,
                            "cannot back off a failing scheduled trigger"
                        );
                    }
                }
            }
        }
        Ok(started)
    }

    /// A continuous trigger re-arms immediately after a productive run. If the
    /// previous run ended without a successful result, wait for the idle
    /// backoff instead of spinning.
    async fn continuous_run_is_idle(&self, trigger: &Trigger) -> Result<bool, ServiceError> {
        let Some(run) = self
            .triggers
            .latest_run(trigger.project_id, trigger.id)
            .await?
        else {
            return Ok(false);
        };
        let task = self
            .tasks
            .get(trigger.project_id, run.task_id, TaskViewer::system())
            .await?;
        Ok(continuous_result_is_idle(
            task.result.as_ref().map(|result| result.as_str()),
        ))
    }

    async fn back_off_continuous(
        &self,
        mut trigger: Trigger,
        now: OffsetDateTime,
    ) -> Result<(), ServiceError> {
        let previous = trigger.version;
        trigger.next_run_at = Some(now + time::Duration::minutes(CONTINUOUS_IDLE_BACKOFF_MINUTES));
        trigger.touch();
        self.triggers.save(&trigger, previous).await?;
        Ok(())
    }

    /// Move a scheduled trigger that failed past the failed occurrence.
    ///
    /// Retrying it on the next sweep does not help: the reasons a scheduled run fails
    /// (archived project, no root task, disabled workflow, unpublished version) stay
    /// true until somebody changes the configuration, so the sweep would rebuild the
    /// same failure every 30 seconds.
    async fn back_off_failed_scheduled(
        &self,
        mut trigger: Trigger,
        now: OffsetDateTime,
    ) -> Result<(), ServiceError> {
        let previous = trigger.version;
        trigger.next_run_at = Some(now + time::Duration::minutes(FAILED_RUN_BACKOFF_MINUTES));
        trigger.touch();
        self.triggers.save(&trigger, previous).await?;
        Ok(())
    }

    async fn run_trigger(
        &self,
        project_id: Uuid,
        id: Uuid,
        reason: TriggerRunReason,
        triggered_by: Actor,
    ) -> Result<TriggerRun, ServiceError> {
        let mut trigger = self
            .triggers
            .get(project_id, id)
            .await?
            .ok_or_else(|| ServiceError::not_found("trigger", id))?;
        if !trigger.enabled && reason == TriggerRunReason::Scheduled {
            return Err(ServiceError::Validation("trigger is disabled".to_string()));
        }
        if self.triggers.has_active_run(trigger.id).await? {
            return Err(ServiceError::Validation(
                "上一轮触发器任务还没有结束".to_string(),
            ));
        }
        // Rows written before trigger input was validated can still hold a
        // scalar or an array. Keep that payload instead of dropping it, so the
        // documented `trigger_*` fields are always present on the task input.
        let mut input = match trigger.input.clone() {
            Value::Object(object) => Value::Object(object),
            Value::Null => json!({}),
            other => json!({ "value": other }),
        };
        if let Some(object) = input.as_object_mut() {
            object.insert("trigger_id".to_string(), json!(trigger.id));
            object.insert("trigger_name".to_string(), json!(trigger.name));
            object.insert("trigger_reason".to_string(), json!(reason.as_str()));
        }
        let project = self
            .projects
            .get(project_id)
            .await?
            .ok_or_else(|| ServiceError::not_found("project", project_id))?;
        if project.is_archived() {
            return Err(ServiceError::Validation(
                "项目已归档，触发器不能创建任务".to_string(),
            ));
        }
        let parent_id = project
            .root_task_id
            .ok_or_else(|| ServiceError::Validation("project has no root task".to_string()))?;
        // The schedule is resolved before anything is written: a schedule this build
        // cannot parse must not leave a task behind.
        let schedule = TriggerSchedule::parse(&trigger.schedule)
            .map_err(|error| ServiceError::Validation(error.to_string()))?;
        let now = OffsetDateTime::now_utc();
        // The trigger is advanced *before* the task is created. `create_task`, the run
        // record and `next_run_at` are three writes that cannot share one transaction
        // across these repositories, so the order decides which half-state is possible:
        // advancing first can at worst lose one occurrence (logged below), while
        // advancing last leaves `next_run_at` in the past and makes the same occurrence
        // run again - two tasks for one `daily@09:00` slot, one of them unrecorded.
        if reason == TriggerRunReason::Scheduled {
            trigger.last_run_at = Some(now);
            trigger.next_run_at = match schedule {
                // Keep the trigger armed while the run is active; the scheduler
                // skips it through `has_active_run` and re-runs immediately
                // once a productive run finishes.
                TriggerSchedule::Continuous => Some(now),
                schedule => schedule
                    .next_after(now)
                    .map_err(|error| ServiceError::Validation(error.to_string()))?,
            };
            trigger.touch();
            self.triggers
                .save(&trigger, trigger.version.saturating_sub(1))
                .await?;
        }
        let task = self
            .tasks
            .create_task(
                project_id,
                NewTask {
                    parent_id,
                    workflow: trigger.workflow_id.clone(),
                    title: render_template(&trigger.title_template, &trigger),
                    description: render_template(&trigger.description_template, &trigger),
                    input,
                },
                trigger.created_by_id,
            )
            .await?;
        let run = TriggerRun {
            id: Uuid::now_v7(),
            trigger_id: trigger.id,
            task_id: task.id,
            reason,
            triggered_by,
            created_at: now,
        };
        if let Err(error) = self.triggers.insert_run(&run).await {
            // The task exists and the trigger has moved on, so this run cannot be
            // retried without creating a second task; the record is lost, and that has
            // to be visible rather than silently missing from the run list.
            tracing::warn!(
                trigger_id = %trigger.id,
                task_id = %task.id,
                %error,
                "trigger run created a task but its run record could not be written"
            );
        }
        Ok(run)
    }
}

fn continuous_result_is_idle(result: Option<&str>) -> bool {
    result.is_some_and(|result| !matches!(result, "completed" | "approved" | "released"))
}

fn render_template(template: &str, trigger: &Trigger) -> String {
    template
        .replace("{trigger}", &trigger.name)
        .replace("{workflow}", &trigger.workflow_id)
        .replace("{project}", &trigger.project_id.to_string())
}

#[async_trait]
impl<TR, P, A, T> TriggerUseCases for TriggerService<TR, P, A, T>
where
    TR: TriggerRepository,
    P: ProjectRepository,
    A: AccountRepository,
    T: TaskUseCases,
{
    async fn list(&self, actor: Actor, project_id: Uuid) -> Result<Vec<Trigger>, ServiceError> {
        TriggerService::list(self, actor, project_id).await
    }

    async fn get(
        &self,
        actor: Actor,
        project_id: Uuid,
        id: Uuid,
    ) -> Result<Option<Trigger>, ServiceError> {
        TriggerService::get(self, actor, project_id, id).await
    }

    async fn create(&self, actor: Actor, command: CreateTrigger) -> Result<Trigger, ServiceError> {
        TriggerService::create(self, actor, command).await
    }

    async fn update(&self, actor: Actor, command: UpdateTrigger) -> Result<Trigger, ServiceError> {
        TriggerService::update(self, actor, command).await
    }

    async fn delete(&self, actor: Actor, project_id: Uuid, id: Uuid) -> Result<(), ServiceError> {
        TriggerService::delete(self, actor, project_id, id).await
    }

    async fn run(
        &self,
        actor: Actor,
        project_id: Uuid,
        id: Uuid,
    ) -> Result<TriggerRun, ServiceError> {
        TriggerService::run(self, actor, project_id, id).await
    }

    async fn runs(
        &self,
        actor: Actor,
        project_id: Uuid,
        id: Uuid,
    ) -> Result<Vec<TriggerRun>, ServiceError> {
        TriggerService::runs(self, actor, project_id, id).await
    }

    async fn ensure_daily_check(&self, project_id: Uuid) -> Result<Option<Trigger>, ServiceError> {
        TriggerService::ensure_daily_check(self, project_id).await
    }

    async fn ensure_design_iteration(
        &self,
        project_id: Uuid,
    ) -> Result<Option<Trigger>, ServiceError> {
        TriggerService::ensure_design_iteration(self, project_id).await
    }

    async fn ensure_development_iteration(
        &self,
        project_id: Uuid,
    ) -> Result<Option<Trigger>, ServiceError> {
        TriggerService::ensure_development_iteration(self, project_id).await
    }

    async fn ensure_feedback_cycle(
        &self,
        project_id: Uuid,
    ) -> Result<Option<Trigger>, ServiceError> {
        TriggerService::ensure_feedback_cycle(self, project_id).await
    }

    async fn ensure_requirements_iteration(
        &self,
        project_id: Uuid,
    ) -> Result<Option<Trigger>, ServiceError> {
        TriggerService::ensure_requirements_iteration(self, project_id).await
    }

    async fn ensure_test_iteration(
        &self,
        project_id: Uuid,
    ) -> Result<Option<Trigger>, ServiceError> {
        TriggerService::ensure_test_iteration(self, project_id).await
    }
}

#[cfg(test)]
mod tests {
    use super::continuous_result_is_idle;

    #[test]
    fn continuous_trigger_only_rearms_after_a_successful_result() {
        assert!(!continuous_result_is_idle(Some("completed")));
        assert!(!continuous_result_is_idle(Some("approved")));
        assert!(!continuous_result_is_idle(Some("released")));
        assert!(continuous_result_is_idle(Some("no_work")));
        assert!(continuous_result_is_idle(Some("blocked")));
        assert!(continuous_result_is_idle(Some("failed")));
        assert!(!continuous_result_is_idle(None));
    }
}
