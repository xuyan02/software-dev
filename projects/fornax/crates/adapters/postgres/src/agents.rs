//! Postgres storage for managed agents.

use fornax_domain::{
    Account, AgentBinding, AgentDefinition, AgentProcess, AssignedAgentView, CreateAgentBinding,
    CreateAgentDefinition, ReadyTaskRoleView, ReadyTaskView, RoleKind, WorkflowBody,
};
use sqlx::PgConnection;
use std::collections::HashMap;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{PostgresStore, RepoError, backend, map_write_error};

/// One channel carried by the shared agent listener.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FornaxChange {
    Task,
    Issue,
}

/// Listen for task and Issue changes over one connection.
///
/// Agent processes hold one pool connection and one notification connection.
/// Keeping both channels on the same `PgListener` keeps the fleet within a
/// default Postgres connection budget.
pub async fn listen_fornax_changes(
    database_url: &str,
) -> Result<tokio::sync::mpsc::Receiver<FornaxChange>, RepoError> {
    let mut listener = sqlx::postgres::PgListener::connect(database_url)
        .await
        .map_err(backend)?;
    listener
        .listen("foundry_task_changes")
        .await
        .map_err(backend)?;
    listener
        .listen("foundry_issue_changes")
        .await
        .map_err(backend)?;
    let (tx, rx) = tokio::sync::mpsc::channel(32);
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = tx.closed() => break,
                received = listener.recv() => {
                    let Ok(notification) = received else {
                        break;
                    };
                    let change = match notification.channel() {
                        "foundry_task_changes" => FornaxChange::Task,
                        "foundry_issue_changes" => FornaxChange::Issue,
                        _ => continue,
                    };
                    if tx.send(change).await.is_err() {
                        break;
                    }
                }
            }
        }
    });
    Ok(rx)
}

/// Listen for task-change notifications. The returned receiver yields once per
/// notification; the listener task stops when the receiver is dropped.
pub async fn listen_task_changes(
    database_url: &str,
) -> Result<tokio::sync::mpsc::Receiver<()>, RepoError> {
    listen_one_channel(database_url, FornaxChange::Task).await
}

/// Listen for Issue-change notifications. The returned receiver yields once per
/// notification; the listener task stops when the receiver is dropped.
pub async fn listen_issue_changes(
    database_url: &str,
) -> Result<tokio::sync::mpsc::Receiver<()>, RepoError> {
    listen_one_channel(database_url, FornaxChange::Issue).await
}

/// Narrow [`listen_fornax_changes`] to one channel.
///
/// The three listeners used to be three copies of "connect, listen, forward in a
/// `select!` loop", which is how a new channel needed three edits and how the
/// two `()`-sending copies drifted from the one that sends
/// [`FornaxChange`]. The single-channel ones are consumers that do not care
/// which channel woke them.
async fn listen_one_channel(
    database_url: &str,
    wanted: FornaxChange,
) -> Result<tokio::sync::mpsc::Receiver<()>, RepoError> {
    let mut changes = listen_fornax_changes(database_url).await?;
    let (tx, rx) = tokio::sync::mpsc::channel(32);
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = tx.closed() => break,
                received = changes.recv() => match received {
                    Some(change) if change == wanted => {
                        if tx.send(()).await.is_err() {
                            break;
                        }
                    }
                    Some(_) => {}
                    None => break,
                }
            }
        }
    });
    Ok(rx)
}

type DefinitionRow = (
    Uuid,
    String,
    Uuid,
    String,
    String,
    Uuid,
    String,
    String,
    String,
    String,
    serde_json::Value,
    serde_json::Value,
    bool,
    bool,
    OffsetDateTime,
    OffsetDateTime,
);

type BindingRow = (
    Uuid,
    Uuid,
    String,
    String,
    String,
    Uuid,
    String,
    OffsetDateTime,
);

type ProcessRow = (
    Uuid,
    String,
    String,
    Option<i32>,
    Option<OffsetDateTime>,
    Option<String>,
    Option<OffsetDateTime>,
    Option<OffsetDateTime>,
);

/// The columns `ProcessRow` is built from; kept next to the tuple so the two orders cannot
/// drift apart.
const PROCESS_SELECT: &str = "select d.id, d.name, coalesce(p.status, 'stopped'), p.pid, \
     p.heartbeat_at, p.last_error, p.started_at, p.stopped_at \
     from agent_definitions d \
     left join agent_processes p on p.agent_definition_id = d.id \
     order by d.name";

fn process_from_row(row: ProcessRow) -> AgentProcess {
    let (
        agent_definition_id,
        agent_name,
        status,
        pid,
        heartbeat_at,
        last_error,
        started_at,
        stopped_at,
    ) = row;
    AgentProcess {
        agent_definition_id,
        agent_name,
        status,
        pid,
        heartbeat_at,
        last_error,
        started_at,
        stopped_at,
    }
}

type AssignedTaskRow = (
    Uuid,
    Uuid,
    String,
    String,
    Option<String>,
    String,
    serde_json::Value,
    OffsetDateTime,
    Option<Uuid>,
    Option<OffsetDateTime>,
);

/// A task where an agent definition is currently an active actor.
#[derive(Debug, Clone)]
pub struct AssignedTask {
    pub task_id: Uuid,
    pub project_id: Uuid,
    pub title: String,
    pub workflow: String,
    pub stage: Option<String>,
    pub state: String,
    pub input: serde_json::Value,
    pub updated_at: OffsetDateTime,
    pub last_human_comment_id: Option<Uuid>,
    pub last_human_comment_at: Option<OffsetDateTime>,
}

impl PostgresStore {
    /// Tasks where this agent definition is assigned to the role that is
    /// currently active. Managed agents use this on startup and after a
    /// transient task/Issue notification.
    pub async fn assigned_active_tasks(
        &self,
        definition_id: Uuid,
    ) -> Result<Vec<AssignedTask>, RepoError> {
        let rows: Vec<AssignedTaskRow> = sqlx::query_as(
            "select t.id, t.project_id, t.title, t.workflow, t.stage, t.state, t.input, t.updated_at, \
                    (select c.id from issue_comments c \
                     join issue_task_relations r \
                       on r.issue_id = c.issue_id and r.task_id = t.id and r.released_at is null \
                     where c.author_kind = 'human' \
                     order by c.created_at desc, c.id desc limit 1), \
                    (select max(c.created_at) from issue_comments c \
                     join issue_task_relations r \
                       on r.issue_id = c.issue_id and r.task_id = t.id and r.released_at is null \
                     where c.author_kind = 'human') \
             from tasks t \
             join task_agent_assignments a \
               on a.task_id = t.id and a.agent_definition_id = $1 \
             join task_actors ac \
               on ac.task_id = t.id \
              and ac.account_id = (select account_id from agent_definitions where id = $1) \
              and ac.active \
              and a.role = t.workflow || ':' || ac.role_key \
             where t.state = 'in_progress' \
               and not exists ( \
                   select 1 from task_dependencies d \
                   join tasks dep on dep.id = d.depends_on_task_id \
                   where d.task_id = t.id and dep.state <> 'completed' \
               ) \
             order by t.updated_at",
        )
        .bind(definition_id)
        .fetch_all(&self.pool)
        .await
        .map_err(backend)?;
        Ok(rows
            .into_iter()
            .map(
                |(
                    task_id,
                    project_id,
                    title,
                    workflow,
                    stage,
                    state,
                    input,
                    updated_at,
                    last_human_comment_id,
                    last_human_comment_at,
                )| AssignedTask {
                    task_id,
                    project_id,
                    title,
                    workflow,
                    stage,
                    state,
                    input,
                    updated_at,
                    last_human_comment_id,
                    last_human_comment_at,
                },
            )
            .collect())
    }

    pub async fn list_agent_definitions(&self) -> Result<Vec<AgentDefinition>, RepoError> {
        let rows: Vec<DefinitionRow> = sqlx::query_as(
            "select d.id, d.name, d.account_id, a.handle, d.role, d.project_id, d.model_base_url, d.model_name, \
             d.api_key_env, d.system_prompt, d.tools, d.skills, d.shell, d.enabled, d.created_at, d.updated_at \
             from agent_definitions d join accounts a on a.id = d.account_id order by d.name",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(backend)?;
        rows.into_iter().map(definition_from_row).collect()
    }

    pub async fn list_project_agent_definitions(
        &self,
        project_id: Uuid,
    ) -> Result<Vec<AgentDefinition>, RepoError> {
        let rows: Vec<DefinitionRow> = sqlx::query_as(
            "select d.id, d.name, d.account_id, a.handle, d.role, d.project_id, d.model_base_url, d.model_name, \
             d.api_key_env, d.system_prompt, d.tools, d.skills, d.shell, d.enabled, d.created_at, d.updated_at \
             from agent_definitions d join accounts a on a.id = d.account_id \
             where d.project_id = $1 order by d.name",
        )
        .bind(project_id)
        .fetch_all(&self.pool)
        .await
        .map_err(backend)?;
        rows.into_iter().map(definition_from_row).collect()
    }

    pub async fn agent_definition(&self, id: Uuid) -> Result<Option<AgentDefinition>, RepoError> {
        let row: Option<DefinitionRow> = sqlx::query_as(
            "select d.id, d.name, d.account_id, a.handle, d.role, d.project_id, d.model_base_url, d.model_name, \
             d.api_key_env, d.system_prompt, d.tools, d.skills, d.shell, d.enabled, d.created_at, d.updated_at \
             from agent_definitions d join accounts a on a.id = d.account_id where d.id = $1",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await
        .map_err(backend)?;
        row.map(definition_from_row).transpose()
    }

    pub async fn insert_agent_definition(
        &self,
        command: &CreateAgentDefinition,
        account_id: Uuid,
        name: &str,
    ) -> Result<AgentDefinition, RepoError> {
        let id = insert_definition_row(&self.pool, command, account_id, name).await?;
        self.agent_definition(id)
            .await?
            .ok_or_else(|| RepoError::Backend(format!("agent definition {id} disappeared")))
    }

    /// Create an agent account, its project membership and its definition in one
    /// transaction, or return the enabled definition the project already has for that role.
    ///
    /// The three rows only make sense together: the account's password is discarded as soon
    /// as this returns, and nothing but the definition refers to the account, so an account
    /// written before a failed definition insert is a login nobody can use and no cleanup
    /// finds. The project row is locked while the "already has one" check runs, so two
    /// Dispatchers creating the same role cannot both pass it and leave two agents working
    /// the same role's tasks.
    pub async fn create_project_agent(
        &self,
        account: &Account,
        project_id: Uuid,
        command: &CreateAgentDefinition,
        name: &str,
    ) -> Result<AgentDefinition, RepoError> {
        let mut tx = self.pool.begin().await.map_err(backend)?;
        let locked: Option<Uuid> =
            sqlx::query_scalar("select id from projects where id = $1 for update")
                .bind(project_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(backend)?;
        if locked.is_none() {
            return Err(RepoError::NotFound);
        }
        // A project may have a pool of agents for one role: the assigner
        // creates another one when every existing agent is busy. The caller
        // looks up an idle agent first; creating always inserts a new row.
        crate::account::insert_account_row(&mut *tx, account).await?;
        insert_project_member_row(&mut *tx, project_id, account.id).await?;
        let id = insert_definition_row(&mut *tx, command, account.id, name).await?;
        tx.commit().await.map_err(map_write_error)?;
        self.agent_definition(id)
            .await?
            .ok_or_else(|| RepoError::Backend(format!("agent definition {id} disappeared")))
    }

    pub async fn update_agent_definition(
        &self,
        id: Uuid,
        command: &CreateAgentDefinition,
    ) -> Result<(), RepoError> {
        let tools = serde_json::to_value(&command.tools)
            .map_err(|error| RepoError::Backend(error.to_string()))?;
        let skills = serde_json::to_value(&command.skills)
            .map_err(|error| RepoError::Backend(error.to_string()))?;
        let affected = sqlx::query(
            "update agent_definitions set \
               model_base_url = $2, model_name = $3, api_key_env = $4, system_prompt = $5, \
               tools = $6, skills = $7, shell = $8, enabled = $9, role = $10, project_id = $11, updated_at = now() \
             where id = $1",
        )
        .bind(id)
        .bind(&command.model_base_url)
        .bind(&command.model_name)
        .bind(&command.api_key_env)
        .bind(&command.system_prompt)
        .bind(tools)
        .bind(skills)
        .bind(command.shell)
        .bind(command.enabled)
        .bind(&command.role)
        .bind(command.project_id)
        .execute(&self.pool)
        .await
        .map_err(map_write_error)?
        .rows_affected();
        if affected == 0 {
            return Err(RepoError::NotFound);
        }
        Ok(())
    }

    pub async fn set_agent_definition_enabled(
        &self,
        id: Uuid,
        enabled: bool,
    ) -> Result<(), RepoError> {
        let affected = sqlx::query(
            "update agent_definitions set enabled = $2, updated_at = now() where id = $1",
        )
        .bind(id)
        .bind(enabled)
        .execute(&self.pool)
        .await
        .map_err(map_write_error)?
        .rows_affected();
        if affected == 0 {
            return Err(RepoError::NotFound);
        }
        Ok(())
    }

    pub async fn list_agent_bindings(&self) -> Result<Vec<AgentBinding>, RepoError> {
        let rows: Vec<BindingRow> = sqlx::query_as(
            "select b.id, b.project_id, p.name, b.workflow_id, b.role, b.agent_definition_id, \
             d.name, b.created_at \
             from agent_bindings b \
             join projects p on p.id = b.project_id \
             join agent_definitions d on d.id = b.agent_definition_id \
             order by p.name, b.workflow_id, b.role",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(backend)?;
        Ok(rows
            .into_iter()
            .map(
                |(
                    id,
                    project_id,
                    project_name,
                    workflow_id,
                    role,
                    agent_definition_id,
                    agent_name,
                    created_at,
                )| {
                    AgentBinding {
                        id,
                        project_id,
                        project_name,
                        workflow_id,
                        role,
                        agent_definition_id,
                        agent_name,
                        created_at,
                    }
                },
            )
            .collect())
    }

    pub async fn insert_agent_binding(
        &self,
        command: &CreateAgentBinding,
    ) -> Result<(), RepoError> {
        sqlx::query(
            "insert into agent_bindings \
             (id, project_id, workflow_id, role, agent_definition_id, created_at) \
             values ($1, $2, $3, $4, $5, now())",
        )
        .bind(Uuid::now_v7())
        .bind(command.project_id)
        .bind(&command.workflow_id)
        .bind(&command.role)
        .bind(command.agent_definition_id)
        .execute(&self.pool)
        .await
        .map_err(map_write_error)?;
        Ok(())
    }

    pub async fn delete_agent_binding(&self, id: Uuid) -> Result<(), RepoError> {
        let affected = sqlx::query("delete from agent_bindings where id = $1")
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(map_write_error)?
            .rows_affected();
        if affected == 0 {
            return Err(RepoError::NotFound);
        }
        Ok(())
    }

    /// The ids of every in-progress task, oldest first (`created_at`).
    ///
    /// The dispatcher asks for this at startup to re-evaluate the transitions of the tasks that
    /// were running when the process stopped. It is not the Ready-task view of
    /// `list_ready_tasks`: pending tasks and their role bindings are not part of this answer.
    pub async fn in_progress_task_ids(&self) -> Result<Vec<Uuid>, RepoError> {
        sqlx::query_scalar("select id from tasks where state = 'in_progress' order by created_at")
            .fetch_all(&self.pool)
            .await
            .map_err(backend)
    }

    pub async fn list_ready_tasks(
        &self,
        project_id: Option<Uuid>,
    ) -> Result<Vec<ReadyTaskView>, RepoError> {
        type Row = (
            Uuid,
            Uuid,
            String,
            String,
            String,
            String,
            i32,
            Option<String>,
            String,
            serde_json::Value,
            Option<serde_json::Value>,
        );
        let rows: Vec<Row> = sqlx::query_as(
            "select t.id, t.project_id, p.name, t.title, t.description, t.workflow, \
                    t.workflow_version, t.stage, t.state, t.input, v.body \
             from tasks t \
             join projects p on p.id = t.project_id \
             left join workflow_versions v \
               on v.workflow_id = t.workflow and v.version = t.workflow_version \
             where t.state in ('pending', 'in_progress') \
               and ($1::uuid is null or t.project_id = $1) \
               and not exists ( \
                   select 1 from task_dependencies d \
                   join tasks dep on dep.id = d.depends_on_task_id \
                   where d.task_id = t.id and dep.state <> 'completed' \
               ) \
             order by t.created_at",
        )
        .bind(project_id)
        .fetch_all(&self.pool)
        .await
        .map_err(backend)?;

        // The view is read by the dispatcher every time it wakes up, and its cost used to be one
        // query per task for the assignments, one for the actors and one for the project's owner.
        // Whatever this call returns is bounded by the ready set, so the three lookups are made
        // for the whole set instead: the filtered rows are collected first, and then each table is
        // asked once with `task_id = any(..)` / `project_id = any(..)`.
        struct Ready {
            task_id: Uuid,
            project_id: Uuid,
            project_name: String,
            title: String,
            description: String,
            workflow: String,
            stage: String,
            state: String,
            input: serde_json::Value,
            body: std::sync::Arc<WorkflowBody>,
        }

        // One parse per (workflow, version): a ready set usually holds several tasks of the same
        // pinned definition, and the body of that definition is identical for all of them.
        let mut parsed: HashMap<(String, i32), std::sync::Arc<WorkflowBody>> = HashMap::new();
        let mut candidates: Vec<Ready> = Vec::new();
        for (
            task_id,
            project_id,
            project_name,
            title,
            description,
            workflow,
            workflow_version,
            stage,
            state,
            input,
            body,
        ) in rows
        {
            let Some(stage_name) = stage else {
                continue;
            };
            let key = (workflow.clone(), workflow_version);
            let body = match parsed.get(&key) {
                Some(body) => std::sync::Arc::clone(body),
                None => {
                    let body = match body {
                        Some(body) => serde_json::from_value(body)
                            .map_err(|error| RepoError::Backend(error.to_string()))?,
                        None => fornax_domain::task::definition::files::get(
                            &workflow,
                            workflow_version as u32,
                        )
                        .map(|workflow| workflow.body)
                        .ok_or_else(|| {
                            RepoError::Backend(format!(
                                "workflow {workflow} version {workflow_version} is not registered"
                            ))
                        })?,
                    };
                    let body = std::sync::Arc::new(body);
                    parsed.insert(key, std::sync::Arc::clone(&body));
                    body
                }
            };
            if !body.stages.iter().any(|stage| stage.name == stage_name) {
                continue;
            }
            candidates.push(Ready {
                task_id,
                project_id,
                project_name,
                title,
                description,
                workflow,
                stage: stage_name,
                state,
                input,
                body,
            });
        }

        let task_ids: Vec<Uuid> = candidates.iter().map(|task| task.task_id).collect();
        let project_ids: Vec<Uuid> = {
            let mut ids: Vec<Uuid> = candidates.iter().map(|task| task.project_id).collect();
            ids.sort_unstable();
            ids.dedup();
            ids
        };

        let assignments: Vec<(Uuid, String, Uuid, String, bool)> = sqlx::query_as(
            "select a.task_id, a.role, a.agent_definition_id, d.name, d.enabled \
             from task_agent_assignments a \
             join agent_definitions d on d.id = a.agent_definition_id \
             where a.task_id = any($1)",
        )
        .bind(&task_ids)
        .fetch_all(&self.pool)
        .await
        .map_err(backend)?;
        let actors: Vec<(Uuid, String, Uuid)> = sqlx::query_as(
            "select task_id, role_key, account_id from task_actors where task_id = any($1)",
        )
        .bind(&task_ids)
        .fetch_all(&self.pool)
        .await
        .map_err(backend)?;
        // One owner per project: the oldest human owner still wins, so the ordering has to be in
        // the query and the first row per project is the answer.
        let owners: Vec<(Uuid, Uuid, Vec<String>)> = sqlx::query_as(
            "select pm.project_id, pm.account_id, pm.revoked_identities \
             from project_members pm \
             join accounts a on a.id = pm.account_id \
             where pm.project_id = any($1) and pm.role = 'owner' and a.kind = 'human' \
             order by pm.added_at, pm.account_id",
        )
        .bind(&project_ids)
        .fetch_all(&self.pool)
        .await
        .map_err(backend)?;
        let mut owner_of: HashMap<Uuid, (Uuid, Vec<String>)> = HashMap::new();
        for (project_id, account_id, revoked_identities) in owners {
            owner_of
                .entry(project_id)
                .or_insert((account_id, revoked_identities));
        }

        let mut ready = Vec::new();
        for task in candidates {
            let assignments: Vec<&(Uuid, String, Uuid, String, bool)> = assignments
                .iter()
                .filter(|(task_id, ..)| *task_id == task.task_id)
                .collect();
            let actors: Vec<&(Uuid, String, Uuid)> = actors
                .iter()
                .filter(|(task_id, ..)| *task_id == task.task_id)
                .collect();
            let creator: Option<&(Uuid, Vec<String>)> = owner_of.get(&task.project_id);
            let body = &task.body;
            let workflow = &task.workflow;

            let mut roles = Vec::new();
            for role in &body.roles {
                // `task_agent_assignments.role` is written as `{workflow}:{role}` (see
                // `PostgresAgentAdmin::validate_task_role` and `assigned_active_tasks`), so
                // the lookup key has to spell the *task's* workflow. `role.assignment` is the
                // workflow an agent implementation is taken from and is only equal to the
                // workflow id for the built-in definitions; for an account-owned workflow it
                // was a key nothing ever matched, so an assigned agent never showed up here
                // and the role stayed "unbound" forever.
                // `{workflow}:{role}` - the assignment-side format, different from the bare
                // role name `task_actors.role_key` stores (see `assign_task`).
                let assignment_role = format!("{workflow}:{}", role.name);
                let (agent, actor, candidates) = match role.kind {
                    RoleKind::Agent => {
                        let agent = assignments
                            .iter()
                            .find(|(_, assigned_role, ..)| assigned_role == &assignment_role)
                            .map(
                                |(_, _, agent_definition_id, name, enabled)| AssignedAgentView {
                                    agent_definition_id: *agent_definition_id,
                                    name: name.clone(),
                                    enabled: *enabled,
                                },
                            );
                        (agent, None, Vec::new())
                    }
                    RoleKind::Human => {
                        let actor = actors
                            .iter()
                            .find(|(_, role_key, _)| role_key == &role.name)
                            .map(|(_, _, account_id)| *account_id);
                        let candidates = match creator {
                            Some((account_id, revoked)) if !revoked.contains(&role.assignment) => {
                                vec![*account_id]
                            }
                            _ => Vec::new(),
                        };
                        (None, actor, candidates)
                    }
                };
                roles.push(ReadyTaskRoleView {
                    name: role.name.clone(),
                    kind: role.kind,
                    assignment: role.assignment.clone(),
                    agent,
                    actor,
                    candidates,
                });
            }

            let unbound = roles.iter().any(|role| match role.kind {
                RoleKind::Agent => role.agent.as_ref().is_none_or(|agent| !agent.enabled),
                RoleKind::Human => role.actor.is_none(),
            });
            if task.state == "in_progress" && (roles.is_empty() || !unbound) {
                continue;
            }
            ready.push(ReadyTaskView {
                project_id: task.project_id,
                project_name: task.project_name,
                task_id: task.task_id,
                title: task.title,
                description: task.description,
                workflow: task.workflow,
                stage: task.stage,
                input: task.input,
                roles,
            });
        }
        Ok(ready)
    }

    /// The platform dispatcher agent (role `dispatcher`).
    pub async fn dispatcher_agent(&self) -> Result<Option<(Uuid, String, Uuid)>, RepoError> {
        let row: Option<(Uuid, String, Uuid)> = sqlx::query_as(
            "select id, name, account_id from agent_definitions \
             where role = 'dispatcher' and enabled order by name limit 1",
        )
        .fetch_optional(&self.pool)
        .await
        .map_err(backend)?;
        Ok(row)
    }

    /// Task-level assignment for one role.
    pub async fn task_assignment(
        &self,
        task_id: Uuid,
        role: &str,
    ) -> Result<Option<(Uuid, String, Uuid)>, RepoError> {
        let row: Option<(Uuid, String, Uuid)> = sqlx::query_as(
            "select a.agent_definition_id, d.name, d.account_id \
             from task_agent_assignments a \
             join agent_definitions d on d.id = a.agent_definition_id \
             where a.task_id = $1 and a.role = $2 and d.enabled",
        )
        .bind(task_id)
        .bind(role)
        .fetch_optional(&self.pool)
        .await
        .map_err(backend)?;
        Ok(row)
    }

    /// Roles active in the task's current stage.
    ///
    /// Read through the caller's connection, not the pool: `assign_task` computes the actor
    /// state inside the transaction that holds the `agent_definitions` row, and a read on a
    /// second connection would answer from a different snapshot - a concurrent stage change
    /// would make it write `task_actors.active` for a stage the task is no longer in.
    async fn current_stage_roles(
        conn: &mut PgConnection,
        task_id: Uuid,
    ) -> Result<Vec<String>, RepoError> {
        let row: Option<(String, i32, Option<String>, Option<serde_json::Value>)> = sqlx::query_as(
            "select t.workflow, t.workflow_version, t.stage, v.body from tasks t \
             left join workflow_versions v \
               on v.workflow_id = t.workflow and v.version = t.workflow_version \
             where t.id = $1",
        )
        .bind(task_id)
        .fetch_optional(&mut *conn)
        .await
        .map_err(backend)?;
        let Some((workflow, version, Some(stage_name), body)) = row else {
            return Ok(Vec::new());
        };
        let body: WorkflowBody = match body {
            Some(body) => serde_json::from_value(body)
                .map_err(|error| RepoError::Backend(error.to_string()))?,
            None => fornax_domain::task::definition::files::get(&workflow, version as u32)
                .map(|workflow| workflow.body)
                .ok_or_else(|| {
                    RepoError::Backend(format!(
                        "workflow {workflow} version {version} is not registered"
                    ))
                })?,
        };
        Ok(body
            .stages
            .into_iter()
            .find(|stage| stage.name == stage_name)
            .map(|stage| stage.active_roles)
            .unwrap_or_default())
    }

    pub async fn assign_task(
        &self,
        task_id: Uuid,
        role: &str,
        agent_definition_id: Uuid,
    ) -> Result<(), RepoError> {
        // "One agent, one active task" and the two writes that keep it have to be one step.
        // The busy check used to run on its own connection, so two concurrent assignments -
        // the dispatcher retrying while a maintainer assigns by hand - both read "not busy"
        // and both bound the agent: two tasks then share one account, and an agent process
        // serves only one definition, so the other task's active actor never ran and the
        // `task_actors` rows of the two writes overwrote each other. The definition row is
        // locked for the whole step (it exists for every assignable agent) and the check,
        // the assignment and the actor binding are committed together, so a failure in any
        // of them leaves no assignment without its actor.
        let mut tx = self.pool.begin().await.map_err(backend)?;
        // The locked row is also the read: the account this definition runs as is part of the
        // same row, so it has to come from the `for update` read rather than a second query -
        // locking the row only proves it exists if the value used afterwards is the locked one.
        let account_id: Option<Uuid> =
            sqlx::query_scalar("select account_id from agent_definitions where id = $1 for update")
                .bind(agent_definition_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(backend)?;
        let busy: bool = sqlx::query_scalar(
            "select exists ( \
                 select 1 from task_agent_assignments a \
                 join tasks t on t.id = a.task_id \
                 where a.agent_definition_id = $1 \
                   and a.task_id <> $2 \
                   and t.state in ('pending', 'in_progress') \
             )",
        )
        .bind(agent_definition_id)
        .bind(task_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(backend)?;
        if busy {
            return Err(RepoError::Invalid(
                "agent is already assigned to an active task".to_string(),
            ));
        }
        sqlx::query(
            "insert into task_agent_assignments (task_id, role, agent_definition_id) \
             values ($1, $2, $3) \
             on conflict (task_id, role) do update set \
               agent_definition_id = excluded.agent_definition_id, created_at = now()",
        )
        .bind(task_id)
        .bind(role)
        .bind(agent_definition_id)
        .execute(&mut *tx)
        .await
        .map_err(map_write_error)?;
        // The assigned agent account becomes a task actor for the role. Only
        // roles active in the current stage start active; later-stage roles are
        // bound now but activated when their stage is entered.
        // The assignment key is `{workflow}:{role}`; `task_actors.role_key` stores the bare
        // role name, so the actor-side local is named apart from `assignment_role`.
        let actor_role_key = role.split_once(':').map(|(_, role)| role).unwrap_or(role);
        let active = PostgresStore::current_stage_roles(&mut tx, task_id)
            .await?
            .iter()
            .any(|role| role == actor_role_key);
        if let Some(account_id) = account_id {
            // A task role has exactly one actor (`task_actors_one_per_role`,
            // 0059). Reassigning the role has to retire the previous account's
            // row first: the old upsert targeted
            // `(task_id, role_key, account_id)`, so the insert of a second
            // account hit the unique index and the reassignment failed with a
            // duplicate error while the old actor kept the role.
            sqlx::query(
                "delete from task_actors \
                 where task_id = $1 and role_key = $2 and account_id <> $3",
            )
            .bind(task_id)
            .bind(actor_role_key)
            .bind(account_id)
            .execute(&mut *tx)
            .await
            .map_err(map_write_error)?;
            crate::task::insert_task_actor(
                &mut tx,
                task_id,
                actor_role_key,
                account_id,
                active,
                None,
                crate::task::TaskActorConflict::Update,
            )
            .await?;
        }
        tx.commit().await.map_err(backend)?;
        Ok(())
    }

    /// Resolve the enabled agent definition bound to a project workflow role.
    pub async fn resolve_agent_binding(
        &self,
        project_id: Uuid,
        workflow_id: &str,
        role: &str,
    ) -> Result<Option<(Uuid, String, Uuid)>, RepoError> {
        let row: Option<(Uuid, String, Uuid)> = sqlx::query_as(
            "select b.agent_definition_id, d.name, d.account_id \
             from agent_bindings b \
             join agent_definitions d on d.id = b.agent_definition_id \
             where b.project_id = $1 and b.workflow_id = $2 and b.role = $3 and d.enabled",
        )
        .bind(project_id)
        .bind(workflow_id)
        .bind(role)
        .fetch_optional(&self.pool)
        .await
        .map_err(backend)?;
        Ok(row)
    }

    /// Make the agent account a member of the project. Platform agents are
    /// members automatically; users never add them by hand.
    pub async fn ensure_project_member(
        &self,
        project_id: Uuid,
        account_id: Uuid,
    ) -> Result<(), RepoError> {
        insert_project_member_row(&self.pool, project_id, account_id).await
    }

    /// Kind of a role in the latest published version of a workflow.
    pub async fn workflow_role_kind(
        &self,
        workflow_id: &str,
        role: &str,
    ) -> Result<Option<RoleKind>, RepoError> {
        let body: Option<serde_json::Value> = sqlx::query_scalar(
            "select body from workflow_versions where workflow_id = $1 \
             order by version desc limit 1",
        )
        .bind(workflow_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(backend)?;
        let Some(body) = body else {
            return Ok(None);
        };
        let body: WorkflowBody =
            serde_json::from_value(body).map_err(|error| RepoError::Backend(error.to_string()))?;
        Ok(body
            .roles
            .into_iter()
            .find(|spec| spec.name == role)
            .map(|spec| spec.kind))
    }

    /// Every agent with its process row, for the agents page.
    ///
    /// The join is over every definition, so this is the "list them all" answer: callers that
    /// have one id want [`PostgresStore::agent_process`] instead, which asks the same question
    /// about one row. `Supervisor::process_pid` used this list to answer "what is the pid of
    /// this agent", so stopping one agent read the whole table - and `auto_start` read it once
    /// per enabled definition.
    pub async fn list_agent_processes(&self) -> Result<Vec<AgentProcess>, RepoError> {
        let rows: Vec<ProcessRow> = sqlx::query_as(PROCESS_SELECT)
            .fetch_all(&self.pool)
            .await
            .map_err(backend)?;
        Ok(rows.into_iter().map(process_from_row).collect())
    }

    /// One agent's process row, or `None` when the definition does not exist.
    pub async fn agent_process(&self, id: Uuid) -> Result<Option<AgentProcess>, RepoError> {
        let row: Option<ProcessRow> = sqlx::query_as(
            "select d.id, d.name, coalesce(p.status, 'stopped'), p.pid, p.heartbeat_at, \
             p.last_error, p.started_at, p.stopped_at \
             from agent_definitions d \
             left join agent_processes p on p.agent_definition_id = d.id \
             where d.id = $1",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await
        .map_err(backend)?;
        Ok(row.map(process_from_row))
    }

    /// Revoke every live session of an agent account. A process gets a fresh
    /// session on every start and nothing else ever revoked the old ones, so a
    /// stopped agent kept a usable token until it expired.
    pub async fn revoke_account_sessions(&self, account_id: Uuid) -> Result<(), RepoError> {
        sqlx::query(
            "update sessions set revoked_at = now() \
             where account_id = $1 and revoked_at is null",
        )
        .bind(account_id)
        .execute(&self.pool)
        .await
        .map_err(map_write_error)?;
        Ok(())
    }

    pub async fn agent_process_started(&self, id: Uuid, pid: i32) -> Result<(), RepoError> {
        sqlx::query(
            "insert into agent_processes \
             (agent_definition_id, status, pid, heartbeat_at, started_at) \
             values ($1, 'starting', $2, now(), now()) \
             on conflict (agent_definition_id) do update set \
               status = 'starting', pid = $2, heartbeat_at = now(), \
               last_error = null, started_at = now(), stopped_at = null",
        )
        .bind(id)
        .bind(pid)
        .execute(&self.pool)
        .await
        .map_err(map_write_error)?;
        Ok(())
    }

    pub async fn agent_process_idle(&self, id: Uuid) -> Result<(), RepoError> {
        sqlx::query(
            "update agent_processes \
             set status = 'idle', heartbeat_at = now() \
             where agent_definition_id = $1 and status in ('running', 'starting')",
        )
        .bind(id)
        .execute(&self.pool)
        .await
        .map_err(map_write_error)?;
        Ok(())
    }

    /// Mark an agent process as working.
    pub async fn agent_process_busy(&self, id: Uuid) -> Result<(), RepoError> {
        sqlx::query(
            "insert into agent_processes \
             (agent_definition_id, status, heartbeat_at) \
             values ($1, 'running', now()) \
             on conflict (agent_definition_id) do update set \
               status = 'running', heartbeat_at = now()",
        )
        .bind(id)
        .execute(&self.pool)
        .await
        .map_err(map_write_error)?;
        Ok(())
    }

    pub async fn agent_process_heartbeat(&self, id: Uuid) -> Result<(), RepoError> {
        sqlx::query(
            "update agent_processes set heartbeat_at = now() where agent_definition_id = $1",
        )
        .bind(id)
        .execute(&self.pool)
        .await
        .map_err(map_write_error)?;
        Ok(())
    }

    pub async fn agent_process_stopped(&self, id: Uuid) -> Result<(), RepoError> {
        sqlx::query(
            "insert into agent_processes \
             (agent_definition_id, status, stopped_at, heartbeat_at, pid) \
             values ($1, 'stopped', now(), now(), null) \
             on conflict (agent_definition_id) do update set \
               status = 'stopped', pid = null, stopped_at = now(), heartbeat_at = now()",
        )
        .bind(id)
        .execute(&self.pool)
        .await
        .map_err(map_write_error)?;
        Ok(())
    }

    pub async fn agent_process_failed(&self, id: Uuid, error: &str) -> Result<(), RepoError> {
        sqlx::query(
            "insert into agent_processes \
             (agent_definition_id, status, last_error, stopped_at, heartbeat_at, pid) \
             values ($1, 'failed', $2, now(), now(), null) \
             on conflict (agent_definition_id) do update set \
               status = 'failed', last_error = $2, pid = null, stopped_at = now(), \
               heartbeat_at = now()",
        )
        .bind(id)
        .bind(error)
        .execute(&self.pool)
        .await
        .map_err(map_write_error)?;
        Ok(())
    }
}

/// Read a `jsonb` column that holds a list of strings, reporting a broken row instead of
/// failing the whole query.
fn string_list_column(agent_id: Uuid, column: &str, value: serde_json::Value) -> Vec<String> {
    // `0082_value_shape_constraints.sql` keeps new writes to a JSON array, so only rows that
    // predate it can be broken.
    match serde_json::from_value(value) {
        Ok(list) => list,
        Err(error) => {
            tracing::warn!(
                agent_id = %agent_id,
                column,
                %error,
                "agent definition column is not a list of strings"
            );
            Vec::new()
        }
    }
}

fn definition_from_row(row: DefinitionRow) -> Result<AgentDefinition, RepoError> {
    let (
        id,
        name,
        account_id,
        account_handle,
        role,
        project_id,
        model_base_url,
        model_name,
        api_key_env,
        system_prompt,
        tools,
        skills,
        shell,
        enabled,
        created_at,
        updated_at,
    ) = row;
    // A row whose `tools`/`skills` is not a list of strings is repaired by the next
    // `reconcile_platform_agent_definitions` (which writes the template's list back), so it is
    // reported and read as an empty list here. Failing the whole conversion used to take every
    // caller with it - the agents list, the per-project dispatcher provisioning and the
    // reconcile loop all read through this function - because of one row.
    let tools = string_list_column(id, "tools", tools);
    let skills = string_list_column(id, "skills", skills);
    Ok(AgentDefinition {
        id,
        name,
        account_id,
        account_handle,
        role,
        project_id,
        model_base_url,
        model_name,
        api_key_env,
        system_prompt,
        tools,
        skills,
        shell,
        enabled,
        created_at,
        updated_at,
    })
}

/// Insert one agent definition row through `executor` (the pool, or a transaction that has to
/// write the account and its membership with it).
async fn insert_definition_row<'e, E>(
    executor: E,
    command: &CreateAgentDefinition,
    account_id: Uuid,
    name: &str,
) -> Result<Uuid, RepoError>
where
    E: sqlx::Executor<'e, Database = sqlx::Postgres>,
{
    let id = Uuid::now_v7();
    let now = OffsetDateTime::now_utc();
    let tools = serde_json::to_value(&command.tools)
        .map_err(|error| RepoError::Backend(error.to_string()))?;
    let skills = serde_json::to_value(&command.skills)
        .map_err(|error| RepoError::Backend(error.to_string()))?;
    sqlx::query(
        "insert into agent_definitions \
         (id, name, account_id, role, project_id, model_base_url, model_name, api_key_env, system_prompt, \
          tools, skills, shell, enabled, created_at, updated_at) \
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $14)",
    )
    .bind(id)
    .bind(name)
    .bind(account_id)
    .bind(&command.role)
    .bind(command.project_id)
    .bind(&command.model_base_url)
    .bind(&command.model_name)
    .bind(&command.api_key_env)
    .bind(&command.system_prompt)
    .bind(tools)
    .bind(skills)
    .bind(command.shell)
    .bind(command.enabled)
    .bind(now)
    .execute(executor)
    .await
    .map_err(map_write_error)?;
    Ok(id)
}

/// Make the account a project member, idempotently, through `executor`.
async fn insert_project_member_row<'e, E>(
    executor: E,
    project_id: Uuid,
    account_id: Uuid,
) -> Result<(), RepoError>
where
    E: sqlx::Executor<'e, Database = sqlx::Postgres>,
{
    sqlx::query(
        "insert into project_members (project_id, account_id, role) \
         values ($1, $2, 'member') on conflict do nothing",
    )
    .bind(project_id)
    .bind(account_id)
    .execute(executor)
    .await
    .map_err(map_write_error)?;
    Ok(())
}
