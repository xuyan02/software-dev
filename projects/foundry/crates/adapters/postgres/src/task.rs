use crate::{
    DEPENDENCY_IN_ANOTHER_PROJECT, PARENT_IN_ANOTHER_PROJECT, PostgresStore, backend, enum_text,
    insert_issue_row, insert_task_link_row, map_write_error, parse_enum,
};
use async_trait::async_trait;
use foundry_app::{
    RepoError, TaskActorRow, TaskCommand, TaskCommentRow, TaskDependencyRow, TaskDispatchError,
    TaskDispatcher, TaskFilter, TaskListRow, TaskRepository, WorkflowCatalog,
};
use foundry_domain::{
    AccountKind, Actor, ChildState, DependencyState, DomainEvent, DomainEventKind, Issue,
    IssueKind, IssuePool, IssueSource, IssueSourceKind, IssueStatus, RoleKind, TaskActorDAO,
    TaskAggregate, TaskCommentDAO, TaskDAO, TaskError, TaskEvent, TaskIssueCreate, TaskLink,
    TaskLinkKind, TaskLinkRelation, TaskMutation, TaskOperation, TaskResult, TaskState,
    TaskWorkflow, TransitionEvidence, WorkflowId,
};
use serde_json::{Value, json};
use sqlx::postgres::PgPool;
use sqlx::{Postgres, Transaction};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use time::OffsetDateTime;
use uuid::Uuid;

const CONSUMER: &str = "task-workflow";

/// Row shape of the `tasks` table projection used by [`row_to_task`].
type TaskRow = (
    Uuid,
    Uuid,
    Option<Uuid>,
    String,
    i32,
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    Value,
    Value,
    Value,
    OffsetDateTime,
    OffsetDateTime,
    Option<OffsetDateTime>,
);

#[derive(sqlx::FromRow)]
struct TaskListSqlRow {
    id: Uuid,
    project_id: Uuid,
    parent_id: Option<Uuid>,
    workflow: String,
    workflow_version: i32,
    title: String,
    description: String,
    state: String,
    stage: Option<String>,
    result: Option<String>,
    stage_variables: Value,
    task_variables: Value,
    input: Value,
    created_at: OffsetDateTime,
    updated_at: OffsetDateTime,
    completed_at: Option<OffsetDateTime>,
    dependencies_ready: bool,
}

fn trigger_kinds() -> Vec<String> {
    [
        DomainEventKind::TaskCreated,
        DomainEventKind::OperationReceived,
        DomainEventKind::ActorBound,
        DomainEventKind::TaskStateChanged,
        DomainEventKind::ChildCreated,
        DomainEventKind::ChildStateChanged,
        DomainEventKind::DispatchRequested,
        DomainEventKind::TaskReevaluated,
    ]
    .into_iter()
    .map(|kind| enum_text(&kind))
    .collect::<Result<_, _>>()
    .unwrap_or_default()
}

#[async_trait]
impl TaskRepository for PostgresStore {
    async fn insert(
        &self,
        task: &TaskDAO,
        dependencies: &[Uuid],
        events: &[DomainEvent],
    ) -> Result<(), RepoError> {
        let mut tx = self.pool.begin().await.map_err(backend)?;
        check_task_references(&mut tx, task, dependencies).await?;
        insert_task(&mut tx, task).await?;
        for dependency in dependencies {
            insert_dependency(&mut tx, task.id, *dependency).await?;
        }
        append_events(&mut tx, task.project_id, events).await?;
        tx.commit().await.map_err(backend)?;
        Ok(())
    }

    async fn get(&self, id: Uuid) -> Result<Option<TaskDAO>, RepoError> {
        let row: Option<TaskRow> = sqlx::query_as(
            "select id, project_id, parent_id, workflow, workflow_version, title, description, \
             state, stage, result, stage_variables, task_variables, input, created_at, updated_at, completed_at \
             from tasks where id = $1",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await
        .map_err(backend)?;
        row.map(row_to_task).transpose()
    }

    async fn get_many(&self, ids: &[Uuid]) -> Result<Vec<TaskDAO>, RepoError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let rows: Vec<TaskRow> = sqlx::query_as(
            "select id, project_id, parent_id, workflow, workflow_version, title, description, \
             state, stage, result, stage_variables, task_variables, input, created_at, updated_at, completed_at \
             from tasks where id = any($1)",
        )
        .bind(ids)
        .fetch_all(&self.pool)
        .await
        .map_err(backend)?;
        rows.into_iter().map(row_to_task).collect()
    }

    async fn list(
        &self,
        project_id: Uuid,
        filter: TaskFilter,
    ) -> Result<Vec<TaskListRow>, RepoError> {
        let state = filter.state.map(TaskState::as_str);
        let dispatch_state = filter
            .dispatch_state
            .map(foundry_domain::TaskDispatchState::as_str);
        let rows: Vec<TaskListSqlRow> = sqlx::query_as(
            "select t.id, t.project_id, t.parent_id, t.workflow, t.workflow_version, t.title, \
             t.description, t.state, t.stage, t.result, t.stage_variables, t.task_variables, t.input, t.created_at, \
             t.updated_at, t.completed_at, t.dependencies_ready \
             from ( \
                 select t.id, t.project_id, t.parent_id, t.workflow, t.workflow_version, t.title, \
                 t.description, t.state, t.stage, t.result, t.stage_variables, t.task_variables, t.input, t.created_at, \
                 t.updated_at, \
                 t.completed_at, not exists ( \
                     select 1 from task_dependencies d \
                     join tasks dep on dep.id = d.depends_on_task_id \
                     where d.task_id = t.id and dep.state <> 'completed' \
                 ) as dependencies_ready \
                 from tasks t \
                 where t.project_id = $1 \
                   and ($2::text is null or t.state = $2) \
                   and ($3::uuid is null or t.parent_id = $3) \
                   and ($4::text is null or strpos(lower(t.title), lower($4)) > 0) \
                   and ($5::text is null or t.stage = $5) \
                   and ($6::text is null or exists ( \
                       select 1 from task_actors a \
                       where a.task_id = t.id and a.role_key = $6 \
                   )) \
                   and ($7::uuid is null or exists ( \
                       select 1 from task_actors a \
                       where a.task_id = t.id and a.account_id = $7 and a.active \
                   )) \
                   and ($9::text is null or t.workflow = $9) \
             ) t \
             where $8::text is null \
                or ($8 = 'closed' and t.state = 'completed') \
                or ($8 = 'failed' and t.state = 'failed') \
                or ($8 = 'running' and t.state = 'in_progress') \
                or ($8 = 'ready' and t.state = 'pending' and t.dependencies_ready) \
                or ($8 = 'blocked' and t.state = 'pending' and not t.dependencies_ready) \
             order by t.created_at \
             limit $10",
        )
        .bind(project_id)
        .bind(state)
        .bind(filter.parent_id)
        .bind(filter.text)
        .bind(filter.stage.as_ref().map(foundry_domain::StageKey::as_str))
        .bind(filter.role.as_ref().map(foundry_domain::RoleKey::as_str))
        .bind(filter.active_actor)
        .bind(dispatch_state)
        .bind(filter.workflow.as_ref().map(foundry_domain::WorkflowId::as_str))
        .bind(filter.limit.unwrap_or(100))
        .fetch_all(&self.pool)
        .await
        .map_err(backend)?;

        rows.into_iter()
            .map(|row| {
                let TaskListSqlRow {
                    id,
                    project_id,
                    parent_id,
                    workflow,
                    workflow_version,
                    title,
                    description,
                    state,
                    stage,
                    result,
                    stage_variables,
                    task_variables,
                    input,
                    created_at,
                    updated_at,
                    completed_at,
                    dependencies_ready,
                } = row;
                Ok(TaskListRow {
                    task: TaskDAO {
                        id,
                        project_id,
                        parent_id,
                        workflow: WorkflowId::new(workflow),
                        workflow_version: workflow_version.max(0) as u32,
                        title,
                        description,
                        state: parse_enum(&state)?,
                        stage: stage.map(foundry_domain::StageKey::new),
                        result: result.map(TaskResult::new),
                        stage_variables: serde_json::from_value(stage_variables)
                            .map_err(|error| RepoError::Backend(error.to_string()))?,
                        task_variables: serde_json::from_value(task_variables)
                            .map_err(|error| RepoError::Backend(error.to_string()))?,
                        input,
                        created_at,
                        updated_at,
                        completed_at,
                    },
                    dependencies_ready,
                })
            })
            .collect()
    }

    async fn dependencies(&self, task_id: Uuid) -> Result<Vec<TaskDependencyRow>, RepoError> {
        let rows: Vec<(Uuid, String, String, Option<String>)> = sqlx::query_as(
            "select d.depends_on_task_id, t.title, t.state, t.result \
             from task_dependencies d join tasks t on t.id = d.depends_on_task_id \
             where d.task_id = $1 order by d.depends_on_task_id",
        )
        .bind(task_id)
        .fetch_all(&self.pool)
        .await
        .map_err(backend)?;
        rows.into_iter()
            .map(|(task_id, title, state, result)| {
                Ok(TaskDependencyRow {
                    task_id,
                    title,
                    state: parse_enum(&state)?,
                    result: result.map(TaskResult::new),
                })
            })
            .collect()
    }

    async fn actors(&self, task_id: Uuid) -> Result<Vec<TaskActorRow>, RepoError> {
        let rows: Vec<(String, Uuid, String, Option<Uuid>, bool, Option<String>)> = sqlx::query_as(
            "select a.role_key, a.account_id, acc.display_name, \
                    (select d.id from agent_definitions d where d.account_id = a.account_id limit 1), \
                    a.active, a.work \
             from task_actors a join accounts acc on acc.id = a.account_id \
             where a.task_id = $1 order by a.active desc, a.role_key, acc.display_name",
        )
        .bind(task_id)
        .fetch_all(&self.pool)
        .await
        .map_err(backend)?;
        Ok(rows
            .into_iter()
            .map(
                |(role_key, account_id, display_name, agent_definition_id, active, work)| {
                    TaskActorRow {
                        role_key: foundry_domain::RoleKey::new(role_key),
                        account_id,
                        display_name,
                        agent_definition_id,
                        active,
                        work,
                    }
                },
            )
            .collect())
    }

    async fn actors_many(
        &self,
        ids: &[Uuid],
    ) -> Result<std::collections::HashMap<Uuid, Vec<TaskActorRow>>, RepoError> {
        if ids.is_empty() {
            return Ok(std::collections::HashMap::new());
        }
        // One query for the page: the list view used to run this join once per task, which is
        // `limit` round trips for a page that already came back as one.
        let rows: Vec<(Uuid, String, Uuid, String, Option<Uuid>, bool, Option<String>)> =
            sqlx::query_as(
                "select a.task_id, a.role_key, a.account_id, acc.display_name, \
                        (select d.id from agent_definitions d where d.account_id = a.account_id limit 1), \
                        a.active, a.work \
                 from task_actors a join accounts acc on acc.id = a.account_id \
                 where a.task_id = any($1) \
                 order by a.task_id, a.active desc, a.role_key, acc.display_name",
            )
            .bind(ids)
            .fetch_all(&self.pool)
            .await
            .map_err(backend)?;
        // Every requested id gets an entry, empty when the task has no actors yet: the caller
        // reads "present but empty" as answered, and "absent" as "ask again".
        let mut grouped: std::collections::HashMap<Uuid, Vec<TaskActorRow>> =
            ids.iter().map(|id| (*id, Vec::new())).collect();
        for (task_id, role_key, account_id, display_name, agent_definition_id, active, work) in rows
        {
            grouped.entry(task_id).or_default().push(TaskActorRow {
                role_key: foundry_domain::RoleKey::new(role_key),
                account_id,
                display_name,
                agent_definition_id,
                active,
                work,
            });
        }
        Ok(grouped)
    }

    async fn comments(
        &self,
        task_id: Uuid,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<TaskCommentRow>, RepoError> {
        let rows: Vec<(Uuid, Uuid, String, String, String, OffsetDateTime)> = sqlx::query_as(
            "select c.id, c.author_account_id, acc.display_name, acc.kind, c.body, c.created_at \
             from ( \
                 select * from task_comments where task_id = $1 \
                 order by created_at desc, id desc limit $2 offset $3 \
             ) c join accounts acc on acc.id = c.author_account_id \
             order by c.created_at, c.id",
        )
        .bind(task_id)
        .bind(limit)
        .bind(offset)
        .fetch_all(&self.pool)
        .await
        .map_err(backend)?;
        rows.into_iter()
            .map(
                |(id, author_account_id, author_display_name, kind, body, created_at)| {
                    Ok(TaskCommentRow {
                        id,
                        author_account_id,
                        author_display_name,
                        author_kind: parse_enum(&kind)?,
                        body,
                        created_at,
                    })
                },
            )
            .collect()
    }

    async fn operations(
        &self,
        task_id: Uuid,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<TaskOperation>, RepoError> {
        let rows: Vec<(Uuid, String, Value, Value, OffsetDateTime)> = sqlx::query_as(
            "select id, kind, actor, payload, occurred_at from events \
             where aggregate_id = $1 order by seq desc limit $2 offset $3",
        )
        .bind(task_id)
        .bind(limit)
        .bind(offset)
        .fetch_all(&self.pool)
        .await
        .map_err(backend)?;
        rows.into_iter()
            .map(|(id, kind, actor, payload, occurred_at)| {
                Ok(TaskOperation {
                    id,
                    kind: parse_enum(&kind)?,
                    actor: serde_json::from_value(actor)
                        .map_err(|error| RepoError::Backend(error.to_string()))?,
                    occurred_at,
                    payload,
                })
            })
            .collect()
    }

    async fn comments_many(
        &self,
        ids: &[Uuid],
        limit: i64,
        offset: i64,
    ) -> Result<std::collections::HashMap<Uuid, Vec<TaskCommentRow>>, RepoError> {
        let mut grouped: std::collections::HashMap<Uuid, Vec<TaskCommentRow>> =
            ids.iter().map(|id| (*id, Vec::new())).collect();
        if ids.is_empty() || limit <= 0 {
            return Ok(grouped);
        }
        // One query for the batch, with the same window `comments` takes per task: the page is
        // the `limit` comments ending `offset` rows before a task's newest one.
        let rows: Vec<(Uuid, Uuid, Uuid, String, String, String, OffsetDateTime)> = sqlx::query_as(
            "select c.id, c.task_id, c.author_account_id, acc.display_name, acc.kind, \
                        c.body, c.created_at \
                 from ( \
                     select *, row_number() over ( \
                         partition by task_id order by created_at desc, id desc \
                     ) as rn \
                     from task_comments where task_id = any($1) \
                 ) c join accounts acc on acc.id = c.author_account_id \
                 where c.rn > $3 and c.rn <= $3 + $2 \
                 order by c.task_id, c.created_at, c.id",
        )
        .bind(ids)
        .bind(limit)
        .bind(offset)
        .fetch_all(&self.pool)
        .await
        .map_err(backend)?;
        for (id, task_id, author_account_id, author_display_name, kind, body, created_at) in rows {
            grouped.entry(task_id).or_default().push(TaskCommentRow {
                id,
                author_account_id,
                author_display_name,
                author_kind: parse_enum(&kind)?,
                body,
                created_at,
            });
        }
        Ok(grouped)
    }

    async fn operations_many(
        &self,
        ids: &[Uuid],
        limit: i64,
        offset: i64,
    ) -> Result<std::collections::HashMap<Uuid, Vec<TaskOperation>>, RepoError> {
        let mut grouped: std::collections::HashMap<Uuid, Vec<TaskOperation>> =
            ids.iter().map(|id| (*id, Vec::new())).collect();
        if ids.is_empty() || limit <= 0 {
            return Ok(grouped);
        }
        let rows: Vec<(Uuid, Uuid, String, Value, Value, OffsetDateTime)> = sqlx::query_as(
            "select id, aggregate_id, kind, actor, payload, occurred_at from ( \
                 select id, aggregate_id, kind, actor, payload, occurred_at, \
                        row_number() over ( \
                            partition by aggregate_id order by seq desc \
                        ) as rn \
                 from events where aggregate_id = any($1) \
             ) e \
             where e.rn > $3 and e.rn <= $3 + $2 \
             order by e.aggregate_id, e.rn",
        )
        .bind(ids)
        .bind(limit)
        .bind(offset)
        .fetch_all(&self.pool)
        .await
        .map_err(backend)?;
        for (id, task_id, kind, actor, payload, occurred_at) in rows {
            grouped.entry(task_id).or_default().push(TaskOperation {
                id,
                kind: parse_enum(&kind)?,
                actor: serde_json::from_value(actor)
                    .map_err(|error| RepoError::Backend(error.to_string()))?,
                occurred_at,
                payload,
            });
        }
        Ok(grouped)
    }

    async fn add_comment(&self, comment: &TaskCommentDAO) -> Result<(), RepoError> {
        sqlx::query(
            "insert into task_comments (id, task_id, author_account_id, body, created_at) \
             values ($1, $2, $3, $4, $5)",
        )
        .bind(comment.id)
        .bind(comment.task_id)
        .bind(comment.author_account_id)
        .bind(&comment.body)
        .bind(comment.created_at)
        .execute(&self.pool)
        .await
        .map_err(map_write_error)?;
        Ok(())
    }
}

pub struct PostgresTaskDispatcher {
    pool: PgPool,
    workflows: Arc<dyn WorkflowCatalog>,
    /// Ready tasks already woken by this process.
    woken: Mutex<HashSet<Uuid>>,
}

impl PostgresTaskDispatcher {
    pub fn new(pool: PgPool, workflows: Arc<dyn WorkflowCatalog>) -> Self {
        Self {
            pool,
            workflows,
            woken: Mutex::new(HashSet::new()),
        }
    }

    /// The workflow reference a task is pinned to, read on its own connection.
    ///
    /// `process` needs the definition before it opens the transaction: resolving it
    /// through [`WorkflowCatalog::pinned`] on a cache miss is a query of its own, and
    /// running that inside the transaction would hold the task row (and the cursor row)
    /// while asking the pool for a second connection.
    async fn pinned_reference(
        &self,
        task_id: Uuid,
    ) -> Result<(WorkflowId, u32), TaskDispatchError> {
        let row: Option<(String, i32)> =
            sqlx::query_as("select workflow, workflow_version from tasks where id = $1")
                .bind(task_id)
                .fetch_optional(&self.pool)
                .await
                .map_err(db_error)?;
        match row {
            Some((workflow, version)) => {
                let version = u32::try_from(version).map_err(|_| {
                    TaskDispatchError::Rejected(format!(
                        "task {task_id} names workflow version {version}, which cannot be pinned"
                    ))
                })?;
                Ok((WorkflowId::new(workflow), version))
            }
            None => Err(TaskDispatchError::NotFound(task_id)),
        }
    }

    async fn pinned_workflow(
        &self,
        workflow: &WorkflowId,
        version: u32,
    ) -> Result<Arc<dyn TaskWorkflow>, TaskDispatchError> {
        self.workflows
            .pinned(&foundry_domain::WorkflowVersionRef {
                workflow_id: workflow.clone(),
                version,
            })
            .await
            .map_err(TaskDispatchError::from)?
            .ok_or_else(|| {
                TaskDispatchError::Rejected(format!(
                    "workflow {workflow} version {version} is not registered"
                ))
            })
    }
}

#[async_trait]
impl TaskDispatcher for PostgresTaskDispatcher {
    async fn process(
        &self,
        task_id: Uuid,
        command: Option<TaskCommand>,
    ) -> Result<(), TaskDispatchError> {
        let (mut pinned_id, mut pinned_version) = self.pinned_reference(task_id).await?;
        let mut workflow = self.pinned_workflow(&pinned_id, pinned_version).await?;
        let mut tx = self.pool.begin().await.map_err(db_error)?;
        let mut last_seq = lock_cursor(&mut tx, task_id).await?;
        let mut aggregate = match load_aggregate(&mut tx, task_id).await {
            Ok(aggregate) => aggregate,
            Err(RepoError::NotFound) => return Err(TaskDispatchError::NotFound(task_id)),
            Err(error) => return Err(error.into()),
        };

        if let Some(command) = command {
            self.apply_command(&mut tx, &mut aggregate, command).await?;
        }

        let kinds = trigger_kinds();
        loop {
            let rows: Vec<(i64, String, Value, OffsetDateTime)> = sqlx::query_as(
                "select seq, kind, payload, occurred_at from events \
                 where aggregate_id = $1 and seq > $2 and kind = any($3) \
                 order by seq limit 100",
            )
            .bind(task_id)
            .bind(last_seq)
            .bind(&kinds)
            .fetch_all(&mut *tx)
            .await
            .map_err(db_error)?;
            if rows.is_empty() {
                if self
                    .try_auto_approve_human_review(&mut tx, &mut aggregate)
                    .await?
                {
                    continue;
                }
                break;
            }

            for (seq, kind, payload, _occurred_at) in rows {
                let kind: DomainEventKind = parse_enum(&kind).map_err(TaskDispatchError::from)?;
                let event = TaskEvent::from_parts(kind, &payload).map_err(task_error)?;
                // The row read before the transaction named the definition; a task's pinned
                // version does not move, so this only re-resolves if the row changed between
                // that read and the locked load.
                if pinned_id != aggregate.task.workflow
                    || pinned_version != aggregate.task.workflow_version
                {
                    pinned_id = aggregate.task.workflow.clone();
                    pinned_version = aggregate.task.workflow_version;
                    workflow = self.pinned_workflow(&pinned_id, pinned_version).await?;
                }

                let TaskAggregate {
                    task,
                    actors,
                    dependencies,
                    mut children,
                } = aggregate;
                let mutation = foundry_domain::apply(
                    &*workflow,
                    TaskAggregate {
                        task,
                        actors,
                        dependencies,
                        children: std::mem::take(&mut children),
                    },
                    event,
                    Some(&mut *tx),
                    OffsetDateTime::now_utc(),
                )
                .await
                .map_err(task_error)?;

                persist_mutation(&mut tx, &mutation).await?;
                children.extend(mutation.children.iter().map(|child| ChildState {
                    task_id: child.task.id,
                    workflow: child.task.workflow.clone(),
                    state: child.task.state,
                    result: child.task.result.clone(),
                }));
                aggregate = TaskAggregate {
                    task: mutation.task,
                    actors: mutation.actors,
                    dependencies: mutation.dependencies,
                    children,
                };
                last_seq = seq;
            }
        }

        sqlx::query(
            "update event_consumer_cursors set last_seq = $2, updated_at = now() \
             where consumer_id = $1 and partition_key = $3",
        )
        .bind(CONSUMER)
        .bind(last_seq)
        .bind(task_id.to_string())
        .execute(&mut *tx)
        .await
        .map_err(db_error)?;
        tx.commit().await.map_err(db_error)?;
        Ok(())
    }

    async fn dispatch_ready(&self) -> Result<usize, TaskDispatchError> {
        let ready: Vec<(Uuid, Uuid)> = sqlx::query_as(
            "select t.id, t.project_id from tasks t \
             where t.state = 'pending' \
               and not exists ( \
                   select 1 from task_dependencies d join tasks dep on dep.id = d.depends_on_task_id \
                   where d.task_id = t.id and dep.state <> 'completed' \
               ) \
             order by t.created_at",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(db_error)?;

        let ready_ids: HashSet<Uuid> = ready.iter().map(|(id, _)| *id).collect();
        let pending: Vec<(Uuid, Uuid)> = {
            let mut woken = self.woken.lock().expect("lock poisoned");
            woken.retain(|id| ready_ids.contains(id));
            ready
                .into_iter()
                .filter(|(id, _)| !woken.contains(id))
                .collect()
        };
        if pending.is_empty() {
            return Ok(0);
        }

        let mut tx = self.pool.begin().await.map_err(db_error)?;
        for (id, project_id) in &pending {
            let event = DomainEvent::new(
                DomainEventKind::DispatchRequested,
                *id,
                Actor::System,
                json!({}),
            );
            append_events(&mut tx, *project_id, &[event]).await?;
        }
        tx.commit().await.map_err(db_error)?;
        self.woken
            .lock()
            .expect("lock poisoned")
            .extend(pending.iter().map(|(id, _)| *id));
        Ok(pending.len())
    }

    async fn process_pending(&self, limit: i64) -> Result<usize, TaskDispatchError> {
        let kinds = trigger_kinds();
        let ids: Vec<Uuid> = sqlx::query_scalar(
            "select distinct e.aggregate_id from events e \
             left join event_consumer_cursors c \
               on c.consumer_id = $1 and c.partition_key = e.aggregate_id::text \
             where e.kind = any($2) and e.seq > coalesce(c.last_seq, 0) \
             order by e.aggregate_id limit $3",
        )
        .bind(CONSUMER)
        .bind(&kinds)
        .bind(limit)
        .fetch_all(&self.pool)
        .await
        .map_err(db_error)?;

        let mut processed = 0;
        for id in ids {
            match self.process(id, None).await {
                Ok(()) => processed += 1,
                Err(TaskDispatchError::NotFound(_)) => {}
                Err(error) => {
                    // A partition whose event cannot be applied keeps its cursor, so it is
                    // selected again first on every tick. Returning the error here - the
                    // caller only logs it and polls again - meant every partition after it
                    // in the ordered batch never advanced, so one bad task stopped the
                    // dispatcher for all of them.
                    tracing::warn!(
                        task_id = %id,
                        error = %error,
                        "task partition failed; the rest of the batch continues"
                    );
                }
            }
        }
        Ok(processed)
    }
}

/// Pick the operation a human would click on the current stage when
/// `skip_human_review` is enabled. Only stages whose active roles are all human
/// qualify.
///
/// The caller decides how to execute it: operations that move an Arche branch
/// (`merge`) must go through the merge-request service, everything else can be
/// sent to the workflow directly.
fn auto_approval_operation(
    workflow: &dyn TaskWorkflow,
    task: &TaskDAO,
) -> Option<(foundry_domain::OperationName, Vec<String>)> {
    let stage_name = task.stage.as_ref().map(|stage| stage.as_str())?;
    let stage = workflow.stage(stage_name)?;
    if stage.active_roles.is_empty() {
        return None;
    }
    let humanish = |role: &str| {
        workflow
            .roles()
            .iter()
            .find(|spec| spec.name == role)
            .is_some_and(|spec| spec.kind == RoleKind::Human)
    };
    if !stage.active_roles.iter().all(|role| humanish(role)) {
        return None;
    }
    // Prefer an explicit approval operation; several legacy design flows use
    // `merge` as the positive human decision.
    let approval = stage
        .operations
        .iter()
        .find(|operation| operation.name == "approved")
        .or_else(|| {
            stage
                .operations
                .iter()
                .find(|operation| operation.name == "approve")
        })
        .or_else(|| {
            stage
                .operations
                .iter()
                .find(|operation| operation.name.ends_with("approved"))
        })
        .or_else(|| {
            stage
                .operations
                .iter()
                .find(|operation| operation.name == "merge")
        })?;
    if approval.roles.is_empty() || !approval.roles.iter().all(|role| humanish(role)) {
        return None;
    }
    Some((
        foundry_domain::OperationName::new(format!("{stage_name}:{}", approval.name)),
        approval.roles.clone(),
    ))
}

/// A human `merge` decision is executed by the merge-request service because
/// only that service can move the target branch. The task engine defers it.
fn needs_merge_request_service(operation: &foundry_domain::OperationName) -> bool {
    operation
        .as_str()
        .rsplit_once(':')
        .map(|(_, name)| name)
        .unwrap_or(operation.as_str())
        == foundry_domain::ARCHE_MERGE_OPERATION
}

impl PostgresTaskDispatcher {
    /// When `skip_human_review` is enabled, supply the human decision for the
    /// current stage once. A plain approval is sent to the workflow directly.
    /// A `merge` decision on a task with an Arche merge request is left to the
    /// merge-request service, which approves and fast-forwards the branch
    /// before sending the same operation.
    async fn try_auto_approve_human_review(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        aggregate: &mut TaskAggregate,
    ) -> Result<bool, TaskDispatchError> {
        if aggregate.task.state.is_terminal() {
            return Ok(false);
        }
        let skip_human_review: Option<bool> =
            sqlx::query_scalar("select skip_human_review from projects where id = $1")
                .bind(aggregate.task.project_id)
                .fetch_optional(&mut **tx)
                .await
                .map_err(db_error)?;
        if !skip_human_review.unwrap_or(false) {
            return Ok(false);
        }
        let Some(stage_name) = aggregate.task.stage.as_ref().map(|stage| stage.to_string()) else {
            return Ok(false);
        };
        let workflow = self
            .workflows
            .pinned(&foundry_domain::WorkflowVersionRef {
                workflow_id: aggregate.task.workflow.clone(),
                version: aggregate.task.workflow_version,
            })
            .await
            .map_err(TaskDispatchError::from)?
            .ok_or_else(|| {
                TaskDispatchError::Rejected(format!(
                    "workflow {} version {} is not registered",
                    aggregate.task.workflow, aggregate.task.workflow_version
                ))
            })?;
        let Some((operation, approval_roles)) =
            auto_approval_operation(&*workflow, &aggregate.task)
        else {
            return Ok(false);
        };
        // A `merge` decision moves an Arche branch. That side effect belongs to
        // the merge-request service: it creates the request when missing,
        // approves it, fast-forwards the target branch and only then sends this
        // operation. Sending it here would advance the workflow without
        // merging, so always leave it to that service.
        if needs_merge_request_service(&operation) {
            return Ok(false);
        }
        let assigned = aggregate
            .actors
            .iter()
            .find(|actor| {
                actor.active
                    && approval_roles
                        .iter()
                        .any(|role| role == actor.role_key.as_str())
            })
            .map(|actor| actor.account_id);
        let actor_id = match assigned {
            Some(account_id) => account_id,
            None => {
                // As a fallback, the project owner stands in for the absent human
                // assignee. The owner chose the skip setting, so the approval is
                // attributable to them - but the operation is only allowed from an actor
                // of the approval role (`authorize_operation` accepts an `account_id`
                // that is an `active` actor whose `role_key` the operation lists), so the
                // owner is bound to that role here. Without this row the operation this
                // function sends is refused as `Unauthorized`, the whole partition rolls
                // back - including the stage change that brought the task here - and the
                // same events are retried for as long as the task exists.
                let owner: Option<Uuid> = sqlx::query_scalar(
                    "select pm.account_id from project_members pm \
                     join accounts a on a.id = pm.account_id \
                     where pm.project_id = $1 and pm.role = 'owner' \
                       and a.kind = 'human' and a.status = 'active' \
                     order by pm.added_at, pm.account_id limit 1",
                )
                .bind(aggregate.task.project_id)
                .fetch_optional(&mut **tx)
                .await
                .map_err(db_error)?;
                let Some(owner) = owner else {
                    return Ok(false);
                };
                let Some(role_key) = approval_roles.first() else {
                    return Ok(false);
                };
                // The fallback may only stand in for a role that has no assignee at all. A
                // row that exists but is currently `active = false` (the stage rolled over, so
                // `activate_roles` deactivated the role) is still a person's assignment:
                // overwriting `account_id` with the owner lost the reviewer the task was
                // assigned to, permanently, and silently. Hand the round back to that person
                // instead.
                let bound: Option<Uuid> = sqlx::query_scalar(
                    "select account_id from task_actors where task_id = $1 and role_key = $2",
                )
                .bind(aggregate.task.id)
                .bind(role_key)
                .fetch_optional(&mut **tx)
                .await
                .map_err(db_error)?;
                if bound.is_some() {
                    return Ok(false);
                }
                sqlx::query(
                    "insert into task_actors (task_id, role_key, account_id, active, work) \
                     values ($1, $2, $3, true, null) \
                     on conflict (task_id, role_key) do nothing",
                )
                .bind(aggregate.task.id)
                .bind(role_key)
                .bind(owner)
                .execute(&mut **tx)
                .await
                .map_err(db_error)?;
                // The in-memory aggregate is what `foundry_domain::apply` authorizes against:
                // `authorize_operation` looks at `actors`, not at the database. Writing only
                // the row left the aggregate without the binding, so the operation this
                // function sends was refused as `Unauthorized`, the transaction rolled back
                // (row included) and the same events were retried for ever.
                aggregate.actors.push(foundry_domain::TaskActorDAO {
                    task_id: aggregate.task.id,
                    role_key: foundry_domain::RoleKey::new(role_key.clone()),
                    account_id: owner,
                    active: true,
                    work: None,
                });
                owner
            }
        };
        let Some(Actor::Human { .. }) = load_actor(tx, actor_id).await? else {
            return Ok(false);
        };
        let key = format!(
            "auto-approve:{}:{}:{}",
            aggregate.task.id,
            aggregate.task.workflow_version,
            aggregate.task.updated_at.unix_timestamp_nanos()
        );
        let duplicate: Option<i32> = sqlx::query_scalar(
            "select 1 from task_operations where task_id = $1 and idempotency_key = $2",
        )
        .bind(aggregate.task.id)
        .bind(&key)
        .fetch_optional(&mut **tx)
        .await
        .map_err(db_error)?;
        if duplicate.is_some() {
            return Ok(false);
        }
        self.apply_command(
            tx,
            aggregate,
            TaskCommand::SendOperation {
                actor_id,
                operation: operation.clone(),
                idempotency_key: key,
            },
        )
        .await?;
        tracing::info!(
            task_id = %aggregate.task.id,
            stage = %stage_name,
            operation = %operation.as_str(),
            "human review auto-approved by skip_human_review"
        );
        Ok(true)
    }

    async fn apply_command(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        aggregate: &mut TaskAggregate,
        command: TaskCommand,
    ) -> Result<(), TaskDispatchError> {
        match command {
            TaskCommand::SendOperation {
                actor_id,
                operation,
                idempotency_key,
            } => {
                let duplicate: Option<i32> = sqlx::query_scalar(
                    "select 1 from task_operations where task_id = $1 and idempotency_key = $2",
                )
                .bind(aggregate.task.id)
                .bind(&idempotency_key)
                .fetch_optional(&mut **tx)
                .await
                .map_err(db_error)?;
                if duplicate.is_some() {
                    return Ok(());
                }
                if aggregate.task.state.is_terminal() {
                    return Err(TaskDispatchError::Rejected(
                        "completed tasks accept no operation".to_string(),
                    ));
                }

                let actor = load_actor(tx, actor_id)
                    .await?
                    .ok_or_else(|| TaskDispatchError::Forbidden("unknown actor".to_string()))?;
                sqlx::query(
                    "insert into task_operations \
                     (id, task_id, operation, actor_id, idempotency_key, created_at) \
                     values ($1, $2, $3, $4, $5, $6)",
                )
                .bind(Uuid::now_v7())
                .bind(aggregate.task.id)
                .bind(operation.as_str())
                .bind(actor_id)
                .bind(&idempotency_key)
                .bind(OffsetDateTime::now_utc())
                .execute(&mut **tx)
                .await
                .map_err(map_write_error)?;

                let event = DomainEvent::new(
                    DomainEventKind::OperationReceived,
                    aggregate.task.id,
                    actor,
                    json!({
                        "operation": operation,
                        "actor_id": actor_id,
                        "idempotency_key": idempotency_key,
                    }),
                );
                append_events(tx, aggregate.task.project_id, &[event]).await?;
            }
            TaskCommand::BindActor {
                role,
                account_id,
                bound_by,
            } => {
                if aggregate.task.state.is_terminal() {
                    return Err(TaskDispatchError::Rejected(
                        "completed tasks accept no role members".to_string(),
                    ));
                }
                let workflow = self
                    .workflows
                    .pinned(&foundry_domain::WorkflowVersionRef {
                        workflow_id: aggregate.task.workflow.clone(),
                        version: aggregate.task.workflow_version,
                    })
                    .await
                    .map_err(TaskDispatchError::from)?
                    .ok_or_else(|| {
                        TaskDispatchError::Rejected(format!(
                            "workflow {} version {} is not registered",
                            aggregate.task.workflow, aggregate.task.workflow_version
                        ))
                    })?;
                if workflow
                    .roles()
                    .iter()
                    .all(|spec| spec.name != role.as_str())
                {
                    return Err(TaskDispatchError::Rejected(format!(
                        "workflow {} has no role {role}",
                        aggregate.task.workflow
                    )));
                }
                let existing: Option<Uuid> = sqlx::query_scalar(
                    "select account_id from task_actors \
                     where task_id = $1 and role_key = $2",
                )
                .bind(aggregate.task.id)
                .bind(role.as_str())
                .fetch_optional(&mut **tx)
                .await
                .map_err(map_write_error)?;
                if let Some(existing) = existing {
                    if existing == account_id {
                        return Ok(());
                    }
                    return Err(TaskDispatchError::Rejected(format!(
                        "role {role} already has an actor"
                    )));
                }

                let actor = load_actor(tx, bound_by).await?.unwrap_or(Actor::System);
                // `task_actors_one_per_role` (0059) makes the role the conflict
                // target; `do nothing` would let a concurrent bind win the race
                // and report success while this account never became the actor.
                let inserted = insert_task_actor(
                    tx,
                    aggregate.task.id,
                    role.as_str(),
                    account_id,
                    false,
                    None,
                    TaskActorConflict::Update,
                )
                .await?;
                if inserted == 0 {
                    return Ok(());
                }

                let event = DomainEvent::new(
                    DomainEventKind::ActorBound,
                    aggregate.task.id,
                    actor,
                    json!({ "role": role, "account_id": account_id }),
                );
                append_events(tx, aggregate.task.project_id, &[event]).await?;
                aggregate.actors.push(TaskActorDAO {
                    task_id: aggregate.task.id,
                    role_key: role,
                    account_id,
                    active: false,
                    work: None,
                });
            }
            TaskCommand::Reevaluate => {
                if aggregate.task.state != TaskState::InProgress {
                    return Ok(());
                }
                let event = DomainEvent::new(
                    DomainEventKind::TaskReevaluated,
                    aggregate.task.id,
                    Actor::System,
                    json!({}),
                );
                append_events(tx, aggregate.task.project_id, &[event]).await?;
            }
        }
        Ok(())
    }
}

async fn lock_cursor(
    tx: &mut Transaction<'_, Postgres>,
    task_id: Uuid,
) -> Result<i64, TaskDispatchError> {
    let partition_key = task_id.to_string();
    sqlx::query(
        "insert into event_consumer_cursors (consumer_id, partition_key) values ($1, $2) \
         on conflict do nothing",
    )
    .bind(CONSUMER)
    .bind(&partition_key)
    .execute(&mut **tx)
    .await
    .map_err(db_error)?;
    sqlx::query_scalar(
        "select last_seq from event_consumer_cursors \
         where consumer_id = $1 and partition_key = $2 for update",
    )
    .bind(CONSUMER)
    .bind(&partition_key)
    .fetch_one(&mut **tx)
    .await
    .map_err(db_error)
}

async fn load_aggregate(
    tx: &mut Transaction<'_, Postgres>,
    task_id: Uuid,
) -> Result<TaskAggregate, RepoError> {
    let row: Option<TaskRow> = sqlx::query_as(
        "select id, project_id, parent_id, workflow, workflow_version, title, description, \
         state, stage, result, stage_variables, task_variables, input, created_at, updated_at, completed_at \
         from tasks where id = $1 for update",
    )
    .bind(task_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(backend)?;
    let task = row
        .map(row_to_task)
        .transpose()?
        .ok_or(RepoError::NotFound)?;

    let dependency_rows: Vec<(Uuid, String, Option<String>)> = sqlx::query_as(
        "select d.depends_on_task_id, t.state, t.result \
         from task_dependencies d join tasks t on t.id = d.depends_on_task_id \
         where d.task_id = $1",
    )
    .bind(task_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(backend)?;
    let dependencies = dependency_rows
        .into_iter()
        .map(|(task_id, state, result)| {
            Ok(DependencyState {
                task_id,
                state: parse_enum(&state)?,
                result: result.map(TaskResult::new),
            })
        })
        .collect::<Result<Vec<_>, RepoError>>()?;

    let children: Vec<ChildState> = sqlx::query_as::<_, (Uuid, String, String, Option<String>)>(
        "select id, workflow, state, result from tasks where parent_id = $1",
    )
    .bind(task_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(backend)?
    .into_iter()
    .map(|(task_id, workflow, state, result)| {
        Ok(ChildState {
            task_id,
            workflow: WorkflowId::new(workflow),
            state: parse_enum(&state)?,
            result: result.map(TaskResult::new),
        })
    })
    .collect::<Result<Vec<_>, RepoError>>()?;

    let actor_rows: Vec<(String, Uuid, bool, Option<String>)> = sqlx::query_as(
        "select role_key, account_id, active, work from task_actors where task_id = $1",
    )
    .bind(task_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(backend)?;
    let actors = actor_rows
        .into_iter()
        .map(|(role_key, account_id, active, work)| TaskActorDAO {
            task_id,
            role_key: foundry_domain::RoleKey::new(role_key),
            account_id,
            active,
            work,
        })
        .collect();

    Ok(TaskAggregate {
        task,
        actors,
        dependencies,
        children,
    })
}

async fn persist_mutation(
    tx: &mut Transaction<'_, Postgres>,
    mutation: &TaskMutation,
) -> Result<(), RepoError> {
    sqlx::query(
        "update tasks set state = $2, stage = $3, result = $4, stage_variables = $5, \
         task_variables = $6, completed_at = $7, updated_at = $8 where id = $1",
    )
    .bind(mutation.task.id)
    .bind(mutation.task.state.as_str())
    .bind(
        mutation
            .task
            .stage
            .as_ref()
            .map(foundry_domain::StageKey::as_str),
    )
    .bind(mutation.task.result.as_ref().map(TaskResult::as_str))
    .bind(
        serde_json::to_value(&mutation.task.stage_variables)
            .map_err(|error| RepoError::Backend(error.to_string()))?,
    )
    .bind(
        serde_json::to_value(&mutation.task.task_variables)
            .map_err(|error| RepoError::Backend(error.to_string()))?,
    )
    .bind(mutation.task.completed_at)
    .bind(mutation.task.updated_at)
    .execute(&mut **tx)
    .await
    .map_err(map_write_error)?;

    for actor in &mutation.actors {
        sqlx::query(
            "update task_actors set active = $4, work = $5 \
             where task_id = $1 and role_key = $2 and account_id = $3",
        )
        .bind(actor.task_id)
        .bind(actor.role_key.as_str())
        .bind(actor.account_id)
        .bind(actor.active)
        .bind(&actor.work)
        .execute(&mut **tx)
        .await
        .map_err(map_write_error)?;
    }

    for child in &mutation.children {
        let version =
            resolve_child_version(tx, &mutation.task.workflow, &child.task.workflow).await?;
        let mut child_task = child.task.clone();
        child_task.workflow_version = version;
        insert_task(tx, &child_task).await?;
        for dependency in &child.dependencies {
            insert_dependency(tx, child.task.id, *dependency).await?;
        }
    }

    persist_created_issues(tx, &mutation.task, &mutation.issues).await?;
    append_events(tx, mutation.task.project_id, &mutation.events).await
}

async fn persist_created_issues(
    tx: &mut Transaction<'_, Postgres>,
    task: &TaskDAO,
    issues: &[TaskIssueCreate],
) -> Result<(), RepoError> {
    for spec in issues {
        let kind = IssueKind::parse(&spec.kind)
            .ok_or_else(|| RepoError::Invalid(format!("unknown issue kind {:?}", spec.kind)))?;
        let relation = TaskLinkRelation::parse(&spec.relation).ok_or_else(|| {
            RepoError::Invalid(format!("unknown link relation {:?}", spec.relation))
        })?;
        let mut issue = Issue::new(
            task.project_id,
            spec.title.clone(),
            spec.description.clone(),
            kind,
            IssueSource {
                kind: IssueSourceKind::Internal,
                reference: Some(format!("{}:{}", task.workflow.as_str(), task.id)),
            },
            Actor::System,
        )
        .map_err(|error| RepoError::Invalid(error.to_string()))?;
        if let Some(pool) = &spec.pool {
            let pool = IssuePool::parse(pool)
                .ok_or_else(|| RepoError::Invalid(format!("unknown issue pool {pool:?}")))?;
            issue
                .transition_to(
                    IssueStatus::Pooled,
                    &Actor::System,
                    TransitionEvidence {
                        resolution: None,
                        duplicate_of: None,
                        pool: Some(pool),
                    },
                )
                .map_err(|error| RepoError::Invalid(error.to_string()))?;
        }
        insert_issue_row(tx, &issue).await?;
        let link = TaskLink {
            id: Uuid::now_v7(),
            task_id: spec.link_task_id.unwrap_or(task.id),
            kind: TaskLinkKind::Issue,
            target_id: Some(issue.id),
            url: None,
            title: issue.title.clone(),
            relation,
            active: true,
            created_by: Actor::System,
            created_at: OffsetDateTime::now_utc(),
            metadata: json!({}),
        };
        insert_task_link_row(tx, &link).await?;
    }
    Ok(())
}

/// Resolve a child workflow in the parent definition owner's scope.
///
/// Published versions are immutable, so the latest version is the highest
/// version number. The lookup shares the dispatcher transaction and therefore
/// sees the same catalog as the insert.
async fn resolve_child_version(
    tx: &mut Transaction<'_, Postgres>,
    parent: &WorkflowId,
    child: &WorkflowId,
) -> Result<u32, RepoError> {
    if foundry_domain::task::definition::files::contains(parent.as_str()) {
        if let Some(child) = foundry_domain::task::definition::files::latest(child.as_str()) {
            return Ok(child.version);
        }
        let version: Option<i32> = sqlx::query_scalar(
            "select max(v.version) from workflow_versions v \
             join workflow_definitions d on d.id = v.workflow_id \
             where v.workflow_id = $1 and d.owner_account_id is null",
        )
        .bind(child.as_str())
        .fetch_one(&mut **tx)
        .await
        .map_err(backend)?;
        return version
            .filter(|version| *version > 0)
            .map(|version| version as u32)
            .ok_or_else(|| {
                RepoError::Backend(format!(
                    "child workflow {} has no published version in the parent scope",
                    child
                ))
            });
    }

    let owner: Option<Option<Uuid>> =
        sqlx::query_scalar("select owner_account_id from workflow_definitions where id = $1")
            .bind(parent.as_str())
            .fetch_optional(&mut **tx)
            .await
            .map_err(backend)?;
    let owner = owner
        .ok_or_else(|| RepoError::Backend(format!("parent workflow {} is not defined", parent)))?;
    let version: Option<i32> = sqlx::query_scalar(
        "select max(v.version) from workflow_versions v \
         join workflow_definitions d on d.id = v.workflow_id \
         where v.workflow_id = $1 \
           and (d.owner_account_id is null or ($2::uuid is not null and d.owner_account_id = $2))",
    )
    .bind(child.as_str())
    .bind(owner)
    .fetch_one(&mut **tx)
    .await
    .map_err(backend)?;
    version
        .filter(|version| *version > 0)
        .map(|version| version as u32)
        .ok_or_else(|| {
            RepoError::Backend(format!(
                "child workflow {} has no published version in the parent scope",
                child
            ))
        })
}

/// How a write to `task_actors` reacts when the task already has an actor for
/// the role (`task_actors_one_per_role`, 0059).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TaskActorConflict {
    /// Leave the existing row alone; the write reports 0 rows affected.
    Reject,
    /// Replace the bound account and its `active` flag.
    Update,
}

/// The single `insert into task_actors` statement.
///
/// Three call sites write this table (bind actor, assign agent, create the
/// actors of a new merge-request task); they keep their own conflict policy but
/// share the column list and bind order.
pub(crate) async fn insert_task_actor(
    tx: &mut Transaction<'_, Postgres>,
    task_id: Uuid,
    role_key: &str,
    account_id: Uuid,
    active: bool,
    work: Option<&str>,
    conflict: TaskActorConflict,
) -> Result<u64, RepoError> {
    let sql = match conflict {
        TaskActorConflict::Reject => {
            "insert into task_actors (task_id, role_key, account_id, active, work) \
             values ($1, $2, $3, $4, $5)"
        }
        TaskActorConflict::Update => {
            "insert into task_actors (task_id, role_key, account_id, active, work) \
             values ($1, $2, $3, $4, $5) \
             on conflict (task_id, role_key) do update set \
               account_id = excluded.account_id, active = excluded.active"
        }
    };
    let result = sqlx::query(sql)
        .bind(task_id)
        .bind(role_key)
        .bind(account_id)
        .bind(active)
        .bind(work)
        .execute(&mut **tx)
        .await
        .map_err(map_write_error)?;
    Ok(result.rows_affected())
}

pub(crate) async fn insert_task(
    tx: &mut Transaction<'_, Postgres>,
    task: &TaskDAO,
) -> Result<(), RepoError> {
    sqlx::query(
        "insert into tasks \
         (id, project_id, parent_id, workflow, workflow_version, title, description, state, stage, result, \
          stage_variables, task_variables, input, created_at, updated_at, completed_at) \
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16)",
    )
    .bind(task.id)
    .bind(task.project_id)
    .bind(task.parent_id)
    .bind(task.workflow.as_str())
    .bind(task.workflow_version as i32)
    .bind(&task.title)
    .bind(&task.description)
    .bind(task.state.as_str())
    .bind(task.stage.as_ref().map(foundry_domain::StageKey::as_str))
    .bind(task.result.as_ref().map(TaskResult::as_str))
    .bind(
        serde_json::to_value(&task.stage_variables)
            .map_err(|error| RepoError::Backend(error.to_string()))?,
    )
    .bind(
        serde_json::to_value(&task.task_variables)
            .map_err(|error| RepoError::Backend(error.to_string()))?,
    )
    .bind(&task.input)
    .bind(task.created_at)
    .bind(task.updated_at)
    .bind(task.completed_at)
    .execute(&mut **tx)
    .await
    .map_err(map_write_error)?;
    Ok(())
}

/// Answers the question the composite keys of 0086 ask, before the row is written.
///
/// `tasks.parent_id` and `task_dependencies.depends_on_task_id` are keyed to `(id,
/// project_id)`, so one `foreign_key_violation` on those keys covers two answers the memory
/// adapter tells apart: a task that is not there (`NotFound`) and one of another project
/// (`Invalid`, `InMemoryStore::write_task`). Both columns are still covered by their older
/// single-column key from 0006 as well, so a missing task violates two constraints and
/// Postgres reports whichever trigger fires first - the constraint name alone cannot say
/// which of the two answers applies. The rows are looked up here instead, in the order
/// `write_task` checks them (project, then parent, then dependencies), so every adapter
/// answers the same write the same way and the keys only decide the race - a task deleted
/// between this read and the insert.
///
/// The project row is looked up first for the same reason: `tasks.project_id references
/// projects (id)` makes a row under a project that is not there a `NotFound`, and
/// `InMemoryStore::write_task` answers it before it looks at the parent and the dependencies.
/// Without this lookup a write that names a missing project *and* a parent (or a dependency)
/// of another project was answered `Invalid` here - the checks below see the referenced row
/// and the project mismatch - while the memory adapter answered `NotFound` from the project
/// check that runs before them. Both refuse the row, but the two answers belong in the same
/// bucket.
///
/// Every write path that stores a task row asks this before it does: `TaskRepository::insert`,
/// `MergeRequestRepository::insert_with_task` (the merge request's task is a task row like any
/// other, and `InMemoryStore::insert_with_task` goes through the same `write_task`) and
/// `ProjectRepository::insert_with_root` (the project row is written first, in this same
/// transaction, and the root task is checked against it - the order
/// `InMemoryStore::insert_with_root` uses when it stores the project row and then calls
/// `write_task`).
pub(crate) async fn check_task_references(
    tx: &mut Transaction<'_, Postgres>,
    task: &TaskDAO,
    dependencies: &[Uuid],
) -> Result<(), RepoError> {
    let project = sqlx::query("select 1 from projects where id = $1")
        .bind(task.project_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(backend)?;
    if project.is_none() {
        return Err(RepoError::NotFound);
    }
    let mut referenced: Vec<Uuid> = dependencies.to_vec();
    referenced.extend(task.parent_id);
    if referenced.is_empty() {
        return Ok(());
    }
    referenced.sort_unstable();
    referenced.dedup();
    let rows: Vec<(Uuid, Uuid)> =
        sqlx::query_as("select id, project_id from tasks where id = any($1)")
            .bind(referenced.as_slice())
            .fetch_all(&mut **tx)
            .await
            .map_err(backend)?;
    let project_of: HashMap<Uuid, Uuid> = rows.into_iter().collect();

    if let Some(parent_id) = task.parent_id {
        match project_of.get(&parent_id) {
            None => return Err(RepoError::NotFound),
            Some(project_id) if *project_id != task.project_id => {
                return Err(RepoError::Invalid(PARENT_IN_ANOTHER_PROJECT.to_owned()));
            }
            Some(_) => {}
        }
    }
    for dependency in dependencies {
        match project_of.get(dependency) {
            None => return Err(RepoError::NotFound),
            Some(project_id) if *project_id != task.project_id => {
                return Err(RepoError::Invalid(DEPENDENCY_IN_ANOTHER_PROJECT.to_owned()));
            }
            Some(_) => {}
        }
    }
    Ok(())
}

async fn insert_dependency(
    tx: &mut Transaction<'_, Postgres>,
    task_id: Uuid,
    depends_on_task_id: Uuid,
) -> Result<(), RepoError> {
    // The project column is what the composite keys of 0086 check: the row has to name tasks of
    // one project, and `task_id` is the side that decides which. Taking it from the row itself
    // means the insert cannot disagree with the task it hangs off.
    sqlx::query(
        "insert into task_dependencies (task_id, depends_on_task_id, project_id) \
         select $1, $2, t.project_id from tasks t where t.id = $1 \
         on conflict do nothing",
    )
    .bind(task_id)
    .bind(depends_on_task_id)
    .execute(&mut **tx)
    .await
    .map_err(map_write_error)?;
    Ok(())
}

pub(crate) async fn append_events(
    tx: &mut Transaction<'_, Postgres>,
    project_id: Uuid,
    events: &[DomainEvent],
) -> Result<(), RepoError> {
    for event in events {
        let kind = enum_text(&event.kind)?;
        let actor = serde_json::to_value(&event.actor)
            .map_err(|error| RepoError::Backend(error.to_string()))?;
        sqlx::query(
            "insert into events (id, project_id, aggregate_id, kind, actor, payload, occurred_at) \
             values ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(event.id)
        .bind(project_id)
        .bind(event.aggregate_id)
        .bind(kind)
        .bind(actor)
        .bind(&event.payload)
        .bind(event.occurred_at)
        .execute(&mut **tx)
        .await
        .map_err(map_write_error)?;
    }
    Ok(())
}

async fn load_actor(
    tx: &mut Transaction<'_, Postgres>,
    account_id: Uuid,
) -> Result<Option<Actor>, RepoError> {
    let row: Option<(String, String, String)> =
        sqlx::query_as("select handle, display_name, kind from accounts where id = $1")
            .bind(account_id)
            .fetch_optional(&mut **tx)
            .await
            .map_err(backend)?;
    row.map(|(handle, display_name, kind)| {
        let kind: AccountKind = parse_enum(&kind)?;
        Ok(match kind {
            AccountKind::Human => Actor::Human {
                id: handle,
                name: Some(display_name),
            },
            AccountKind::Agent => Actor::agent(handle, "agent"),
        })
    })
    .transpose()
}

fn row_to_task(row: TaskRow) -> Result<TaskDAO, RepoError> {
    let (
        id,
        project_id,
        parent_id,
        workflow,
        workflow_version,
        title,
        description,
        state,
        stage,
        result,
        stage_variables,
        task_variables,
        input,
        created_at,
        updated_at,
        completed_at,
    ) = row;
    Ok(TaskDAO {
        id,
        project_id,
        parent_id,
        workflow: WorkflowId::new(workflow),
        workflow_version: workflow_version.max(0) as u32,
        title,
        description,
        state: parse_enum(&state)?,
        stage: stage.map(foundry_domain::StageKey::new),
        result: result.map(TaskResult::new),
        stage_variables: serde_json::from_value(stage_variables)
            .map_err(|error| RepoError::Backend(error.to_string()))?,
        task_variables: serde_json::from_value(task_variables)
            .map_err(|error| RepoError::Backend(error.to_string()))?,
        input,
        created_at,
        updated_at,
        completed_at,
    })
}

fn task_error(error: TaskError) -> TaskDispatchError {
    match error {
        TaskError::Unauthorized(message) => TaskDispatchError::Forbidden(message),
        other => TaskDispatchError::Rejected(other.to_string()),
    }
}

fn db_error(error: sqlx::Error) -> TaskDispatchError {
    TaskDispatchError::Backend(error.to_string())
}

#[cfg(test)]
mod auto_approval_tests {
    use super::*;
    use foundry_domain::builtin_workflows;

    fn task_for(workflow: &str, stage: &str) -> TaskDAO {
        let mut task = TaskDAO::new(
            Uuid::now_v7(),
            None,
            WorkflowId::new(workflow),
            1,
            "task",
            OffsetDateTime::now_utc(),
        );
        task.stage = Some(foundry_domain::StageKey::new(stage));
        task
    }

    #[test]
    fn selects_human_approval_operations_only() {
        let workflows = builtin_workflows();
        let find = |id: &str| {
            workflows
                .iter()
                .find(|workflow| workflow.id() == id)
                .unwrap_or_else(|| panic!("missing workflow {id}"))
        };

        let (code_develop, roles) = auto_approval_operation(
            find("code_develop"),
            &task_for("code_develop", "human_review"),
        )
        .unwrap();
        assert_eq!(code_develop.as_str(), "human_review:approved");
        assert_eq!(roles, vec!["acceptor".to_string()]);

        // MR-backed workflows select the same decision the human would make.
        // The dispatcher defers `merge` decisions to the merge-request service
        // when the task has an Arche merge request.
        let (design_change, _) = auto_approval_operation(
            find("design_change"),
            &task_for("design_change", "human_review"),
        )
        .unwrap();
        assert_eq!(design_change.as_str(), "human_review:merge");
        assert!(needs_merge_request_service(&design_change));
        assert!(!needs_merge_request_service(&code_develop));

        let (arche_merge, _) =
            auto_approval_operation(find("arche_merge"), &task_for("arche_merge", "review"))
                .unwrap();
        assert_eq!(arche_merge.as_str(), "review:review_approved");

        let (clarification, _) = auto_approval_operation(
            find("goal_clarification"),
            &task_for("goal_clarification", "human_review"),
        )
        .unwrap();
        assert_eq!(clarification.as_str(), "human_review:merge");

        // Workflows without human roles never qualify.
        assert!(
            auto_approval_operation(
                find("requirements_analysis"),
                &task_for("requirements_analysis", "merge_request")
            )
            .is_none()
        );

        assert!(
            auto_approval_operation(
                find("code_develop"),
                &task_for("code_develop", "code_review")
            )
            .is_none()
        );
        assert!(
            auto_approval_operation(find("iteration"), &task_for("iteration", "review")).is_none()
        );
    }
}
