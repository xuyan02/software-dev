//! The default triggers a project is given, one per pipeline the platform owns.
//!
//! These are the only writes here that do not come from a request: they run when a project is
//! created and when the control plane notices one of them missing, and what changes is the set of
//! defaults and their earlier shapes (a default a project has customized is left alone). The CRUD
//! and the schedule belong to the parent module; this one answers "which defaults does a project
//! have, and is the stored one still the one we ship".

use super::*;

/// Definition of a system-created default trigger.
struct DefaultTrigger {
    workflow_id: &'static str,
    name: &'static str,
    description: &'static str,
    schedule: &'static str,
    title_template: &'static str,
    description_template: &'static str,
    /// Earlier shapes of this default. A trigger that still matches one of them is upgraded to
    /// this definition; a trigger the project has customized matches none and is left alone.
    legacy: &'static [LegacyDefault],
}

/// One earlier shape of a default trigger.
struct LegacyDefault {
    /// The schedule the old default used, or `None` when the old default did not pin one.
    schedule: Option<&'static str>,
    name: &'static str,
    descriptions: &'static [&'static str],
    description_templates: &'static [&'static str],
}

impl LegacyDefault {
    fn matches(&self, trigger: &Trigger) -> bool {
        if trigger.name != self.name
            || !self.descriptions.contains(&trigger.description.as_str())
            || !self
                .description_templates
                .contains(&trigger.description_template.as_str())
        {
            return false;
        }
        match self.schedule {
            Some(schedule) => trigger.schedule == schedule,
            None => true,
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
    pub async fn ensure_daily_check(
        &self,
        project_id: Uuid,
    ) -> Result<Option<Trigger>, ServiceError> {
        self.ensure_default_trigger(
            project_id,
            DefaultTrigger {
                workflow_id: "daily_check",
                name: "日常检查",
                description: "按计划运行需求设计、技术设计、代码和日常测试检查。",
                schedule: "daily@09:00",
                title_template: "日常检查",
                description_template: "运行全面日常检查。",
                legacy: &[LegacyDefault {
                    schedule: None,
                    name: "日常检查",
                    descriptions: &[
                        "按计划运行代码-设计一致性检查和设计检查。",
                        "按计划运行设计检查。",
                        "按计划运行需求、技术设计、代码、测试和产品检查。",
                    ],
                    description_templates: &["运行代码-设计一致性和设计检查。", "运行设计检查。"],
                }],
            },
        )
        .await
    }

    pub async fn ensure_design_iteration(
        &self,
        project_id: Uuid,
    ) -> Result<Option<Trigger>, ServiceError> {
        self.ensure_default_trigger(
            project_id,
            DefaultTrigger {
                workflow_id: "design_iteration",
                name: "设计迭代",
                description: "只要有设计任务就持续运行，空闲后定期检查。",
                schedule: "continuous",
                title_template: "设计迭代",
                description_template: "从设计池选批并处理。",
                legacy: &[LegacyDefault {
                    schedule: Some("every:10080"),
                    name: "设计迭代",
                    descriptions: &["按计划从设计池启动一轮设计迭代。"],
                    description_templates: &["从设计池选批并处理。"],
                }],
            },
        )
        .await
    }

    pub async fn ensure_feedback_cycle(
        &self,
        project_id: Uuid,
    ) -> Result<Option<Trigger>, ServiceError> {
        self.ensure_default_trigger(
            project_id,
            DefaultTrigger {
                workflow_id: "feedback_cycle",
                name: "反馈审计",
                description: "定期检查需求、设计、代码、测试和产品试用反馈。",
                schedule: "every:10080",
                title_template: "反馈审计",
                description_template: "运行持续反馈检查。",
                legacy: &[],
            },
        )
        .await
    }

    pub async fn ensure_development_iteration(
        &self,
        project_id: Uuid,
    ) -> Result<Option<Trigger>, ServiceError> {
        self.ensure_default_trigger(
            project_id,
            DefaultTrigger {
                workflow_id: "development_iteration",
                name: "开发迭代",
                description: "只要有开发任务就持续运行，空闲后定期检查。",
                schedule: "continuous",
                title_template: "开发迭代",
                description_template: "从开发池选批并处理。",
                legacy: &[LegacyDefault {
                    schedule: Some("every:10080"),
                    name: "开发迭代",
                    descriptions: &["按计划从开发池启动一轮开发迭代。"],
                    description_templates: &["从开发池选批并处理。"],
                }],
            },
        )
        .await
    }

    pub async fn ensure_requirements_iteration(
        &self,
        project_id: Uuid,
    ) -> Result<Option<Trigger>, ServiceError> {
        self.ensure_default_trigger(
            project_id,
            DefaultTrigger {
                workflow_id: "requirements_iteration",
                name: "需求设计迭代",
                description: "只要有需求议题就持续运行，空闲后定期检查。",
                schedule: "continuous",
                title_template: "需求设计迭代",
                description_template: "从需求池选批并处理。",
                legacy: &[],
            },
        )
        .await
    }

    pub async fn ensure_test_iteration(
        &self,
        project_id: Uuid,
    ) -> Result<Option<Trigger>, ServiceError> {
        self.ensure_default_trigger(
            project_id,
            DefaultTrigger {
                workflow_id: "test_iteration",
                name: "测试迭代",
                description: "只要有测试议题就持续运行，空闲后定期检查。",
                schedule: "continuous",
                title_template: "测试迭代",
                description_template: "从测试池选批并处理。",
                legacy: &[],
            },
        )
        .await
    }

    pub async fn ensure_code_optimization(
        &self,
        project_id: Uuid,
    ) -> Result<Option<Trigger>, ServiceError> {
        self.ensure_default_trigger(
            project_id,
            DefaultTrigger {
                workflow_id: "code_optimization",
                name: "代码优化",
                description: "定期对全仓进行 L1-L4 代码质量检查，并把问题上报为 Issue。",
                schedule: "every:10080",
                title_template: "代码优化",
                description_template: "运行全仓 L1-L4 代码检查。",
                legacy: &[],
            },
        )
        .await
    }

    /// Create the system default trigger for one workflow, or return the one the project already
    /// has.
    ///
    /// Every default used to carry its own copy of "resolve the owner, list the triggers, look it up
    /// by workflow, insert or upgrade", so a changed default (or the owner-missing message) had to
    /// be made in five places. The only per-default difference is the definition itself and which
    /// earlier shapes of it an upgrade replaces.
    async fn ensure_default_trigger(
        &self,
        project_id: Uuid,
        default: DefaultTrigger,
    ) -> Result<Option<Trigger>, ServiceError> {
        let owner = self.default_trigger_owner(project_id).await?;
        let existing = self.triggers.list(project_id).await?;
        if let Some(trigger) = existing
            .iter()
            .find(|trigger| trigger.workflow_id == default.workflow_id)
        {
            if default.legacy.iter().any(|legacy| legacy.matches(trigger)) {
                return self
                    .update(
                        owner.actor(),
                        UpdateTrigger {
                            project_id,
                            id: trigger.id,
                            name: None,
                            description: Some(default.description.to_string()),
                            input: None,
                            schedule: Some(default.schedule.to_string()),
                            title_template: None,
                            description_template: Some(default.description_template.to_string()),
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
            default.name,
            default.description,
            default.workflow_id,
            json!({}),
            default.schedule,
            default.title_template,
            default.description_template,
            owner.actor(),
            owner.id,
        )
        .map_err(|error| ServiceError::Validation(error.to_string()))?;
        self.triggers.insert(&trigger).await?;
        Ok(Some(trigger))
    }

    /// The project owner: system-created triggers run as them.
    async fn default_trigger_owner(
        &self,
        project_id: Uuid,
    ) -> Result<foundry_domain::Account, ServiceError> {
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
        self.accounts
            .get(owner_id)
            .await?
            .ok_or_else(|| ServiceError::not_found("account", owner_id))
    }
}
