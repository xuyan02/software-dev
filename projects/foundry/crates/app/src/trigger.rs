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

mod provision;
mod schedule;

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

    /// Deterministically create the periodic full-repository code-optimization
    /// trigger for a project if it is missing. Safe to call repeatedly.
    async fn ensure_code_optimization(
        &self,
        project_id: Uuid,
    ) -> Result<Option<Trigger>, ServiceError>;
}

pub struct TriggerService<TR, P, A, T> {
    triggers: Arc<TR>,
    projects: Arc<P>,
    accounts: Arc<A>,
    tasks: Arc<T>,
    /// One lock per trigger id, held for the whole of `run_trigger`.
    ///
    /// A run reads `has_active_run`, advances `next_run_at`, creates the task and only then
    /// inserts the run record. Two callers - a manual run and the scheduler, or two sweeps -
    /// both pass the read before either writes, and each starts a task for the same
    /// occurrence. The lock makes that read and those writes one step for the process that
    /// owns the scheduler; a second process would need a uniqueness rule on the run row.
    run_locks: TriggerRunLocks,
}

/// The per-trigger locks `run_trigger` holds. See `TriggerService::run_locks`.
#[derive(Default)]
struct TriggerRunLocks {
    locks: tokio::sync::Mutex<std::collections::HashMap<Uuid, Arc<tokio::sync::Mutex<()>>>>,
}

impl TriggerRunLocks {
    /// The lock every run of `trigger_id` holds.
    async fn lock(&self, trigger_id: Uuid) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self.locks.lock().await;
        locks
            .entry(trigger_id)
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    /// Drop the entry when the run that just finished was its only user, so the map does
    /// not keep one lock per trigger the installation has ever run.
    async fn release(&self, trigger_id: Uuid, lock: &Arc<tokio::sync::Mutex<()>>) {
        if Arc::strong_count(lock) == 2 {
            self.locks.lock().await.remove(&trigger_id);
        }
    }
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
            run_locks: Default::default(),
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

    async fn ensure_code_optimization(
        &self,
        project_id: Uuid,
    ) -> Result<Option<Trigger>, ServiceError> {
        TriggerService::ensure_code_optimization(self, project_id).await
    }
}

#[cfg(test)]
mod tests {
    use super::TriggerRunLocks;
    use super::schedule::continuous_result_is_idle;
    use uuid::Uuid;

    #[tokio::test]
    async fn one_lock_per_trigger_and_it_is_dropped_when_unused() {
        let locks = TriggerRunLocks::default();
        let first = Uuid::now_v7();
        let second = Uuid::now_v7();
        // Two runs of the same trigger wait on one lock; another trigger gets its own.
        let held = locks.lock(first).await;
        assert!(std::sync::Arc::ptr_eq(&held, &locks.lock(first).await));
        let other = locks.lock(second).await;
        assert!(!std::sync::Arc::ptr_eq(&held, &other));

        // A run that finishes while nobody waits removes its entry.
        drop(other);
        let lone = locks.lock(second).await;
        locks.release(second, &lone).await;
        assert!(
            !std::sync::Arc::ptr_eq(&lone, &locks.lock(second).await),
            "an unused entry is dropped instead of growing the map forever"
        );
    }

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
