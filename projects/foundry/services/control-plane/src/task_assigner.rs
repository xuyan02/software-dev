//! Deterministic task assignment.
//!
//! A project has no dispatcher agent: one process-wide loop assigns an agent
//! to every agent role of every Ready task, binds eligible humans, and starts
//! the task. It never performs the task itself.

use foundry_adapter_postgres::PostgresStore;
use foundry_app::{
    AccountFilter, AccountRepository, AgentAdminUseCases, ServiceError, TaskUseCases,
};
use foundry_domain::{
    Account, AccountKind, AccountRole, AccountStatus, AssignAgentToTask, CreateAgentFromTemplate,
    OperationName, RoleKey, RoleKind, START_OPERATION,
};
use std::sync::Arc;
use std::time::Duration;

pub async fn run(
    store: Arc<PostgresStore>,
    agents: Arc<dyn AgentAdminUseCases>,
    tasks: Arc<dyn TaskUseCases>,
) {
    loop {
        match administrator(store.as_ref()).await {
            Some(admin) => {
                if let Err(error) = assign_ready_tasks(&agents, &tasks, &admin).await {
                    tracing::warn!(%error, "task assignment sweep failed");
                }
            }
            None => tracing::debug!("no active human administrator; skipping task assignment"),
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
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
                    let existing = project_agents
                        .iter()
                        .find(|definition| definition.enabled && definition.role == role_key)
                        .map(|definition| definition.id);

                    // A project has one enabled agent per role, and that agent
                    // can serve one active task at a time. If it is busy, this
                    // task waits instead of failing the sweep; the next sweep
                    // tries again once the active task finishes.
                    if let Some(agent_id) = existing {
                        match agents
                            .assign_task(
                                actor.clone(),
                                AssignAgentToTask {
                                    task_id: task.task_id,
                                    role: role_key.clone(),
                                    agent_definition_id: agent_id,
                                },
                            )
                            .await
                        {
                            Ok(()) => continue,
                            Err(error)
                                if error
                                    .to_string()
                                    .contains("already assigned to an active task") =>
                            {
                                can_start = false;
                                continue;
                            }
                            Err(error) => return Err(error),
                        }
                    }

                    let templates = agents
                        .templates(actor.clone(), Some(role_key.clone()))
                        .await?;
                    let Some(template) = templates.first() else {
                        tracing::warn!(
                            task_id = %task.task_id,
                            role = %role_key,
                            "no agent template for role"
                        );
                        can_start = false;
                        continue;
                    };
                    let definition = agents
                        .create_from_template(
                            actor.clone(),
                            CreateAgentFromTemplate {
                                task_id: task.task_id,
                                role: role_key.clone(),
                                template_id: template.id.clone(),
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
