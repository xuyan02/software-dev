//! In-memory project triggers.

use fornax_app::{RepoError, TaskRepository, TriggerRepository};
use fornax_domain::{TaskState, Trigger, TriggerRun, TriggerSchedule};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::InMemoryStore;

#[async_trait::async_trait]
impl TriggerRepository for InMemoryStore {
    async fn insert(&self, trigger: &Trigger) -> Result<(), RepoError> {
        // A trigger names its project (`migrations/0052_triggers.sql`:
        // `triggers.project_id ... references projects (id) on delete cascade`), so the project
        // row is re-checked under the write that stores the trigger, in the `projects` ->
        // `triggers` order `ProjectRepository::delete` takes the same two locks in. Without it
        // `TriggerService::create` (which reads the project and the member role, then writes)
        // let a `DELETE /projects/{id}` land in between: the row was stored after `delete` had
        // already run its `triggers.retain`, stayed `enabled` with a due `next_run_at`, and
        // every scheduler tick selected it, failed on the missing project and recorded nothing.
        let projects = self.projects.read().expect("lock poisoned");
        let mut triggers = self.triggers.write().expect("lock poisoned");
        if !projects.contains_key(&trigger.project_id) {
            return Err(RepoError::NotFound);
        }
        if triggers.iter().any(|existing| existing.id == trigger.id) {
            return Err(RepoError::Duplicate("trigger".to_string()));
        }
        triggers.push(trigger.clone());
        Ok(())
    }

    async fn save(&self, trigger: &Trigger, expected_version: u32) -> Result<(), RepoError> {
        let mut triggers = self.triggers.write().expect("lock poisoned");
        let stored = triggers
            .iter_mut()
            .find(|stored| stored.id == trigger.id)
            .ok_or(RepoError::NotFound)?;
        if stored.version != expected_version {
            return Err(RepoError::Conflict {
                expected: expected_version,
                actual: stored.version,
            });
        }
        *stored = trigger.clone();
        Ok(())
    }

    async fn get(&self, project_id: Uuid, id: Uuid) -> Result<Option<Trigger>, RepoError> {
        Ok(self
            .triggers
            .read()
            .expect("lock poisoned")
            .iter()
            .find(|trigger| trigger.project_id == project_id && trigger.id == id)
            .cloned())
    }

    async fn list(&self, project_id: Uuid) -> Result<Vec<Trigger>, RepoError> {
        let mut triggers = self
            .triggers
            .read()
            .expect("lock poisoned")
            .iter()
            .filter(|trigger| trigger.project_id == project_id)
            .cloned()
            .collect::<Vec<_>>();
        triggers.sort_by_key(|trigger| (trigger.created_at, trigger.id));
        Ok(triggers)
    }

    async fn delete(
        &self,
        project_id: Uuid,
        id: Uuid,
        expected_version: u32,
    ) -> Result<(), RepoError> {
        let mut triggers = self.triggers.write().expect("lock poisoned");
        let Some(position) = triggers
            .iter()
            .position(|trigger| trigger.project_id == project_id && trigger.id == id)
        else {
            return Err(RepoError::NotFound);
        };
        if triggers[position].version != expected_version {
            return Err(RepoError::Conflict {
                expected: expected_version,
                actual: triggers[position].version,
            });
        }
        triggers.remove(position);
        Ok(())
    }

    async fn list_due(&self, now: OffsetDateTime) -> Result<Vec<Trigger>, RepoError> {
        let mut due = self
            .triggers
            .read()
            .expect("lock poisoned")
            .iter()
            .filter(|trigger| {
                // The schedule's persisted string is parsed by the type that owns it, so
                // "manual" is not spelled a second time here; an unparseable schedule is not
                // `Manual` and stays due, as the literal comparison did.
                trigger.enabled
                    && !matches!(
                        TriggerSchedule::parse(&trigger.schedule),
                        Ok(TriggerSchedule::Manual)
                    )
                    && trigger.next_run_at.is_some_and(|next| next <= now)
            })
            .cloned()
            .collect::<Vec<_>>();
        due.sort_by_key(|trigger| (trigger.next_run_at, trigger.id));
        Ok(due)
    }

    async fn insert_run(&self, run: &TriggerRun) -> Result<(), RepoError> {
        // A run names a trigger and the task that run created; both are foreign keys in
        // `migrations/0052_triggers.sql` (`trigger_runs.trigger_id references triggers (id)`,
        // `trigger_runs.task_id references tasks (id)`, both `on delete cascade`). The scheduler
        // writes the run after creating the task, so a `DELETE /projects/{id}` can run in
        // between and take the trigger, its runs and the task with it; a run stored afterwards
        // is a row no entry point can reach (`runs` needs a live trigger) and that no sweep
        // collects. The rows are therefore re-checked here, under the same
        // `projects` -> `triggers` -> `trigger_runs` order `delete` takes them.
        let projects = self.projects.read().expect("lock poisoned");
        let triggers = self.triggers.read().expect("lock poisoned");
        let tasks = self.tasks.read().expect("lock poisoned");
        let trigger = triggers
            .iter()
            .find(|trigger| trigger.id == run.trigger_id)
            .ok_or(RepoError::NotFound)?;
        if !projects.contains_key(&trigger.project_id) {
            return Err(RepoError::NotFound);
        }
        if !tasks.contains(run.task_id) {
            return Err(RepoError::NotFound);
        }
        self.trigger_runs
            .write()
            .expect("lock poisoned")
            .push(run.clone());
        Ok(())
    }

    async fn latest_run(
        &self,
        project_id: Uuid,
        trigger_id: Uuid,
    ) -> Result<Option<TriggerRun>, RepoError> {
        Ok(self.runs(project_id, trigger_id).await?.into_iter().next())
    }

    async fn runs(&self, project_id: Uuid, trigger_id: Uuid) -> Result<Vec<TriggerRun>, RepoError> {
        let belongs = self
            .triggers
            .read()
            .expect("lock poisoned")
            .iter()
            .any(|trigger| trigger.id == trigger_id && trigger.project_id == project_id);
        if !belongs {
            return Ok(Vec::new());
        }
        let mut runs = self
            .trigger_runs
            .read()
            .expect("lock poisoned")
            .iter()
            .filter(|run| run.trigger_id == trigger_id)
            .cloned()
            .collect::<Vec<_>>();
        runs.sort_by_key(|run| std::cmp::Reverse((run.created_at, run.id)));
        Ok(runs)
    }

    async fn has_active_run(&self, trigger_id: Uuid) -> Result<bool, RepoError> {
        // Only a run that is still running blocks the next one. `failed` is not terminal - it
        // waits for a person to retry or abandon it - so counting anything other than
        // `completed` as active stopped the trigger for good after one failed run:
        // `next_run_at` had already moved on, every sweep selected the trigger and skipped it,
        // and nothing was ever recorded. This is the same predicate the Postgres adapter uses
        // (`crates/adapters/postgres/src/trigger.rs`): `state in ('pending', 'in_progress')`.
        let mut task_ids = self
            .trigger_runs
            .read()
            .expect("lock poisoned")
            .iter()
            .filter(|run| run.trigger_id == trigger_id)
            .map(|run| run.task_id)
            .collect::<Vec<_>>();
        // The scheduler creates a fresh task for every run (`TriggerService` calls
        // `tasks.create_task` and then records that id), so today every historical run has its
        // own task id and this dedup removes nothing: it is defensive against a retry path that
        // records a second run for a task id already recorded, and it keeps the number of
        // `get`s tied to the distinct tasks rather than the number of runs.
        task_ids.sort_unstable();
        task_ids.dedup();
        for task_id in task_ids {
            if let Some(task) = TaskRepository::get(self, task_id).await?
                && matches!(task.state, TaskState::Pending | TaskState::InProgress)
            {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
