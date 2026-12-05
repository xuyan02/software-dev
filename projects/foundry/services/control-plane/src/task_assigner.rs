//! Deterministic task assignment.
//!
//! A project has no dispatcher agent: one process-wide loop assigns an agent
//! to every agent role of every Ready task, binds eligible humans, and starts
//! the task. It never performs the task itself.

use crate::supervisor::AgentSupervisor;
use foundry_adapter_postgres::PostgresStore;
use foundry_app::{
    AccountFilter, AccountRepository, AgentAdminUseCases, ServiceError, TaskUseCases,
};
use foundry_domain::{
    Account, AccountKind, AccountRole, AccountStatus, AssignAgentToTask, CreateRoleAgent,
    OperationName, RoleKey, RoleKind, START_OPERATION,
};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

pub async fn run(
    store: Arc<PostgresStore>,
    agents: Arc<dyn AgentAdminUseCases>,
    tasks: Arc<dyn TaskUseCases>,
    supervisor: Arc<AgentSupervisor>,
) {
    let mut woken: HashMap<(Uuid, Uuid), (Option<String>, String, String)> = HashMap::new();
    loop {
        match administrator(store.as_ref()).await {
            Some(admin) => {
                if let Err(error) = assign_ready_tasks(&agents, &tasks, &admin).await {
                    tracing::warn!(%error, "task assignment sweep failed");
                }
            }
            None => tracing::debug!("no active human administrator; skipping task assignment"),
        }
        wake_active_agents(&store, &supervisor, &mut woken).await;
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// Tell each agent whose active task changed stage or state to rescan now.
/// The worker no longer polls the database; this is the only wake-up it gets.
async fn wake_active_agents(
    store: &PostgresStore,
    supervisor: &Arc<AgentSupervisor>,
    woken: &mut HashMap<(Uuid, Uuid), (Option<String>, String, String)>,
) {
    let rows: Vec<(Uuid, Uuid, Option<String>, String, String)> = match sqlx::query_as(
        "select distinct a.agent_definition_id, t.id, t.stage, t.state, t.updated_at::text \
         from task_actors ac \
         join tasks t on t.id = ac.task_id \
         join task_agent_assignments a \
           on a.task_id = t.id and a.role = t.workflow || ':' || ac.role_key \
         join agent_definitions d on d.id = a.agent_definition_id and d.enabled \
         where ac.active and t.state = 'in_progress'",
    )
    .fetch_all(store.pool())
    .await
    {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(%error, "cannot list active agent tasks");
            return;
        }
    };
    let mut seen = std::collections::HashSet::new();
    for (agent_id, task_id, stage, state, updated_at) in rows {
        seen.insert((agent_id, task_id));
        let fingerprint = (stage, state, updated_at);
        if woken.get(&(agent_id, task_id)) == Some(&fingerprint) {
            continue;
        }
        woken.insert((agent_id, task_id), fingerprint);
        if let Err(error) = supervisor.wake(agent_id).await {
            tracing::warn!(agent_id = %agent_id, %error, "cannot wake agent");
        }
    }
    woken.retain(|key, _| seen.contains(key));
}

async fn administrator(store: &PostgresStore) -> Option<Account> {
    let accounts = AccountRepository::list(
        store,
        AccountFilter {
            kind: Some(AccountKind::Human),
            status: Some(AccountStatus::Active),
            text: None,
        },
    )
    .await
    .ok()?;
    accounts
        .into_iter()
        .find(|account| account.role == AccountRole::Admin)
}

async fn assign_ready_tasks(
    agents: &Arc<dyn AgentAdminUseCases>,
    tasks: &Arc<dyn TaskUseCases>,
    admin: &Account,
) -> Result<(), ServiceError> {
    let actor = admin.actor();
    for task in agents.ready_tasks(actor.clone(), None).await? {
        let mut can_start = true;
        let mut project_agents = agents.agents(actor.clone(), Some(task.project_id)).await?;

        for role in &task.roles {
            match role.kind {
                RoleKind::Agent => {
                    if role.agent.as_ref().is_some_and(|agent| agent.enabled) {
                        continue;
                    }
                    let role_key = format!("{}:{}", task.workflow, role.name);
                    // Agents of one role form a pool: try each idle agent and
                    // only create another one when all of them are busy. The
                    // cap keeps a project from growing agents without bound.
                    const MAX_AGENTS_PER_ROLE: usize = 10;
                    let role_agents: Vec<Uuid> = project_agents
                        .iter()
                        .filter(|definition| definition.enabled && definition.role == role_key)
                        .map(|definition| definition.id)
                        .collect();
                    let mut assigned = false;
                    for agent_id in &role_agents {
                        match agents
                            .assign_task(
                                actor.clone(),
                                AssignAgentToTask {
                                    task_id: task.task_id,
                                    role: role_key.clone(),
                                    agent_definition_id: *agent_id,
                                },
                            )
                            .await
                        {
                            Ok(()) => {
                                assigned = true;
                                break;
                            }
                            Err(error)
                                if error
                                    .to_string()
                                    .contains("already assigned to an active task") =>
                            {
                                continue;
                            }
                            Err(error) => return Err(error),
                        }
                    }
                    if assigned {
                        continue;
                    }
                    if role_agents.len() >= MAX_AGENTS_PER_ROLE {
                        can_start = false;
                        continue;
                    }
                    let definition = agents
                        .create_role_agent(
                            actor.clone(),
                            CreateRoleAgent {
                                task_id: task.task_id,
                                role: role_key.clone(),
                            },
                        )
                        .await?;
                    let agent_id = definition.id;
                    project_agents.push(definition);

                    agents
                        .assign_task(
                            actor.clone(),
                            AssignAgentToTask {
                                task_id: task.task_id,
                                role: role_key,
                                agent_definition_id: agent_id,
                            },
                        )
                        .await?;
                }
                RoleKind::Human => {
                    if role.actor.is_some() {
                        continue;
                    }
                    let Some(account_id) = role.candidates.first().copied() else {
                        tracing::warn!(
                            task_id = %task.task_id,
                            role = %role.name,
                            "no human candidate for role"
                        );
                        can_start = false;
                        continue;
                    };
                    tasks
                        .bind_actor(
                            task.project_id,
                            task.task_id,
                            RoleKey::new(role.name.clone()),
                            account_id,
                            admin.id,
                        )
                        .await?;
                }
            }
        }

        if can_start {
            tasks
                .send_operation(
                    task.project_id,
                    task.task_id,
                    admin.id,
                    OperationName::new(START_OPERATION),
                    format!("assign:{}", task.task_id),
                )
                .await?;
        }
    }
    Ok(())
}
