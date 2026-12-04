//! When a trigger is due, what it runs, and what a run leaves behind.
//!
//! The scheduler calls [`TriggerService::run_due`] in a loop; everything in this module changes
//! with the scheduling policy (idle back-off, failure back-off, what counts as work), not with the
//! CRUD or the defaults. Runs are serialized per trigger by the parent module's `TriggerRunLocks`,
//! so one long run cannot overlap the next sweep.

use super::*;

/// How long a continuous trigger waits before polling again after a run that
/// found no work. Productive runs re-arm immediately, so a busy pool keeps
/// running back-to-back while an idle project only checks once per hour.
const CONTINUOUS_IDLE_BACKOFF_MINUTES: i64 = 60;
/// How long a scheduled trigger that failed waits before it is due again.
const FAILED_RUN_BACKOFF_MINUTES: i64 = 15;

impl<TR, P, A, T> TriggerService<TR, P, A, T>
where
    TR: TriggerRepository,
    P: ProjectRepository,
    A: AccountRepository,
    T: TaskUseCases,
{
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

    pub(super) async fn run_trigger(
        &self,
        project_id: Uuid,
        id: Uuid,
        reason: TriggerRunReason,
        triggered_by: Actor,
    ) -> Result<TriggerRun, ServiceError> {
        let lock = self.run_locks.lock(id).await;
        let run = {
            let _running = lock.lock().await;
            self.run_trigger_locked(project_id, id, reason, triggered_by)
                .await
        };
        self.run_locks.release(id, &lock).await;
        run
    }

    async fn run_trigger_locked(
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

pub(super) fn continuous_result_is_idle(result: Option<&str>) -> bool {
    result.is_some_and(|result| !matches!(result, "completed" | "approved" | "released"))
}

fn render_template(template: &str, trigger: &Trigger) -> String {
    template
        .replace("{trigger}", &trigger.name)
        .replace("{workflow}", &trigger.workflow_id)
        .replace("{project}", &trigger.project_id.to_string())
}
