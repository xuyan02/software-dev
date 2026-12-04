use crate::{
    RepoError, ServiceError, TaskActorRow, TaskCommand, TaskCommentRow, TaskDependencyRow,
    TaskDispatchError, TaskDispatcher, TaskFilter, TaskListRow, TaskRepository, WorkflowCatalog,
    WorkflowLookup,
};
use foundry_domain::{
    Actor, AllowedOperation, DomainEvent, DomainEventKind, OperationName, StageKey, Task,
    TaskActor, TaskComment, TaskCommentDAO, TaskDAO, TaskDependency, TaskDispatchState,
    TaskOperation, TaskState, WorkflowId, WorkflowVersionRef,
};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::sync::Arc;
use time::OffsetDateTime;
use uuid::Uuid;

const VIEW_LIMIT: i64 = 50;

#[derive(Debug, Clone, Copy)]
pub struct TaskViewer {
    pub account_id: Option<Uuid>,
    pub can_see_all: bool,
}

impl TaskViewer {
    pub fn member(account_id: Uuid) -> Self {
        Self {
            account_id: Some(account_id),
            can_see_all: false,
        }
    }

    pub fn manager(account_id: Uuid) -> Self {
        Self {
            account_id: Some(account_id),
            can_see_all: true,
        }
    }

    pub fn system() -> Self {
        Self {
            account_id: None,
            can_see_all: true,
        }
    }
}

/// One child task requested by a running task, typically a scanner that
/// produced a bounded work group.
/// Task input is read as a JSON object by every consumer (`input["issue_id"]`
/// and friends), so a scalar or an array would make those lookups silently
/// miss. Accept a missing value as `{}` and reject every other non-object.
fn task_input(input: Value) -> Result<Value, ServiceError> {
    match input {
        Value::Null => Ok(json!({})),
        Value::Object(_) => Ok(input),
        other => Err(ServiceError::Validation(format!(
            "task input must be a JSON object, got {other}"
        ))),
    }
}

#[derive(Debug, Clone)]
pub struct SpawnTask {
    pub workflow: String,
    pub title: String,
    pub description: String,
    pub input: Value,
    /// Indices of tasks in the same spawn batch that must complete first.
    pub depends_on: Vec<usize>,
}

/// A project-scoped task that is not a child of another task, used for
/// event-driven work such as Issue triage.
#[derive(Debug, Clone)]
pub struct NewTask {
    pub parent_id: Uuid,
    pub workflow: String,
    pub title: String,
    pub description: String,
    pub input: Value,
}

pub struct TaskService {
    repository: Arc<dyn TaskRepository>,
    dispatcher: Arc<dyn TaskDispatcher>,
    workflows: Arc<dyn WorkflowCatalog>,
    projects: Option<Arc<dyn crate::ProjectRepository>>,
}

impl TaskService {
    pub fn new(
        repository: Arc<dyn TaskRepository>,
        dispatcher: Arc<dyn TaskDispatcher>,
        workflows: Arc<dyn WorkflowCatalog>,
    ) -> Self {
        Self {
            repository,
            dispatcher,
            workflows,
            projects: None,
        }
    }

    /// Read the project before creating a task.
    ///
    /// `Project::is_archived` guards every write to the project aggregate, and the trigger
    /// path refuses an archived project (`TriggerService::run`), but the three task creators
    /// did not look at it: the project's standing triage task, the iteration reconciler and
    /// `POST /tasks/{id}/children|follow-up` kept creating and dispatching work in an archived
    /// project, although an archived project is read-only (invariant 8 in
    /// `docs/domain/model.md`). Without this port the service keeps working as before, so
    /// callers that have no project repository (unit tests) are unaffected.
    pub fn with_projects(mut self, projects: Arc<dyn crate::ProjectRepository>) -> Self {
        self.projects = Some(projects);
        self
    }

    async fn ensure_project_writable(&self, project_id: Uuid) -> Result<(), ServiceError> {
        let Some(projects) = &self.projects else {
            return Ok(());
        };
        let project = projects
            .get(project_id)
            .await?
            .ok_or_else(|| ServiceError::not_found("project", project_id))?;
        if project.is_archived() {
            return Err(ServiceError::Validation(
                "project is archived; it accepts no new task".to_string(),
            ));
        }
        Ok(())
    }

    /// Resolve the project that owns a task. Tasks never move between projects.
    pub async fn project_of(&self, id: Uuid) -> Result<Uuid, ServiceError> {
        self.repository
            .get(id)
            .await?
            .map(|task| task.project_id)
            .ok_or_else(|| ServiceError::not_found("task", id))
    }

    /// Re-evaluate every task in a project. Used when a project policy toggle
    /// changes, so tasks already waiting in a human stage pick it up.
    pub async fn reevaluate_project(&self, project_id: Uuid) -> Result<usize, ServiceError> {
        // "Every task in a project" has to mean every task: with `limit` unset the Postgres
        // adapter binds `limit 100` (oldest first), so a project with more than 100 tasks only
        // re-evaluated the first hundred and the caller could not tell it was truncated.
        let rows = self
            .repository
            .list(
                project_id,
                TaskFilter {
                    limit: Some(i64::MAX),
                    ..TaskFilter::default()
                },
            )
            .await?;
        let mut processed = 0;
        for row in rows {
            match self
                .dispatcher
                .process(row.task.id, Some(TaskCommand::Reevaluate))
                .await
            {
                Ok(()) => processed += 1,
                Err(error) => tracing::warn!(
                    task_id = %row.task.id,
                    project_id = %project_id,
                    %error,
                    "cannot re-evaluate task after project policy change"
                ),
            }
        }
        Ok(processed)
    }

    pub async fn get(
        &self,
        project_id: Uuid,
        id: Uuid,
        viewer: TaskViewer,
    ) -> Result<Task, ServiceError> {
        let task = self.load(project_id, id).await?;
        self.view(task, viewer, true).await
    }

    pub async fn list(
        &self,
        project_id: Uuid,
        filter: TaskFilter,
        viewer: TaskViewer,
    ) -> Result<Vec<Task>, ServiceError> {
        let rows = self.repository.list(project_id, filter).await?;
        let mut tasks = Vec::with_capacity(rows.len());
        for row in rows {
            tasks.push(self.view_row(row, viewer, false).await?);
        }
        Ok(tasks)
    }

    /// Send an operation on behalf of one of the stage's roles.
    ///
    /// The reserved operations belong to their own endpoints, and each of those checks who
    /// may use it (`start` an administrator, `retry`/`abandon` a maintainer, `accept`/`reject`
    /// the acceptor). `runtime::apply` runs them before workflow role authorization, so
    /// accepting them here let any contributing member complete a task in `human_review`:
    /// the web form handler posts whatever operation the form carries, and it did not repeat
    /// the check the JSON handler makes. Every entry point that sends a *stage* operation
    /// goes through this method, so the rule has one definition.
    pub async fn send_stage_operation(
        &self,
        project_id: Uuid,
        id: Uuid,
        actor_id: Uuid,
        operation: OperationName,
        idempotency_key: String,
    ) -> Result<(), ServiceError> {
        let name = operation
            .as_str()
            .rsplit_once(':')
            .map(|(_, name)| name)
            .unwrap_or(operation.as_str());
        if foundry_domain::is_reserved_operation(name) {
            return Err(ServiceError::Validation(
                "use the dedicated task endpoint for this operation".to_string(),
            ));
        }
        self.send_operation(project_id, id, actor_id, operation, idempotency_key)
            .await
    }

    /// Send an operation as it is.
    ///
    /// Callers are the dedicated endpoints of the reserved operations and the workflow's own
    /// role operations; use [`Self::send_stage_operation`] for the latter.
    pub async fn send_operation(
        &self,
        project_id: Uuid,
        id: Uuid,
        actor_id: Uuid,
        operation: OperationName,
        idempotency_key: String,
    ) -> Result<(), ServiceError> {
        if operation.as_str().trim().is_empty() {
            return Err(ServiceError::Validation(
                "operation is required".to_string(),
            ));
        }
        if idempotency_key.trim().is_empty() {
            return Err(ServiceError::Validation(
                "idempotency key is required".to_string(),
            ));
        }
        self.load(project_id, id).await?;
        self.dispatcher
            .process(
                id,
                Some(TaskCommand::SendOperation {
                    actor_id,
                    operation,
                    idempotency_key,
                }),
            )
            .await
            .map_err(dispatch_error)?;
        // Apply the resulting transition before the operation returns. Agent
        // watchers poll task actors; leaving the previous stage active would
        // let them start a duplicate run on the shared design branch.
        self.dispatcher
            .process(id, None)
            .await
            .map_err(dispatch_error)
    }

    pub async fn bind_actor(
        &self,
        project_id: Uuid,
        id: Uuid,
        role: foundry_domain::RoleKey,
        account_id: Uuid,
        bound_by: Uuid,
    ) -> Result<(), ServiceError> {
        self.load(project_id, id).await?;
        self.dispatcher
            .process(
                id,
                Some(TaskCommand::BindActor {
                    role,
                    account_id,
                    bound_by,
                }),
            )
            .await
            .map_err(dispatch_error)?;
        self.dispatcher
            .process(id, None)
            .await
            .map_err(dispatch_error)
    }

    pub async fn add_comment(
        &self,
        project_id: Uuid,
        id: Uuid,
        author_account_id: Uuid,
        body: impl Into<String>,
        viewer: TaskViewer,
    ) -> Result<Task, ServiceError> {
        let body = body.into().trim().to_string();
        if body.is_empty() {
            return Err(ServiceError::Validation(
                "comment body is required".to_string(),
            ));
        }
        self.load(project_id, id).await?;
        let comment = TaskCommentDAO {
            id: Uuid::now_v7(),
            task_id: id,
            author_account_id,
            body,
            created_at: OffsetDateTime::now_utc(),
        };
        self.repository.add_comment(&comment).await?;
        self.get(project_id, id, viewer).await
    }

    pub async fn create_task(
        &self,
        project_id: Uuid,
        spec: NewTask,
        actor_id: Uuid,
    ) -> Result<Task, ServiceError> {
        self.ensure_project_writable(project_id).await?;
        if spec.title.trim().is_empty() {
            return Err(ServiceError::Validation(
                "task title is required".to_string(),
            ));
        }
        if spec.description.trim().is_empty() {
            return Err(ServiceError::Validation(
                "task description is required".to_string(),
            ));
        }
        let workflow = WorkflowId::new(spec.workflow.trim());
        if foundry_domain::is_disabled_workflow(workflow.as_str()) {
            return Err(ServiceError::Validation(format!(
                "workflow {} is disabled",
                workflow.as_str()
            )));
        }
        let reference = match self.workflows.latest_visible(None, &workflow).await? {
            WorkflowLookup::Published(reference) => reference,
            WorkflowLookup::Unpublished(id) => {
                return Err(ServiceError::Unpublished(id.to_string()));
            }
            WorkflowLookup::NotFound => {
                return Err(ServiceError::not_found_named("workflow", workflow.as_str()));
            }
        };
        let now = OffsetDateTime::now_utc();
        let parent = self.load(project_id, spec.parent_id).await?;
        let mut task = TaskDAO::new(
            project_id,
            Some(parent.id),
            reference.workflow_id,
            reference.version,
            spec.title,
            now,
        );
        task.description = spec.description;
        // The description is what the assigned actor is told to do, and both batch paths
        // required it while dropping it: the row kept the empty string `TaskDAO::new`
        // starts with, so the caller's instruction was lost with no way to add it later.
        task.input = task_input(spec.input)?;
        let events = [
            DomainEvent::new(
                DomainEventKind::TaskCreated,
                task.id,
                Actor::System,
                json!({
                    "workflow": task.workflow,
                    "workflow_version": task.workflow_version,
                    "title": task.title,
                    "parent_id": task.parent_id,
                }),
            ),
            DomainEvent::new(
                DomainEventKind::ChildCreated,
                parent.id,
                Actor::System,
                json!({
                    "child_id": task.id,
                    "workflow": task.workflow,
                    "title": task.title,
                }),
            ),
        ];
        self.repository.insert(&task, &[], &events).await?;
        if let Err(error) = self.dispatcher.process(task.id, None).await {
            tracing::warn!(task_id = %task.id, error = %error, "task created but initialization failed");
        }
        self.get(project_id, task.id, TaskViewer::member(actor_id))
            .await
    }

    /// Create child tasks under `parent_id` in one logical batch. When
    /// `sequential` is true, each child depends on the previous one so only
    /// one group runs at a time.
    pub async fn create_task_with_dependencies(
        &self,
        project_id: Uuid,
        spec: NewTask,
        dependencies: Vec<Uuid>,
        actor_id: Uuid,
    ) -> Result<Task, ServiceError> {
        self.ensure_project_writable(project_id).await?;
        if spec.title.trim().is_empty() {
            return Err(ServiceError::Validation(
                "task title is required".to_string(),
            ));
        }
        if spec.description.trim().is_empty() {
            return Err(ServiceError::Validation(
                "task description is required".to_string(),
            ));
        }
        let workflow = WorkflowId::new(spec.workflow.trim());
        if foundry_domain::is_disabled_workflow(workflow.as_str()) {
            return Err(ServiceError::Validation(format!(
                "workflow {} is disabled",
                workflow.as_str()
            )));
        }
        let reference = match self.workflows.latest_visible(None, &workflow).await? {
            WorkflowLookup::Published(reference) => reference,
            WorkflowLookup::Unpublished(id) => {
                return Err(ServiceError::Unpublished(id.to_string()));
            }
            WorkflowLookup::NotFound => {
                return Err(ServiceError::not_found_named("workflow", workflow.as_str()));
            }
        };
        let now = time::OffsetDateTime::now_utc();
        let mut task = TaskDAO::new(
            project_id,
            Some(spec.parent_id),
            reference.workflow_id,
            reference.version,
            spec.title,
            now,
        );
        // The description is what the assigned actor is told to do, and both batch paths
        // required it while dropping it: the row kept the empty string `TaskDAO::new`
        // starts with, so the caller's instruction was lost with no way to add it later.
        task.description = spec.description;
        task.input = task_input(spec.input)?;
        let events = [
            DomainEvent::new(
                DomainEventKind::TaskCreated,
                task.id,
                Actor::System,
                json!({
                    "workflow": task.workflow,
                    "workflow_version": task.workflow_version,
                    "title": task.title,
                    "parent_id": task.parent_id,
                    "dependencies": dependencies,
                }),
            ),
            DomainEvent::new(
                DomainEventKind::ChildCreated,
                spec.parent_id,
                Actor::System,
                json!({
                    "child_id": task.id,
                    "workflow": task.workflow,
                    "title": task.title,
                }),
            ),
        ];
        self.repository
            .insert(&task, &dependencies, &events)
            .await?;
        if let Err(error) = self.dispatcher.process(task.id, None).await {
            tracing::warn!(
                task_id = %task.id,
                error = %error,
                "dependent task created but initialization failed"
            );
        }
        let _ = actor_id;
        let viewer = TaskViewer::member(actor_id);
        self.get(project_id, task.id, viewer).await
    }

    pub async fn spawn_children(
        &self,
        project_id: Uuid,
        parent_id: Uuid,
        tasks: Vec<SpawnTask>,
        sequential: bool,
        actor_id: Uuid,
    ) -> Result<Vec<Task>, ServiceError> {
        if tasks.is_empty() {
            return Ok(Vec::new());
        }
        self.ensure_project_writable(project_id).await?;
        let parent = self.load(project_id, parent_id).await?;
        let now = OffsetDateTime::now_utc();
        // The batch is one logical unit (`POST /tasks/{id}/children`), so every
        // item is validated before the first one is written: a title, workflow
        // or `depends_on` error halfway through used to leave the earlier
        // children created and dispatched, and the caller only got an error
        // with no way to learn what already exists.
        let mut prepared = Vec::with_capacity(tasks.len());
        for spec in tasks {
            if spec.title.trim().is_empty() {
                return Err(ServiceError::Validation(
                    "child task title is required".to_string(),
                ));
            }
            if spec.description.trim().is_empty() {
                return Err(ServiceError::Validation(
                    "child task description is required".to_string(),
                ));
            }
            let workflow = WorkflowId::new(spec.workflow.trim());
            // `spawn_children` is a creation entry like `create_task`, which refuses a
            // disabled workflow: the list means "no new instances", and `code_summary_group`
            // and `issue_triage` - exactly what a batch of work items targets - are on it.
            if foundry_domain::is_disabled_workflow(workflow.as_str()) {
                return Err(ServiceError::Validation(format!(
                    "workflow {} is disabled",
                    workflow.as_str()
                )));
            }
            let reference = match self.workflows.latest_visible(None, &workflow).await? {
                WorkflowLookup::Published(reference) => reference,
                WorkflowLookup::Unpublished(id) => {
                    return Err(ServiceError::Unpublished(id.to_string()));
                }
                WorkflowLookup::NotFound => {
                    return Err(ServiceError::not_found_named("workflow", workflow.as_str()));
                }
            };
            for dependency in &spec.depends_on {
                if *dependency >= prepared.len() {
                    return Err(ServiceError::Validation(format!(
                        "child task depends_on index {dependency} is not an earlier task"
                    )));
                }
            }
            // `input` is a free-form JSON value on the request, and `task_input` is the only
            // thing that says whether this runtime can read it. Checking it here keeps the
            // batch's promise: it used to be checked in the write loop below, so a scalar
            // `input` on item N left items 1..N-1 created and dispatched while the request
            // answered 422 with no way to learn what exists.
            let input = task_input(spec.input.clone())?;
            prepared.push((spec, reference, input));
        }

        let mut created: Vec<Uuid> = Vec::with_capacity(prepared.len());
        let mut previous: Option<Uuid> = None;
        for (index, (spec, reference, input)) in prepared.into_iter().enumerate() {
            let mut task = TaskDAO::new(
                project_id,
                Some(parent_id),
                reference.workflow_id,
                reference.version,
                spec.title,
                now,
            );
            // The description is what the assigned actor is told to do, and it is required
            // above; `spawn_children` dropped it while `create_task` stored it, so batch
            // children kept the empty string `TaskDAO::new` starts with and the caller's
            // instruction could never be recovered (there is no update path for it).
            task.description = spec.description;
            task.input = input;
            let mut dependencies = if sequential {
                previous.into_iter().collect::<Vec<_>>()
            } else {
                Vec::new()
            };
            for dependency_index in spec.depends_on {
                let dependency = created.get(dependency_index).ok_or_else(|| {
                    ServiceError::Validation(format!(
                        "child task depends_on index {dependency_index} is not an earlier task"
                    ))
                })?;
                dependencies.push(*dependency);
            }
            dependencies.sort_unstable();
            dependencies.dedup();
            let events = [
                DomainEvent::new(
                    DomainEventKind::TaskCreated,
                    task.id,
                    Actor::System,
                    json!({
                        "workflow": task.workflow,
                        "workflow_version": task.workflow_version,
                        "title": task.title,
                        "parent_id": task.parent_id,
                        "dependencies": dependencies,
                    }),
                ),
                DomainEvent::new(
                    DomainEventKind::ChildCreated,
                    parent.id,
                    Actor::System,
                    json!({
                        "child_id": task.id,
                        "workflow": task.workflow,
                        "title": task.title,
                    }),
                ),
            ];
            self.repository
                .insert(&task, &dependencies, &events)
                .await?;
            if let Err(error) = self.dispatcher.process(task.id, None).await {
                tracing::warn!(
                    task_id = %task.id,
                    error = %error,
                    "child task spawned but initialization failed"
                );
            }
            if index == 0 {
                tracing::info!(parent = %parent.id, child = %task.id, "child task spawned");
            }
            previous = Some(task.id);
            created.push(task.id);
        }
        // The parent Task is the dispatcher command partition; append the
        // child-created events there so its workflow sees them.
        // The answer is the caller's view, not the system view: `create_task` and
        // `create_task_with_dependencies` answer `TaskViewer::member(actor_id)`, and the system
        // view (`can_see_all`) returned every other actor's `work` and unredacted operations to
        // whoever could spawn a child - which only requires being an active actor of the parent.
        let mut views = Vec::with_capacity(created.len());
        for id in created {
            views.push(
                self.get(project_id, id, TaskViewer::member(actor_id))
                    .await?,
            );
        }
        // Each child was handed to `dispatcher.process` above; waking every ready task in every
        // project is the scheduler loop's job (`run_task_dispatcher`), not a side effect of one
        // HTTP request. Dropping the call also stops a full scan's cost and failure from being
        // hidden behind `let _ =` on the request's tail latency.
        Ok(views)
    }

    pub async fn comments(
        &self,
        project_id: Uuid,
        id: Uuid,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<TaskComment>, ServiceError> {
        self.load(project_id, id).await?;
        Ok(self
            .repository
            .comments(id, limit, offset)
            .await?
            .into_iter()
            .map(comment_view)
            .collect())
    }

    pub async fn history(
        &self,
        project_id: Uuid,
        id: Uuid,
        viewer: TaskViewer,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<TaskOperation>, ServiceError> {
        self.load(project_id, id).await?;
        Ok(self
            .repository
            .operations(id, limit, offset)
            .await?
            .into_iter()
            .map(|operation| redact_operation(operation, viewer))
            .collect())
    }

    async fn load(&self, project_id: Uuid, id: Uuid) -> Result<TaskDAO, ServiceError> {
        let task = self
            .repository
            .get(id)
            .await?
            .ok_or_else(|| ServiceError::not_found("task", id))?;
        if task.project_id != project_id {
            return Err(ServiceError::not_found("task", id));
        }
        Ok(task)
    }

    async fn view_row(
        &self,
        row: TaskListRow,
        viewer: TaskViewer,
        full: bool,
    ) -> Result<Task, ServiceError> {
        let TaskListRow {
            task,
            dependencies_ready,
        } = row;
        self.build(task, dependencies_ready, viewer, full).await
    }

    async fn view(
        &self,
        task: TaskDAO,
        viewer: TaskViewer,
        full: bool,
    ) -> Result<Task, ServiceError> {
        let dependencies = if full {
            self.repository.dependencies(task.id).await?
        } else {
            Vec::new()
        };
        let ready = if full {
            dependencies
                .iter()
                .all(|dependency| dependency.state.is_terminal())
        } else {
            true
        };
        self.build_with_dependencies(task, dependencies, ready, viewer, full)
            .await
    }

    async fn build(
        &self,
        task: TaskDAO,
        dependencies_ready: bool,
        viewer: TaskViewer,
        full: bool,
    ) -> Result<Task, ServiceError> {
        let dependencies = if full {
            self.repository.dependencies(task.id).await?
        } else {
            Vec::new()
        };
        self.build_with_dependencies(task, dependencies, dependencies_ready, viewer, full)
            .await
    }

    async fn build_with_dependencies(
        &self,
        task: TaskDAO,
        dependencies: Vec<TaskDependencyRow>,
        dependencies_ready: bool,
        viewer: TaskViewer,
        full: bool,
    ) -> Result<Task, ServiceError> {
        // A task can pin a `(workflow, version)` pair that no longer resolves: 0063 removed
        // `design_rework` with its published versions, and a version that was dropped leaves
        // every other reader of the pair without an answer. Answering that with
        // `ServiceError::Internal` failed the *whole* project's task list (and the task page)
        // for as long as those rows existed, which is what the repair migration cannot fix by
        // itself: setting `state = 'completed'` does not make the pair resolvable. The task is
        // shown instead: no roles and no operations, so nothing can be sent to it, and the
        // stage it names is kept as the record says.
        let workflow = self
            .workflows
            .pinned(&WorkflowVersionRef {
                workflow_id: task.workflow.clone(),
                version: task.workflow_version,
            })
            .await?;
        if workflow.is_none() {
            tracing::warn!(
                task_id = %task.id,
                workflow = %task.workflow,
                version = task.workflow_version,
                "task pins a workflow version that is not registered; showing it without operations"
            );
        }

        let actor_rows = self.repository.actors(task.id).await?;
        let allowed_operations = if task.state.is_terminal() || task.state == TaskState::Failed {
            Vec::new()
        } else {
            let stage = task.stage.as_ref().map(StageKey::as_str).unwrap_or("");
            let active_roles: BTreeSet<&str> = viewer
                .account_id
                .map(|account_id| {
                    actor_rows
                        .iter()
                        .filter(|actor| actor.account_id == account_id && actor.active)
                        .map(|actor| actor.role_key.as_str())
                        .collect()
                })
                .unwrap_or_default();
            workflow
                .as_ref()
                .and_then(|workflow| workflow.stage(stage))
                .map(|stage| {
                    stage
                        .operations
                        .iter()
                        .filter(|operation| {
                            operation
                                .roles
                                .iter()
                                .any(|role| active_roles.contains(role.as_str()))
                        })
                        .map(|operation| AllowedOperation {
                            name: OperationName::new(format!("{}:{}", stage.name, operation.name)),
                            display_name: operation.display_name.clone(),
                            description: operation.description.clone(),
                        })
                        .collect()
                })
                .unwrap_or_default()
        };
        let actors = visible_actors(actor_rows, viewer);
        let comments = if full {
            self.repository
                .comments(task.id, VIEW_LIMIT, 0)
                .await?
                .into_iter()
                .map(comment_view)
                .collect()
        } else {
            Vec::new()
        };
        let operations = if full {
            self.repository
                .operations(task.id, VIEW_LIMIT, 0)
                .await?
                .into_iter()
                .map(|operation| redact_operation(operation, viewer))
                .collect()
        } else {
            Vec::new()
        };

        Ok(Task {
            id: task.id,
            project_id: task.project_id,
            parent_id: task.parent_id,
            workflow: task.workflow,
            workflow_version: task.workflow_version,
            title: task.title,
            description: task.description,
            state: task.state,
            dispatch_state: TaskDispatchState::derive(task.state, dependencies_ready),
            stage: task.stage,
            result: task.result,
            input: task.input,
            created_at: task.created_at,
            updated_at: task.updated_at,
            completed_at: task.completed_at,
            dependencies: dependencies.into_iter().map(dependency_view).collect(),
            role_specs: workflow
                .as_ref()
                .map(|workflow| workflow.roles().to_vec())
                .unwrap_or_default(),
            actors,
            allowed_operations,
            comments,
            operations,
        })
    }
}

fn visible_actors(rows: Vec<TaskActorRow>, viewer: TaskViewer) -> Vec<TaskActor> {
    rows.into_iter()
        .filter_map(|row| {
            let own = Some(row.account_id) == viewer.account_id;
            if !viewer.can_see_all && !row.active && !own {
                return None;
            }
            let work = if viewer.can_see_all || own {
                row.work
            } else {
                None
            };
            Some(TaskActor {
                role_key: row.role_key,
                account_id: row.account_id,
                display_name: row.display_name,
                agent_definition_id: row.agent_definition_id,
                active: row.active,
                work,
            })
        })
        .collect()
}

fn dependency_view(row: TaskDependencyRow) -> TaskDependency {
    TaskDependency {
        task_id: row.task_id,
        title: row.title,
        state: row.state,
        result: row.result,
    }
}

fn comment_view(row: TaskCommentRow) -> TaskComment {
    TaskComment {
        id: row.id,
        author_account_id: row.author_account_id,
        author_display_name: row.author_display_name,
        author_kind: row.author_kind,
        body: row.body,
        created_at: row.created_at,
    }
}

fn redact_operation(mut operation: TaskOperation, viewer: TaskViewer) -> TaskOperation {
    if viewer.can_see_all {
        return operation;
    }
    let owner = operation
        .payload
        .get("account_id")
        .and_then(Value::as_str)
        .and_then(|id| Uuid::parse_str(id).ok());
    if owner != viewer.account_id
        && let Some(payload) = operation.payload.as_object_mut()
    {
        payload.remove("work");
    }
    operation
}

fn dispatch_error(error: TaskDispatchError) -> ServiceError {
    match error {
        TaskDispatchError::NotFound(id) => ServiceError::not_found("task", id),
        TaskDispatchError::Rejected(message) => ServiceError::Validation(message),
        TaskDispatchError::Forbidden(message) => ServiceError::Forbidden(message),
        TaskDispatchError::Conflict(message) => ServiceError::InvalidTransition(message),
        TaskDispatchError::Backend(message) => ServiceError::Internal(message),
    }
}

impl From<RepoError> for TaskDispatchError {
    fn from(error: RepoError) -> Self {
        match error {
            RepoError::NotFound => Self::NotFound(Uuid::nil()),
            RepoError::Conflict { expected, actual } => Self::Conflict(format!(
                "version conflict: expected {expected}, current is {actual}"
            )),
            RepoError::Duplicate(message) => Self::Conflict(message),
            RepoError::Invalid(message) => Self::Rejected(message),
            RepoError::Backend(message) => Self::Backend(message),
        }
    }
}

/// The Task operations exposed to the interface adapters.
#[async_trait::async_trait]
pub trait TaskUseCases: Send + Sync {
    /// Resolve the project that owns a task; the task itself never moves.
    async fn project_id(&self, id: Uuid) -> Result<Uuid, ServiceError>;

    async fn reevaluate_project(&self, project_id: Uuid) -> Result<usize, ServiceError>;

    async fn get(
        &self,
        project_id: Uuid,
        id: Uuid,
        viewer: TaskViewer,
    ) -> Result<Task, ServiceError>;

    async fn list(
        &self,
        project_id: Uuid,
        filter: TaskFilter,
        viewer: TaskViewer,
    ) -> Result<Vec<Task>, ServiceError>;

    async fn send_operation(
        &self,
        project_id: Uuid,
        id: Uuid,
        actor_id: Uuid,
        operation: OperationName,
        idempotency_key: String,
    ) -> Result<(), ServiceError>;

    /// Send a stage operation; the reserved operations are refused.
    async fn send_stage_operation(
        &self,
        project_id: Uuid,
        id: Uuid,
        actor_id: Uuid,
        operation: OperationName,
        idempotency_key: String,
    ) -> Result<(), ServiceError>;

    async fn add_comment(
        &self,
        project_id: Uuid,
        id: Uuid,
        author_account_id: Uuid,
        body: String,
        viewer: TaskViewer,
    ) -> Result<Task, ServiceError>;

    async fn comments(
        &self,
        project_id: Uuid,
        id: Uuid,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<TaskComment>, ServiceError>;

    async fn spawn_children(
        &self,
        project_id: Uuid,
        parent_id: Uuid,
        tasks: Vec<SpawnTask>,
        sequential: bool,
        actor_id: Uuid,
    ) -> Result<Vec<Task>, ServiceError>;

    async fn create_task(
        &self,
        project_id: Uuid,
        spec: NewTask,
        actor_id: Uuid,
    ) -> Result<Task, ServiceError>;

    async fn create_task_with_dependencies(
        &self,
        project_id: Uuid,
        spec: NewTask,
        dependencies: Vec<Uuid>,
        actor_id: Uuid,
    ) -> Result<Task, ServiceError>;

    async fn bind_actor(
        &self,
        project_id: Uuid,
        id: Uuid,
        role: foundry_domain::RoleKey,
        account_id: Uuid,
        bound_by: Uuid,
    ) -> Result<(), ServiceError>;

    async fn history(
        &self,
        project_id: Uuid,
        id: Uuid,
        viewer: TaskViewer,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<TaskOperation>, ServiceError>;
}

#[async_trait::async_trait]
impl TaskUseCases for TaskService {
    async fn project_id(&self, id: Uuid) -> Result<Uuid, ServiceError> {
        self.project_of(id).await
    }

    async fn reevaluate_project(&self, project_id: Uuid) -> Result<usize, ServiceError> {
        self.reevaluate_project(project_id).await
    }

    async fn get(
        &self,
        project_id: Uuid,
        id: Uuid,
        viewer: TaskViewer,
    ) -> Result<Task, ServiceError> {
        self.get(project_id, id, viewer).await
    }

    async fn list(
        &self,
        project_id: Uuid,
        filter: TaskFilter,
        viewer: TaskViewer,
    ) -> Result<Vec<Task>, ServiceError> {
        self.list(project_id, filter, viewer).await
    }

    async fn send_operation(
        &self,
        project_id: Uuid,
        id: Uuid,
        actor_id: Uuid,
        operation: OperationName,
        idempotency_key: String,
    ) -> Result<(), ServiceError> {
        self.send_operation(project_id, id, actor_id, operation, idempotency_key)
            .await
    }

    async fn send_stage_operation(
        &self,
        project_id: Uuid,
        id: Uuid,
        actor_id: Uuid,
        operation: OperationName,
        idempotency_key: String,
    ) -> Result<(), ServiceError> {
        self.send_stage_operation(project_id, id, actor_id, operation, idempotency_key)
            .await
    }

    async fn add_comment(
        &self,
        project_id: Uuid,
        id: Uuid,
        author_account_id: Uuid,
        body: String,
        viewer: TaskViewer,
    ) -> Result<Task, ServiceError> {
        self.add_comment(project_id, id, author_account_id, body, viewer)
            .await
    }

    async fn comments(
        &self,
        project_id: Uuid,
        id: Uuid,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<TaskComment>, ServiceError> {
        self.comments(project_id, id, limit, offset).await
    }

    async fn spawn_children(
        &self,
        project_id: Uuid,
        parent_id: Uuid,
        tasks: Vec<SpawnTask>,
        sequential: bool,
        actor_id: Uuid,
    ) -> Result<Vec<Task>, ServiceError> {
        self.spawn_children(project_id, parent_id, tasks, sequential, actor_id)
            .await
    }

    async fn create_task(
        &self,
        project_id: Uuid,
        spec: NewTask,
        actor_id: Uuid,
    ) -> Result<Task, ServiceError> {
        self.create_task(project_id, spec, actor_id).await
    }

    async fn create_task_with_dependencies(
        &self,
        project_id: Uuid,
        spec: NewTask,
        dependencies: Vec<Uuid>,
        actor_id: Uuid,
    ) -> Result<Task, ServiceError> {
        self.create_task_with_dependencies(project_id, spec, dependencies, actor_id)
            .await
    }

    async fn bind_actor(
        &self,
        project_id: Uuid,
        id: Uuid,
        role: foundry_domain::RoleKey,
        account_id: Uuid,
        bound_by: Uuid,
    ) -> Result<(), ServiceError> {
        self.bind_actor(project_id, id, role, account_id, bound_by)
            .await
    }

    async fn history(
        &self,
        project_id: Uuid,
        id: Uuid,
        viewer: TaskViewer,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<TaskOperation>, ServiceError> {
        self.history(project_id, id, viewer, limit, offset).await
    }
}
