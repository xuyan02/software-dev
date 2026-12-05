//! Long-lived iteration tasks: one per non-empty Issue pool.
//!
//! Reconciled on start, on every Issue change and every 30s. The pool filter is
//! what keeps this from reading a project's whole Issue history to compute a set
//! of at most seven pool names.

use foundry_adapter_postgres::PostgresStore;
use foundry_app::{
    IssueFilter, IssueUseCases, NewTask, ProjectFilter, ProjectRepository, TaskFilter,
    TaskUseCases, TaskViewer,
};
use foundry_domain::{OperationName, StageKey, TaskState, WorkflowId};

/// Ensure exactly one long-lived iteration task exists for each non-empty
/// Issue pool, and wake it when it is waiting for work.
#[derive(Clone, Copy)]
struct IterationSpec {
    workflow: &'static str,
    pool: &'static str,
    title: &'static str,
    description: &'static str,
    wake_role: &'static str,
}

const ITERATIONS: &[IterationSpec] = &[
    IterationSpec {
        workflow: "requirements_iteration",
        pool: "requirements",
        title: "需求设计迭代",
        description: "处理需求池中的 Issue。",
        wake_role: "dispatcher",
    },
    IterationSpec {
        workflow: "interaction_design_iteration",
        pool: "interaction",
        title: "交互设计迭代",
        description: "处理交互池中的 Issue。",
        wake_role: "dispatcher",
    },
    IterationSpec {
        workflow: "visual_design_iteration",
        pool: "visual",
        title: "视觉设计迭代",
        description: "处理视觉设计池中的 Issue。",
        wake_role: "dispatcher",
    },
    IterationSpec {
        workflow: "architecture_design_iteration",
        pool: "architecture_design",
        title: "架构设计迭代",
        description: "处理架构设计池中的 Issue。",
        wake_role: "dispatcher",
    },
    IterationSpec {
        workflow: "detailed_design_iteration",
        pool: "detailed_design",
        title: "详细设计迭代",
        description: "处理详细设计池中的 Issue。",
        wake_role: "dispatcher",
    },
    IterationSpec {
        workflow: "test_iteration",
        pool: "tests",
        title: "测试迭代",
        description: "处理测试池中的 Issue。",
        wake_role: "dispatcher",
    },
];

pub(crate) async fn reconcile_iterations(
    store: &PostgresStore,
    tasks: &dyn TaskUseCases,
    issues: &dyn IssueUseCases,
) {
    let projects = match ProjectRepository::list(store, ProjectFilter::default()).await {
        Ok(projects) => projects,
        Err(error) => {
            tracing::warn!(%error, "cannot list projects to reconcile iterations");
            return;
        }
    };
    for project in projects {
        let Some(root_id) = project.root_task_id else {
            continue;
        };
        let Some(owner) = project
            .members
            .iter()
            .find(|member| member.role == foundry_domain::ProjectRole::Owner)
        else {
            continue;
        };
        // Only pooled Issues can answer this question, so only they are read: the filter is
        // what keeps this reconcile - which runs per project on start, on every issue change
        // and every 30s - from reading the project's whole Issue history to compute a set of
        // at most seven pool names.
        let pooled_filter = IssueFilter {
            status: Some(foundry_domain::IssueStatus::Pooled),
            ..IssueFilter::default()
        };
        let pooled = match issues.list(project.id, pooled_filter).await {
            Ok(issues) => issues
                .into_iter()
                .filter_map(|issue| issue.pool.map(|pool| pool.as_str()))
                .collect::<std::collections::BTreeSet<_>>(),
            Err(error) => {
                tracing::warn!(project_id = %project.id, %error, "cannot list pooled Issues");
                continue;
            }
        };
        let root = match tasks.get(project.id, root_id, TaskViewer::system()).await {
            Ok(root) => Some(root),
            Err(error) => {
                tracing::warn!(project_id = %project.id, %error, "cannot read project root task");
                None
            }
        };
        // Projects started before the iteration split keep an old root task.
        // Its `created` block does not run again, so backfill the current
        // iterations here. Only active `software_development` roots get the
        // full set; other roots create an iteration when its pool has work.
        let backfill = root.as_ref().is_some_and(|root| {
            root.workflow.as_str() == "software_development"
                && !matches!(root.state, TaskState::Completed | TaskState::Failed)
        });
        for spec in ITERATIONS {
            if !backfill && !pooled.contains(spec.pool) {
                continue;
            }
            ensure_iteration_task(
                tasks,
                project.id,
                root_id,
                owner.account_id,
                spec,
                pooled.contains(spec.pool),
            )
            .await;
        }
    }
}

async fn ensure_iteration_task(
    tasks: &dyn TaskUseCases,
    project_id: uuid::Uuid,
    root_id: uuid::Uuid,
    owner_id: uuid::Uuid,
    spec: &IterationSpec,
    has_work: bool,
) {
    // The default filter leaves `limit` unset, which the Postgres adapter binds as `limit 100`
    // over `order by created_at` - the *oldest* hundred tasks of the project. A project that has
    // been through more than 100 rounds of this workflow never saw its current iteration task,
    // so `active` came out `None` and every reconcile pass created another one: several
    // iteration tasks then ran in parallel on the same pool. Ask for the whole history and take
    // the newest unfinished task.
    let filter = TaskFilter {
        workflow: Some(WorkflowId::new(spec.workflow)),
        limit: Some(i64::MAX),
        ..TaskFilter::default()
    };
    let active = match tasks.list(project_id, filter, TaskViewer::system()).await {
        Ok(tasks) => tasks
            .into_iter()
            .filter(|task| task.state != TaskState::Completed)
            .max_by_key(|task| task.created_at),
        Err(error) => {
            tracing::warn!(%project_id, %error, "cannot list iteration tasks");
            return;
        }
    };
    let Some(task) = active else {
        if let Err(error) = tasks
            .create_task(
                project_id,
                NewTask {
                    parent_id: root_id,
                    workflow: spec.workflow.to_string(),
                    title: spec.title.to_string(),
                    description: spec.description.to_string(),
                    input: serde_json::json!({}),
                },
                owner_id,
            )
            .await
        {
            tracing::warn!(%project_id, workflow = spec.workflow, %error, "cannot create iteration task");
        }
        return;
    };
    if !has_work || task.stage.as_ref().map(StageKey::as_str) != Some("waiting") {
        return;
    }
    let Some(actor) = task
        .actors
        .iter()
        .find(|actor| actor.role_key.as_str() == spec.wake_role && actor.active)
    else {
        tracing::warn!(task_id = %task.id, "waiting iteration has no active dispatcher");
        return;
    };
    if let Err(error) = tasks
        .send_operation(
            project_id,
            task.id,
            actor.account_id,
            OperationName::new("waiting:work_arrived"),
            format!("wake:{}", uuid::Uuid::now_v7()),
        )
        .await
    {
        tracing::warn!(task_id = %task.id, %error, "cannot wake waiting iteration");
    }
}
