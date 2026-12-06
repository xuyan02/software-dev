//! Integration tests against a real Postgres database.
//!
//! Set `TEST_DATABASE_URL` to run them:
//!
//! ```bash
//! TEST_DATABASE_URL=postgres://fornax:fornax@localhost:5432/fornax_test \
//!   cargo test -p fornax-adapter-postgres
//! ```
//!
//! Without the variable the tests report that they were skipped and pass, so
//! `cargo test --workspace` still works on a machine without Postgres. Every
//! test uses unique handles and names, so tests can run in parallel without
//! truncating shared tables.

use fornax_adapter_postgres::{
    PostgresEventSink, PostgresStore, PostgresTaskDispatcher, PostgresWorkflowCatalog,
};
use fornax_app::{
    AccountRepository, CodeCommentRepository, EventSink, FileQualityScoreRepository,
    GitMergeRequestRepository, IssueFilter, IssueRepository, MergeRequestHead,
    MergeRequestRepository, ProjectRepository, RepoError, TaskDispatcher, TaskFilter,
    TaskRelationRepository, TaskRepository, TaskService, TaskViewer, WorkflowCatalog,
};
use fornax_domain::{
    Account, AccountKind, AccountRole, Actor, ArcheMergeRequestDAO, CodeCommentDAO,
    CodeCommentReplyDAO, CodeCommentState, CreateAgentDefinition, DomainEvent, DomainEventKind,
    GitMergeRequestCheckDAO, GitMergeRequestDAO, GitMergeRequestDiffDAO, GitMergeRequestStatus,
    GitReviewAnchor, GitReviewCommentDAO, GitReviewThreadDAO, GitReviewThreadStatus, Issue,
    IssueComment, IssueKind, IssueSource, IssueSourceKind, OperationName, Project, ProjectRole,
    RoleKey, StageKey, TaskCommentDAO, TaskDAO, TaskState, WorkflowId,
};
use serde_json::json;
use std::sync::Arc;
use time::OffsetDateTime;
use uuid::Uuid;

async fn test_store() -> Option<PostgresStore> {
    let url = std::env::var("TEST_DATABASE_URL").ok()?;
    let database = url
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .split('?')
        .next()
        .unwrap_or_default();
    assert_ne!(
        database, "fornax",
        "TEST_DATABASE_URL must point at a dedicated test database, not the runtime database"
    );
    let store = PostgresStore::connect(&url)
        .await
        .expect("connect to TEST_DATABASE_URL");
    store.migrate().await.expect("apply migrations");
    store
        .seed_builtin_workflows()
        .await
        .expect("seed builtin workflows");
    Some(store)
}

fn suffix() -> String {
    let id = Uuid::now_v7().simple().to_string();
    id[id.len() - 8..].to_string()
}

fn account(prefix: &str) -> Account {
    Account::new(
        format!("{prefix}{}", suffix()),
        format!("{prefix} test"),
        AccountKind::Human,
        AccountRole::Member,
        None,
        Some("hash".to_string()),
    )
    .expect("valid account")
}

fn issue(project_id: Uuid, title: &str) -> Issue {
    Issue::new(
        project_id,
        title,
        "描述",
        IssueKind::Bug,
        IssueSource {
            kind: IssueSourceKind::Customer,
            reference: None,
        },
        Actor::human("reporter"),
    )
    .expect("valid issue")
}

#[tokio::test]
async fn aggregates_round_trip_with_optimistic_concurrency() {
    let Some(store) = test_store().await else {
        eprintln!("TEST_DATABASE_URL is unset; skipping Postgres integration test");
        return;
    };

    let alice = account("alice");
    AccountRepository::insert(&store, &alice, &[])
        .await
        .unwrap();
    let loaded = AccountRepository::get(&store, alice.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(loaded.handle, alice.handle);
    assert_eq!(
        AccountRepository::get_by_handle(&store, &alice.handle.to_uppercase())
            .await
            .unwrap()
            .unwrap()
            .id,
        alice.id
    );
    assert!(matches!(
        AccountRepository::insert(&store, &alice, &[]).await,
        Err(RepoError::Duplicate(_))
    ));

    let project = Project::new(
        format!("Database project {}", suffix()),
        Some("persisted".to_string()),
        "git@example.com:test/repo.git",
        alice.id,
    )
    .unwrap();
    ProjectRepository::insert(&store, &project).await.unwrap();
    let loaded = ProjectRepository::get(&store, project.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(loaded.role_of(alice.id), Some(ProjectRole::Owner));
    assert_eq!(loaded.description.as_deref(), Some("persisted"));

    let mut issue = issue(project.id, "退款太慢");
    issue.comments.push(IssueComment {
        id: Uuid::now_v7(),
        author: Actor::human("reviewer"),
        body: "已复现".to_string(),
        internal: false,
        created_at: OffsetDateTime::now_utc(),
    });
    IssueRepository::insert(&store, &issue).await.unwrap();
    issue.title = "退款很慢".to_string();
    issue.version = 2;
    IssueRepository::save(&store, &issue, 1).await.unwrap();
    let stale = IssueRepository::save(&store, &issue, 1).await;
    assert!(matches!(stale, Err(RepoError::Conflict { .. })));

    let loaded = IssueRepository::get(&store, issue.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(loaded.title, "退款很慢");
    assert_eq!(loaded.comments.len(), 1);
    assert_eq!(loaded.comments[0].body, "已复现");

    let projected_comments: i64 =
        sqlx::query_scalar("select count(*) from issue_comments where issue_id = $1")
            .bind(issue.id)
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(projected_comments, 1);

    let bugs = IssueRepository::list(
        &store,
        project.id,
        IssueFilter {
            kind: Some(IssueKind::Bug),
            text: Some("很慢".to_string()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(bugs.len(), 1);
    assert_eq!(bugs[0].id, issue.id);
}

/// Appending a comment bumps the `version` column and only the `comments` key
/// in the body. `get` must answer the column version; answering the stale body
/// one made every transition issued from that read fail its compare-and-swap
/// (`version_conflict: expected 2, current is 3`), so verified issues never
/// reached `resolved`/`closed`.
#[tokio::test]
async fn a_comment_does_not_leave_get_answering_a_stale_version() {
    let Some(store) = test_store().await else {
        eprintln!("TEST_DATABASE_URL is unset; skipping Postgres integration test");
        return;
    };
    let owner = account("issue-comment-version");
    AccountRepository::insert(&store, &owner, &[])
        .await
        .unwrap();
    let project = Project::new(
        format!("Comment version project {}", suffix()),
        None,
        "git@example.com:test/repo.git",
        owner.id,
    )
    .unwrap();
    ProjectRepository::insert(&store, &project).await.unwrap();
    let issue = issue(project.id, "评论后版本一致");
    IssueRepository::insert(&store, &issue).await.unwrap();

    let comment = IssueComment {
        id: Uuid::now_v7(),
        author: Actor::human("reviewer"),
        body: "已复现".to_string(),
        internal: false,
        created_at: OffsetDateTime::now_utc(),
    };
    IssueRepository::add_comment(&store, issue.id, &comment, issue.version, &[])
        .await
        .unwrap();

    let loaded = IssueRepository::get(&store, issue.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        loaded.version, 2,
        "get answered the stale body version after a comment append"
    );
    assert_eq!(loaded.comments.len(), 1);
}

#[tokio::test]
async fn events_are_written() {
    let Some(store) = test_store().await else {
        eprintln!("TEST_DATABASE_URL is unset; skipping Postgres integration test");
        return;
    };
    let sink = PostgresEventSink::new(store.pool().clone());
    let event = DomainEvent::new(
        DomainEventKind::IssueCreated,
        Uuid::now_v7(),
        Actor::human("reporter"),
        json!({ "title": "persisted" }),
    );
    sink.publish(std::slice::from_ref(&event)).await.unwrap();

    let events: i64 = sqlx::query_scalar("select count(*) from events where id = $1")
        .bind(event.id)
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(events, 1);
}

#[tokio::test]
async fn task_workflow_persists_effects_events_and_input_idempotency() {
    let Some(store) = test_store().await else {
        eprintln!("TEST_DATABASE_URL is unset; skipping Postgres integration test");
        return;
    };
    let store = Arc::new(store);
    let workflows: Arc<dyn WorkflowCatalog> =
        Arc::new(PostgresWorkflowCatalog::new(store.pool().clone()));
    let dispatcher = Arc::new(PostgresTaskDispatcher::new(
        store.pool().clone(),
        workflows.clone(),
    ));
    let repository: Arc<dyn TaskRepository> = store.clone();
    let tasks = TaskService::new(repository, dispatcher.clone(), workflows);

    let owner = account("owner");
    AccountRepository::insert(&*store, &owner, &[])
        .await
        .unwrap();
    let mut project = Project::new(
        format!("Tasks {}", suffix()),
        None,
        "git@example.com:test/repo.git",
        owner.id,
    )
    .unwrap();
    let mut root = TaskDAO::new(
        project.id,
        None,
        WorkflowId::new("project"),
        1,
        "Project goal",
        OffsetDateTime::now_utc(),
    );
    project.root_task_id = Some(root.id);
    root.state = TaskState::Pending;
    let event = DomainEvent::new(
        DomainEventKind::TaskCreated,
        root.id,
        Actor::System,
        json!({
            "workflow": root.workflow,
            "workflow_version": root.workflow_version,
            "title": root.title,
            "parent_id": null,
            "dependencies": [],
        }),
    );
    ProjectRepository::insert_with_root(&*store, &project, &root, &[event])
        .await
        .unwrap();
    dispatcher.process_pending(100).await.unwrap();

    let children = TaskRepository::list(
        &*store,
        project.id,
        TaskFilter {
            parent_id: Some(root.id),
            ..TaskFilter::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(children.len(), 1);
    let child = children[0].task.clone();
    assert_eq!(child.workflow.as_str(), "goal_clarification");

    // The child has no dependencies, so the scheduler wakes it once.
    dispatcher.dispatch_ready().await.unwrap();
    dispatcher.process_pending(100).await.unwrap();
    let child_after = TaskRepository::get(&*store, child.id)
        .await
        .unwrap()
        .expect("child task");
    assert_eq!(child_after.stage.as_deref(), Some("clarification"));
    let child_view = tasks
        .get(project.id, child.id, TaskViewer::system())
        .await
        .unwrap();
    assert!(
        child_view
            .operations
            .iter()
            .any(|operation| operation.kind == DomainEventKind::DispatchRequested)
    );

    // The child's `task.created` action creates the clarification Issue and
    // links it to the Task in the same transaction.
    let issues = IssueRepository::list(&*store, project.id, IssueFilter::default())
        .await
        .unwrap();
    let issue = issues
        .iter()
        .find(|issue| issue.title == "Project clarification: Project goal")
        .expect("clarification issue");
    assert_eq!(issue.kind, IssueKind::Question);
    let relations = TaskRelationRepository::task_issue_relations(&*store, child.id)
        .await
        .unwrap();
    assert!(
        relations
            .iter()
            .any(|relation| { relation.issue_id == issue.id && relation.released_at.is_none() })
    );

    // The clarifier role is an agent role with no actor bound and no
    // assignment. The Task Dispatcher sees the Ready task itself and decides.
    let ready = store.list_ready_tasks(Some(project.id)).await.unwrap();
    let view = ready
        .iter()
        .find(|view| view.task_id == child.id)
        .expect("ready task");
    assert!(view.roles.iter().any(|role| {
        role.name == "clarifier"
            && role.kind == fornax_domain::RoleKind::Agent
            && role.agent.is_none()
    }));
    assert!(view.roles.iter().any(|role| {
        role.name == "writer" && role.kind == fornax_domain::RoleKind::Agent && role.agent.is_none()
    }));
    assert!(view.roles.iter().any(|role| {
        role.name == "style_reviewer"
            && role.kind == fornax_domain::RoleKind::Agent
            && role.agent.is_none()
    }));
    assert!(view.roles.iter().any(|role| {
        role.name == "content_reviewer"
            && role.kind == fornax_domain::RoleKind::Agent
            && role.agent.is_none()
    }));

    // Assigning a clarifier and starting the task activates the worker run.
    let clarifier_account = Account::new(
        format!("clarifier{}", suffix()),
        "clarifier test",
        AccountKind::Agent,
        AccountRole::Member,
        None,
        Some("hash".to_string()),
    )
    .unwrap();
    AccountRepository::insert(&*store, &clarifier_account, &[])
        .await
        .unwrap();
    let clarifier = store
        .insert_agent_definition(
            &CreateAgentDefinition {
                name: format!("Clarifier {}", suffix()),
                account_handle: clarifier_account.handle.clone(),
                role: "goal_clarification:clarifier".to_string(),
                project_id: project.id,
                model_base_url: "http://127.0.0.1:11434/v1".to_string(),
                model_name: "test-model".to_string(),
                api_key_env: "OPENAI_API_KEY".to_string(),
                system_prompt: "Clarify the project.".to_string(),
                tools: Vec::new(),
                shell: false,
                skills: Vec::new(),
                enabled: true,
            },
            clarifier_account.id,
            &format!("Clarifier {}", suffix()),
        )
        .await
        .unwrap();
    store
        .assign_task(child.id, "goal_clarification:clarifier", clarifier.id)
        .await
        .unwrap();
    let ready = store.list_ready_tasks(Some(project.id)).await.unwrap();
    let view = ready
        .iter()
        .find(|view| view.task_id == child.id)
        .expect("task stays Ready until started");
    let role = view
        .roles
        .iter()
        .find(|role| role.name == "clarifier")
        .expect("clarifier role");
    assert!(
        role.agent
            .as_ref()
            .is_some_and(|agent| agent.agent_definition_id == clarifier.id && agent.enabled)
    );
    sqlx::query("update tasks set state = 'in_progress', updated_at = now() where id = $1")
        .bind(child.id)
        .execute(store.pool())
        .await
        .unwrap();
    let assigned = store.assigned_active_tasks(clarifier.id).await.unwrap();
    assert!(assigned.iter().any(|task| task.task_id == child.id));
    let clarifier_member: Option<String> = sqlx::query_scalar(
        "select role from project_members where project_id = $1 and account_id = $2",
    )
    .bind(project.id)
    .bind(clarifier_account.id)
    .fetch_optional(store.pool())
    .await
    .unwrap();
    assert_eq!(clarifier_member.as_deref(), Some("member"));

    tasks
        .bind_actor(
            project.id,
            child.id,
            RoleKey::new("clarifier"),
            owner.id,
            owner.id,
        )
        .await
        .unwrap();
    tasks
        .bind_actor(
            project.id,
            child.id,
            RoleKey::new("writer"),
            owner.id,
            owner.id,
        )
        .await
        .unwrap();
    tasks
        .bind_actor(
            project.id,
            child.id,
            RoleKey::new("style_reviewer"),
            owner.id,
            owner.id,
        )
        .await
        .unwrap();
    tasks
        .bind_actor(
            project.id,
            child.id,
            RoleKey::new("content_reviewer"),
            owner.id,
            owner.id,
        )
        .await
        .unwrap();
    tasks
        .bind_actor(
            project.id,
            child.id,
            RoleKey::new("acceptor"),
            owner.id,
            owner.id,
        )
        .await
        .unwrap();

    for (index, operation) in [
        "started",
        "completed",
        "started",
        "completed",
        "approved",
        "approved",
        "approved",
    ]
    .iter()
    .enumerate()
    {
        tasks
            .send_operation(
                project.id,
                child.id,
                owner.id,
                OperationName::new(*operation),
                format!("{}:{index}:{operation}", child.id),
            )
            .await
            .unwrap();
    }
    // Replaying the accepted idempotency key is a successful no-op.
    tasks
        .send_operation(
            project.id,
            child.id,
            owner.id,
            OperationName::new("approved"),
            format!("{}:6:approved", child.id),
        )
        .await
        .unwrap();

    let done = tasks
        .get(project.id, child.id, TaskViewer::system())
        .await
        .unwrap();
    assert_eq!(done.state, TaskState::Completed);
    assert_eq!(done.result.as_deref(), Some("approved"));
    assert!(done.actors.iter().all(|actor| !actor.active));
    assert_eq!(done.operations[0].kind, DomainEventKind::TaskCompleted);

    dispatcher.process_pending(100).await.unwrap();

    let root = tasks
        .get(project.id, root.id, TaskViewer::system())
        .await
        .unwrap();
    assert_eq!(root.stage.as_deref(), Some("requirements_analysis"));
    assert_eq!(root.state, TaskState::InProgress);
}
#[tokio::test]
async fn goal_clarification_is_valid() {
    let Some(store) = test_store().await else {
        eprintln!("TEST_DATABASE_URL is unset; skipping Postgres integration test");
        return;
    };

    let body: serde_json::Value = sqlx::query_scalar(
        "select body from workflow_versions \
         where workflow_id = 'goal_clarification' and version = 1",
    )
    .fetch_one(store.pool())
    .await
    .expect("goal_clarification v1");
    let body: fornax_domain::WorkflowBody =
        serde_json::from_value(body).expect("v1 body is a workflow AST");
    let validation = fornax_domain::validate(&body, &|_| true);
    assert!(validation.is_valid(), "{:?}", validation.errors);
    assert_eq!(body.roles[0].name, "clarifier");
    assert_eq!(body.roles[0].kind, fornax_domain::RoleKind::Agent);

    let project: serde_json::Value = sqlx::query_scalar(
        "select body from workflow_versions where workflow_id = 'project' and version = 1",
    )
    .fetch_one(store.pool())
    .await
    .expect("project v1");
    let project: fornax_domain::WorkflowBody =
        serde_json::from_value(project).expect("project body is a workflow AST");
    let validation = fornax_domain::validate(&project, &|_| true);
    assert!(validation.is_valid(), "{:?}", validation.errors);
    let action = project.stages[0]
        .events
        .iter()
        .find(|event| event.event == fornax_domain::EventKind::TaskCreated)
        .map(|event| event.action.as_str())
        .expect("project task.created action");
    assert!(action.contains("create_issue("));
    assert!(action.contains("task_workflow = 'goal_clarification'"));
}

#[tokio::test]
async fn deleting_a_project_removes_scoped_rows_and_events() {
    let Some(store) = test_store().await else {
        eprintln!("TEST_DATABASE_URL is unset; skipping Postgres integration test");
        return;
    };

    let owner = account("delete-owner");
    AccountRepository::insert(&store, &owner, &[])
        .await
        .unwrap();
    let mut project = Project::new(
        format!("Delete project {}", suffix()),
        None,
        "git@example.com:test/repo.git",
        owner.id,
    )
    .unwrap();
    let mut root = TaskDAO::new(
        project.id,
        None,
        WorkflowId::new("project"),
        1,
        "Project goal",
        OffsetDateTime::now_utc(),
    );
    project.root_task_id = Some(root.id);
    root.state = TaskState::Pending;
    let root_event = DomainEvent::new(
        DomainEventKind::TaskCreated,
        root.id,
        Actor::System,
        json!({
            "workflow": root.workflow,
            "workflow_version": root.workflow_version,
            "title": root.title,
            "parent_id": null,
            "dependencies": [],
        }),
    );
    ProjectRepository::insert_with_root(&store, &project, &root, &[root_event])
        .await
        .unwrap();

    let mut issue = issue(project.id, "delete with the project");
    issue.comments.push(IssueComment {
        id: Uuid::now_v7(),
        author: Actor::human("reporter"),
        body: "comment".to_string(),
        internal: false,
        created_at: OffsetDateTime::now_utc(),
    });
    IssueRepository::insert(&store, &issue).await.unwrap();

    PostgresEventSink::new(store.pool().clone())
        .publish(&[DomainEvent::new(
            DomainEventKind::IssueCreated,
            issue.id,
            Actor::System,
            json!({}),
        )])
        .await
        .unwrap();
    TaskRelationRepository::bind_issue(&store, issue.id, root.id, OffsetDateTime::now_utc())
        .await
        .unwrap();

    let stale = ProjectRepository::delete(&store, project.id, project.version + 1).await;
    assert!(matches!(stale, Err(RepoError::Conflict { .. })));

    ProjectRepository::delete(&store, project.id, project.version)
        .await
        .unwrap();

    assert!(
        ProjectRepository::get(&store, project.id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        TaskRepository::get(&store, root.id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        IssueRepository::get(&store, issue.id)
            .await
            .unwrap()
            .is_none()
    );

    let remaining: i64 = sqlx::query_scalar(
        "select (select count(*) from project_members where project_id = $1) \
              + (select count(*) from issue_comments where issue_id = $2) \
              + (select count(*) from issue_task_relations where task_id = $3) \
              + (select count(*) from code_comment_task_relations where task_id = $3) \
              + (select count(*) from events \
                 where project_id = $1 or aggregate_id in ($1, $2, $3))",
    )
    .bind(project.id)
    .bind(issue.id)
    .bind(root.id)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(remaining, 0);
}

#[tokio::test]
async fn ready_tasks_include_pending_role_less_workflows() {
    let Some(store) = test_store().await else {
        eprintln!("TEST_DATABASE_URL is unset; skipping Postgres integration test");
        return;
    };
    let store = Arc::new(store);
    let owner = account("owner");
    AccountRepository::insert(&*store, &owner, &[])
        .await
        .unwrap();
    let mut project = Project::new(
        format!("Roleless {}", suffix()),
        None,
        "git@example.com:test/repo.git",
        owner.id,
    )
    .unwrap();
    let mut root = TaskDAO::new(
        project.id,
        None,
        WorkflowId::new("software_development"),
        1,
        "Software development",
        OffsetDateTime::now_utc(),
    );
    root.state = TaskState::Pending;
    root.stage = Some(StageKey::new("running"));
    project.root_task_id = Some(root.id);
    let event = DomainEvent::new(
        DomainEventKind::TaskCreated,
        root.id,
        Actor::System,
        json!({
            "workflow": root.workflow,
            "workflow_version": root.workflow_version,
            "title": root.title,
            "parent_id": null,
            "dependencies": [],
        }),
    );
    ProjectRepository::insert_with_root(&*store, &project, &root, &[event])
        .await
        .unwrap();

    let ready = store.list_ready_tasks(Some(project.id)).await.unwrap();
    let view = ready
        .iter()
        .find(|view| view.task_id == root.id)
        .expect("role-less task is ready");
    assert!(view.roles.is_empty());
    assert_eq!(view.workflow, "software_development");
}

/// The memory adapter's `deleting_a_project_takes_the_review_rows_that_name_its_merge_requests`
/// and `deleting_the_project_of_a_task_clears_the_task_of_another_projects_request`:
/// `arche_merge_requests` keys `project_id` and `task_id` to the two rows independently (both
/// `on delete cascade`), `git_merge_requests.task_id` is `on delete set null` and its threads,
/// comments, checks and diffs cascade from the request (`0048`, `0072`). A request may name one
/// project while its task belongs to another; deleting the task's project takes the arche
/// request with the task, keeps the git request without the task, and takes the threads,
/// comments, checks and diff of a request of the deleted project even when they name the kept
/// one. Both adapters have to end at the same visible state.
#[tokio::test]
async fn deleting_a_project_takes_the_review_rows_that_name_its_merge_requests() {
    let Some(store) = test_store().await else {
        eprintln!("TEST_DATABASE_URL is unset; skipping Postgres integration test");
        return;
    };

    let owner = account("request-cascade-owner");
    AccountRepository::insert(&store, &owner, &[])
        .await
        .unwrap();
    let kept = Project::new(
        format!("Kept project {}", suffix()),
        None,
        "git@example.com:test/kept.git",
        owner.id,
    )
    .unwrap();
    ProjectRepository::insert(&store, &kept).await.unwrap();
    let removed = Project::new(
        format!("Removed project {}", suffix()),
        None,
        "git@example.com:test/removed.git",
        owner.id,
    )
    .unwrap();
    ProjectRepository::insert(&store, &removed).await.unwrap();
    let task = TaskDAO::new(
        removed.id,
        None,
        WorkflowId::new("project"),
        1,
        "Removed project goal",
        OffsetDateTime::now_utc(),
    );
    TaskRepository::insert(&store, &task, &[], &[])
        .await
        .unwrap();

    let now = OffsetDateTime::now_utc();
    // `(kept, removed's task)`: the arche request cascades from the task.
    let arche_request = ArcheMergeRequestDAO {
        id: Uuid::now_v7(),
        project_id: kept.id,
        title: "Merge the removal".to_string(),
        description: String::new(),
        source_branch: "code/task".to_string(),
        target_branch: "master".to_string(),
        source_commit: "a".repeat(64),
        target_commit: "b".repeat(64),
        task_id: task.id,
        merge_commit: None,
        approved_content_digest: None,
        approved_source_commit: None,
        approved_by: None,
        approved_at: None,
        created_by: owner.id,
        created_at: now,
        updated_at: now,
    };
    MergeRequestRepository::insert(&store, &arche_request)
        .await
        .unwrap();
    let git_request = |project_id: Uuid, task_id: Option<Uuid>| GitMergeRequestDAO {
        id: Uuid::now_v7(),
        project_id,
        task_id,
        title: "Review the removal".to_string(),
        description: String::new(),
        source_branch: "code/task".to_string(),
        target_branch: "master".to_string(),
        base_commit: "base".to_string(),
        head_commit: "head".to_string(),
        status: GitMergeRequestStatus::Open,
        created_by: owner.id,
        created_at: now,
        updated_at: now,
        approved_by: None,
        approved_at: None,
        merge_commit: None,
        merged_by: None,
        merged_at: None,
        delivery_url: None,
    };
    // `(kept, removed's task)` again, on the git side: this task column is
    // `on delete set null`, so the request stays.
    let kept_request = git_request(kept.id, Some(task.id));
    GitMergeRequestRepository::insert(&store, &kept_request)
        .await
        .unwrap();
    // A request of `removed` whose thread, comment, check and diff all name `kept`.
    let removed_request = git_request(removed.id, None);
    GitMergeRequestRepository::insert(&store, &removed_request)
        .await
        .unwrap();
    let thread = GitReviewThreadDAO {
        id: Uuid::now_v7(),
        project_id: kept.id,
        merge_request_id: removed_request.id,
        anchor_commit: removed_request.head_commit.clone(),
        anchor: GitReviewAnchor::General,
        status: GitReviewThreadStatus::Open,
        author_kind: owner.kind.as_str().to_string(),
        author_id: owner.id,
        blocking: false,
        created_at: now,
        resolved_by: None,
        resolved_at: None,
        resolution: None,
    };
    let comment = GitReviewCommentDAO {
        id: Uuid::now_v7(),
        project_id: kept.id,
        merge_request_id: removed_request.id,
        thread_id: thread.id,
        author_kind: owner.kind.as_str().to_string(),
        author_id: owner.id,
        body: "follows the request".to_string(),
        created_at: now,
    };
    GitMergeRequestRepository::insert_thread(&store, &thread, &comment)
        .await
        .unwrap();
    let check = GitMergeRequestCheckDAO {
        id: Uuid::now_v7(),
        project_id: kept.id,
        merge_request_id: removed_request.id,
        kind: "test".to_string(),
        command: "cargo test".to_string(),
        exit_code: Some(0),
        summary: String::new(),
        log: String::new(),
        commit: removed_request.head_commit.clone(),
        created_at: now,
    };
    GitMergeRequestRepository::insert_check(&store, &check)
        .await
        .unwrap();
    let diff = GitMergeRequestDiffDAO {
        id: Uuid::now_v7(),
        project_id: kept.id,
        merge_request_id: removed_request.id,
        base_commit: "base".to_string(),
        head_commit: "head".to_string(),
        patch: String::new(),
        created_at: now,
    };
    GitMergeRequestRepository::save_diff(&store, &diff)
        .await
        .unwrap();

    ProjectRepository::delete(&store, removed.id, removed.version)
        .await
        .unwrap();

    assert!(
        ProjectRepository::get(&store, kept.id)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        MergeRequestRepository::get(&store, kept.id, arche_request.id)
            .await
            .unwrap()
            .is_none(),
        "the arche request of a deleted task was left behind"
    );
    let stored_request = GitMergeRequestRepository::get(&store, kept.id, kept_request.id)
        .await
        .unwrap();
    assert!(
        stored_request.is_some(),
        "the git request naming the kept project was deleted with the task"
    );
    assert_eq!(
        stored_request.and_then(|request| request.task_id),
        None,
        "the git request of a deleted task kept its task id"
    );
    assert!(
        GitMergeRequestRepository::get(&store, kept.id, removed_request.id)
            .await
            .unwrap()
            .is_none(),
        "the git request of the deleted project was left behind"
    );
    assert!(
        GitMergeRequestRepository::thread(&store, kept.id, removed_request.id, thread.id)
            .await
            .unwrap()
            .is_none(),
        "the thread of the deleted project's request was left behind"
    );
    assert!(
        GitMergeRequestRepository::comments(&store, kept.id, removed_request.id)
            .await
            .unwrap()
            .is_empty(),
        "the comment of the deleted project's request was left behind"
    );
    assert!(
        GitMergeRequestRepository::checks_at_commit(
            &store,
            kept.id,
            removed_request.id,
            &removed_request.head_commit
        )
        .await
        .unwrap()
        .is_empty(),
        "the check of the deleted project's request was left behind"
    );
    assert!(
        GitMergeRequestRepository::latest_diff(&store, kept.id, removed_request.id)
            .await
            .unwrap()
            .is_none(),
        "the diff of the deleted project's request was left behind"
    );
}

/// A project, its owner and an open merge request with no task, for the review-write tests
/// below.
async fn project_with_request(
    store: &PostgresStore,
    prefix: &str,
) -> (Account, Project, GitMergeRequestDAO) {
    let owner = account(prefix);
    AccountRepository::insert(store, &owner, &[]).await.unwrap();
    let project = Project::new(
        format!("{prefix} {}", suffix()),
        None,
        "git@example.com:test/repo.git",
        owner.id,
    )
    .unwrap();
    ProjectRepository::insert(store, &project).await.unwrap();
    let now = OffsetDateTime::now_utc();
    let request = GitMergeRequestDAO {
        id: Uuid::now_v7(),
        project_id: project.id,
        task_id: None,
        title: "Review the change".to_string(),
        description: String::new(),
        source_branch: "code/task".to_string(),
        target_branch: "master".to_string(),
        base_commit: "base".to_string(),
        head_commit: "head".to_string(),
        status: GitMergeRequestStatus::Open,
        created_by: owner.id,
        created_at: now,
        updated_at: now,
        approved_by: None,
        approved_at: None,
        merge_commit: None,
        merged_by: None,
        merged_at: None,
        delivery_url: None,
    };
    GitMergeRequestRepository::insert(store, &request)
        .await
        .unwrap();
    (owner, project, request)
}

/// The memory adapter's `a_duplicate_issue_id_is_a_conflict`: `issues.id` is the primary key, so
/// the second insert is a unique violation that `map_write_error` answers with `Duplicate` - the
/// same error class on either backend, not a 500 from the database alone.
#[tokio::test]
async fn a_duplicate_issue_id_is_a_conflict() {
    let Some(store) = test_store().await else {
        eprintln!("TEST_DATABASE_URL is unset; skipping Postgres integration test");
        return;
    };

    let owner = account("duplicate-issue-owner");
    AccountRepository::insert(&store, &owner, &[])
        .await
        .unwrap();
    let project = Project::new(
        format!("Duplicate issue project {}", suffix()),
        None,
        "git@example.com:test/repo.git",
        owner.id,
    )
    .unwrap();
    ProjectRepository::insert(&store, &project).await.unwrap();

    let entry = issue(project.id, "duplicate id");
    IssueRepository::insert(&store, &entry).await.unwrap();
    assert!(matches!(
        IssueRepository::insert(&store, &entry).await,
        Err(RepoError::Duplicate(_))
    ));
    assert!(
        IssueRepository::list(&store, project.id, IssueFilter::default())
            .await
            .unwrap()
            .iter()
            .filter(|stored| stored.id == entry.id)
            .count()
            == 1,
        "the refused insert must not add a second row"
    );
}

/// The memory adapter's `a_duplicate_task_id_is_a_conflict`: `tasks.id` is the primary key as
/// well, and `TaskRepository::insert` of an id that is already stored is `Duplicate` in both
/// backends.
#[tokio::test]
async fn a_duplicate_task_id_is_a_conflict() {
    let Some(store) = test_store().await else {
        eprintln!("TEST_DATABASE_URL is unset; skipping Postgres integration test");
        return;
    };

    let owner = account("duplicate-task-owner");
    AccountRepository::insert(&store, &owner, &[])
        .await
        .unwrap();
    let project = Project::new(
        format!("Duplicate task project {}", suffix()),
        None,
        "git@example.com:test/repo.git",
        owner.id,
    )
    .unwrap();
    ProjectRepository::insert(&store, &project).await.unwrap();

    let task = TaskDAO::new(
        project.id,
        None,
        WorkflowId::new("project"),
        1,
        "duplicate id",
        OffsetDateTime::now_utc(),
    );
    TaskRepository::insert(&store, &task, &[], &[])
        .await
        .unwrap();
    assert!(matches!(
        TaskRepository::insert(&store, &task, &[], &[]).await,
        Err(RepoError::Duplicate(_))
    ));
    let stored: i64 = sqlx::query_scalar("select count(*) from tasks where id = $1")
        .bind(task.id)
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(stored, 1, "the refused insert must not add a second row");
}

/// The memory adapter's `a_replayed_review_comment_id_is_refused`, first half: `git_review_comments.id`
/// is the primary key (`0072_git_merge_requests.sql`), so reusing an id is a unique violation
/// that has to reach the caller as `Duplicate` and leave the first comment untouched - a silent
/// replacement would rewrite the body, author and audit columns of a comment already reviewed.
#[tokio::test]
async fn a_replayed_review_comment_id_is_refused() {
    let Some(store) = test_store().await else {
        eprintln!("TEST_DATABASE_URL is unset; skipping Postgres integration test");
        return;
    };

    let owner = account("review-comment-owner");
    AccountRepository::insert(&store, &owner, &[])
        .await
        .unwrap();
    let project = Project::new(
        format!("Review comments project {}", suffix()),
        None,
        "git@example.com:test/repo.git",
        owner.id,
    )
    .unwrap();
    ProjectRepository::insert(&store, &project).await.unwrap();

    let now = OffsetDateTime::now_utc();
    let request = GitMergeRequestDAO {
        id: Uuid::now_v7(),
        project_id: project.id,
        task_id: None,
        title: "Review the change".to_string(),
        description: String::new(),
        source_branch: "code/task".to_string(),
        target_branch: "master".to_string(),
        base_commit: "base".to_string(),
        head_commit: "head".to_string(),
        status: GitMergeRequestStatus::Open,
        created_by: owner.id,
        created_at: now,
        updated_at: now,
        approved_by: None,
        approved_at: None,
        merge_commit: None,
        merged_by: None,
        merged_at: None,
        delivery_url: None,
    };
    GitMergeRequestRepository::insert(&store, &request)
        .await
        .unwrap();

    let thread = GitReviewThreadDAO {
        id: Uuid::now_v7(),
        project_id: project.id,
        merge_request_id: request.id,
        anchor_commit: request.head_commit.clone(),
        anchor: GitReviewAnchor::General,
        status: GitReviewThreadStatus::Open,
        author_kind: owner.kind.as_str().to_string(),
        author_id: owner.id,
        blocking: false,
        created_at: now,
        resolved_by: None,
        resolved_at: None,
        resolution: None,
    };
    let comment = GitReviewCommentDAO {
        id: Uuid::now_v7(),
        project_id: project.id,
        merge_request_id: request.id,
        thread_id: thread.id,
        author_kind: owner.kind.as_str().to_string(),
        author_id: owner.id,
        body: "first comment".to_string(),
        created_at: now,
    };
    GitMergeRequestRepository::insert_thread(&store, &thread, &comment)
        .await
        .unwrap();

    let mut duplicate = comment.clone();
    duplicate.body = "overwrite the first comment".to_string();
    assert!(matches!(
        GitMergeRequestRepository::add_comment(&store, &duplicate).await,
        Err(RepoError::Duplicate(_))
    ));

    let stored = GitMergeRequestRepository::comments(&store, project.id, request.id)
        .await
        .unwrap();
    assert_eq!(stored.len(), 1, "the refused write must not add a row");
    assert_eq!(stored[0].body, "first comment");
}

/// The memory adapter's `a_replayed_review_comment_id_is_refused`, second half: the same primary
/// key reached through `insert_thread`, which writes a thread and its first comment in one
/// transaction. The second call stores its thread and then hits the unique violation on the
/// comment, and the uncommitted thread rolls back with it, so the refused call leaves the first
/// thread and its comment exactly as they were stored - the state the memory adapter reaches by
/// checking the id before it writes either row.
#[tokio::test]
async fn insert_thread_also_refuses_a_replayed_comment_id() {
    let Some(store) = test_store().await else {
        eprintln!("TEST_DATABASE_URL is unset; skipping Postgres integration test");
        return;
    };

    let (owner, project, request) = project_with_request(&store, "thread-dup").await;
    let now = OffsetDateTime::now_utc();
    let first_thread = GitReviewThreadDAO {
        id: Uuid::now_v7(),
        project_id: project.id,
        merge_request_id: request.id,
        anchor_commit: request.head_commit.clone(),
        anchor: GitReviewAnchor::General,
        status: GitReviewThreadStatus::Open,
        author_kind: owner.kind.as_str().to_string(),
        author_id: owner.id,
        blocking: false,
        created_at: now,
        resolved_by: None,
        resolved_at: None,
        resolution: None,
    };
    let first_comment = GitReviewCommentDAO {
        id: Uuid::now_v7(),
        project_id: project.id,
        merge_request_id: request.id,
        thread_id: first_thread.id,
        author_kind: owner.kind.as_str().to_string(),
        author_id: owner.id,
        body: "first comment".to_string(),
        created_at: now,
    };
    GitMergeRequestRepository::insert_thread(&store, &first_thread, &first_comment)
        .await
        .unwrap();

    let second_thread = GitReviewThreadDAO {
        id: Uuid::now_v7(),
        ..first_thread.clone()
    };
    let second_comment = GitReviewCommentDAO {
        id: first_comment.id,
        thread_id: second_thread.id,
        body: "overwrite the first comment".to_string(),
        ..first_comment.clone()
    };

    assert!(matches!(
        GitMergeRequestRepository::insert_thread(&store, &second_thread, &second_comment).await,
        Err(RepoError::Duplicate(_))
    ));

    let threads = GitMergeRequestRepository::threads(&store, project.id, request.id)
        .await
        .unwrap();
    assert_eq!(threads.len(), 1, "the refused thread must not be stored");
    assert_eq!(threads[0].id, first_thread.id);
    let comments = GitMergeRequestRepository::comments(&store, project.id, request.id)
        .await
        .unwrap();
    assert_eq!(comments.len(), 1, "the refused comment must not add a row");
    assert_eq!(comments[0].id, first_comment.id);
    assert_eq!(
        comments[0].body, "first comment",
        "the stored comment must keep its body"
    );
}

/// The memory adapter's `reusing_another_requests_diff_id_is_refused`:
/// `git_merge_request_diffs.id` is the primary key (`0072_git_merge_requests.sql`), so an id
/// another request already holds is refused with `Duplicate` and the transaction rolls back -
/// that request keeps its diff, the request being written keeps none, and no request is left
/// with the wrong review object.
#[tokio::test]
async fn reusing_another_requests_diff_id_is_refused() {
    let Some(store) = test_store().await else {
        eprintln!("TEST_DATABASE_URL is unset; skipping Postgres integration test");
        return;
    };

    let (_owner, project, request) = project_with_request(&store, "duplicate-diff").await;
    let now = OffsetDateTime::now_utc();
    let diff = GitMergeRequestDiffDAO {
        id: Uuid::now_v7(),
        project_id: project.id,
        merge_request_id: request.id,
        base_commit: "base".to_string(),
        head_commit: request.head_commit.clone(),
        patch: "the first patch".to_string(),
        created_at: now,
    };
    GitMergeRequestRepository::save_diff(&store, &diff)
        .await
        .unwrap();

    let other = GitMergeRequestDAO {
        id: Uuid::now_v7(),
        project_id: project.id,
        task_id: None,
        title: "Another review".to_string(),
        description: String::new(),
        source_branch: "code/other".to_string(),
        target_branch: "master".to_string(),
        base_commit: "base".to_string(),
        head_commit: "other-head".to_string(),
        status: GitMergeRequestStatus::Open,
        created_by: request.created_by,
        created_at: now,
        updated_at: now,
        approved_by: None,
        approved_at: None,
        merge_commit: None,
        merged_by: None,
        merged_at: None,
        delivery_url: None,
    };
    GitMergeRequestRepository::insert(&store, &other)
        .await
        .unwrap();
    let mut duplicate = diff.clone();
    duplicate.merge_request_id = other.id;
    duplicate.patch = "the other patch".to_string();

    assert!(matches!(
        GitMergeRequestRepository::save_diff(&store, &duplicate).await,
        Err(RepoError::Duplicate(_))
    ));

    let first = GitMergeRequestRepository::latest_diff(&store, project.id, request.id)
        .await
        .unwrap()
        .expect("the refused write must not take the first request's diff away");
    assert_eq!(first.id, diff.id);
    assert_eq!(first.patch, "the first patch");
    assert!(
        GitMergeRequestRepository::latest_diff(&store, project.id, other.id)
            .await
            .unwrap()
            .is_none(),
        "the refused write must not become the other request's diff"
    );
}

/// The memory adapter's `a_comment_is_not_stored_against_a_project_or_an_author_that_is_gone`:
/// `code_comments.project_id` and `author_id` are foreign keys
/// (`0088_code_comments.sql`), so a write that names a row that is not there is SQLSTATE 23503.
/// `map_write_error` answers it `NotFound` - the class the memory adapter answers - instead of
/// the `Backend` (500) an unmapped violation used to produce.
#[tokio::test]
async fn a_comment_is_not_stored_against_a_project_or_an_author_that_is_gone() {
    let Some(store) = test_store().await else {
        eprintln!("TEST_DATABASE_URL is unset; skipping Postgres integration test");
        return;
    };

    let owner = account("comment-fk-owner");
    AccountRepository::insert(&store, &owner, &[])
        .await
        .unwrap();
    let project = Project::new(
        format!("Comment foreign key project {}", suffix()),
        None,
        "git@example.com:test/repo.git",
        owner.id,
    )
    .unwrap();
    ProjectRepository::insert(&store, &project).await.unwrap();

    let now = OffsetDateTime::now_utc();
    let comment = |project_id: Uuid, author_id: Uuid| CodeCommentDAO {
        id: Uuid::now_v7(),
        project_id,
        branch: project.git_branch.clone(),
        path: "src/lib.rs".to_string(),
        line: 1,
        body: "no such row".to_string(),
        author_id,
        author_kind: owner.kind.as_str().to_string(),
        state: CodeCommentState::Open,
        created_at: now,
        updated_at: now,
        resolved_by: None,
        resolved_at: None,
        closed_by: None,
        closed_at: None,
    };

    let missing_project = comment(Uuid::now_v7(), owner.id);
    assert!(matches!(
        CodeCommentRepository::insert_comment(&store, &missing_project).await,
        Err(RepoError::NotFound)
    ));
    let missing_author = comment(project.id, Uuid::now_v7());
    assert!(matches!(
        CodeCommentRepository::insert_comment(&store, &missing_author).await,
        Err(RepoError::NotFound)
    ));

    let stored: i64 = sqlx::query_scalar("select count(*) from code_comments where id = any($1)")
        .bind(vec![missing_project.id, missing_author.id])
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(stored, 0, "a refused comment must not be stored");
}

/// The memory adapter's `an_award_for_a_project_that_is_not_there_is_refused`:
/// `file_quality_scores.project_id` references `projects (id)`, so an award that names a
/// missing project is SQLSTATE 23503 and `map_write_error` answers `NotFound`, the class the
/// memory adapter answers.
#[tokio::test]
async fn an_award_for_a_project_that_is_not_there_is_refused() {
    let Some(store) = test_store().await else {
        eprintln!("TEST_DATABASE_URL is unset; skipping Postgres integration test");
        return;
    };

    let blob = "b".repeat(40);
    let missing = Uuid::now_v7();
    for level in [1u8, 4] {
        assert!(
            matches!(
                store
                    .award_file_quality_scores(missing, level, std::slice::from_ref(&blob))
                    .await,
                Err(RepoError::NotFound)
            ),
            "level {level} for a missing project was accepted"
        );
    }
}

/// The memory adapter's `a_level_outside_one_to_four_is_refused`:
/// `file_quality_scores.level` has `check (level between 1 and 4)` (`0089`), so an award outside
/// the four levels is SQLSTATE 23514 and `map_write_error` answers `Invalid` - the class the
/// memory adapter answers - instead of `Backend`.
#[tokio::test]
async fn a_level_outside_one_to_four_is_refused() {
    let Some(store) = test_store().await else {
        eprintln!("TEST_DATABASE_URL is unset; skipping Postgres integration test");
        return;
    };

    let owner = account("quality-level-owner");
    AccountRepository::insert(&store, &owner, &[])
        .await
        .unwrap();
    let project = Project::new(
        format!("Quality level project {}", suffix()),
        None,
        "git@example.com:test/repo.git",
        owner.id,
    )
    .unwrap();
    ProjectRepository::insert(&store, &project).await.unwrap();

    let blob = "c".repeat(40);
    for level in [0u8, 5, 255] {
        assert!(
            matches!(
                store
                    .award_file_quality_scores(project.id, level, std::slice::from_ref(&blob))
                    .await,
                Err(RepoError::Invalid(_))
            ),
            "level {level} was accepted"
        );
    }
    let stored: i64 =
        sqlx::query_scalar("select count(*) from file_quality_scores where project_id = $1")
            .bind(project.id)
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(stored, 0, "a refused award must not be stored");

    store
        .award_file_quality_scores(project.id, 4, std::slice::from_ref(&blob))
        .await
        .unwrap();
    let stored: i64 =
        sqlx::query_scalar("select count(*) from file_quality_scores where project_id = $1")
            .bind(project.id)
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(stored, 1);
}

/// The memory adapter's `a_line_outside_the_schema_and_an_unknown_author_kind_are_refused` and
/// `a_state_needs_the_account_that_sets_it`: `0088_code_comments.sql` has
/// `check (line >= 1)` and `check (author_kind in ('human', 'agent'))` on both comment tables,
/// and `resolved_by`/`closed_by` are `references accounts (id)`. A value or a reference the
/// schema refuses is SQLSTATE 23514/23503, which `map_write_error` answers `Invalid`/`NotFound` -
/// the classes the memory adapter answers - instead of `Backend`.
#[tokio::test]
async fn a_code_comment_outside_the_schema_check_is_refused() {
    let Some(store) = test_store().await else {
        eprintln!("TEST_DATABASE_URL is unset; skipping Postgres integration test");
        return;
    };

    let owner = account("comment-check-owner");
    AccountRepository::insert(&store, &owner, &[])
        .await
        .unwrap();
    let project = Project::new(
        format!("Comment check project {}", suffix()),
        None,
        "git@example.com:test/repo.git",
        owner.id,
    )
    .unwrap();
    ProjectRepository::insert(&store, &project).await.unwrap();

    let now = OffsetDateTime::now_utc();
    let comment = |line: u32, author_kind: &str| CodeCommentDAO {
        id: Uuid::now_v7(),
        project_id: project.id,
        branch: project.git_branch.clone(),
        path: "src/lib.rs".to_string(),
        line,
        body: "outside the schema".to_string(),
        author_id: owner.id,
        author_kind: author_kind.to_string(),
        state: CodeCommentState::Open,
        created_at: now,
        updated_at: now,
        resolved_by: None,
        resolved_at: None,
        closed_by: None,
        closed_at: None,
    };

    for (line, author_kind) in [(0u32, "human"), (1, "robot")] {
        assert!(
            matches!(
                CodeCommentRepository::insert_comment(&store, &comment(line, author_kind)).await,
                Err(RepoError::Invalid(_))
            ),
            "line {line} of author kind {author_kind} was accepted"
        );
    }

    let kept = comment(1, "human");
    CodeCommentRepository::insert_comment(&store, &kept)
        .await
        .expect("a comment inside the schema is accepted");

    let reply = CodeCommentReplyDAO {
        id: Uuid::now_v7(),
        comment_id: kept.id,
        author_id: owner.id,
        author_kind: "robot".to_string(),
        body: "outside the schema".to_string(),
        created_at: now,
    };
    assert!(
        matches!(
            CodeCommentRepository::insert_reply(&store, &reply).await,
            Err(RepoError::Invalid(_))
        ),
        "a reply of an unknown author kind was accepted"
    );

    assert!(
        matches!(
            CodeCommentRepository::save_state(
                &store,
                kept.id,
                CodeCommentState::Resolved,
                Uuid::now_v7(),
                now
            )
            .await,
            Err(RepoError::NotFound)
        ),
        "a state was set by an account that does not exist"
    );

    let stored: i64 =
        sqlx::query_scalar("select count(*) from code_comments where project_id = $1")
            .bind(project.id)
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(stored, 1, "a refused comment must not be stored");
    let replies: i64 =
        sqlx::query_scalar("select count(*) from code_comment_replies where comment_id = $1")
            .bind(kept.id)
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(replies, 0, "a refused reply must not be stored");
}

/// The memory adapter's `a_request_needs_the_account_that_created_it`,
/// `a_request_whose_branches_are_the_same_is_refused` and
/// `a_commit_head_against_its_own_branch_is_refused`: `0048_design_space_merge_requests.sql`
/// has `created_by uuid not null references accounts (id)` and
/// `check (source_branch <> target_branch)`, on the insert and on `update_commits` (which writes
/// the same branch pair). They are SQLSTATE 23503/23514 there, which `map_write_error` answers
/// `NotFound`/`Invalid` - the classes the memory adapter answers.
#[tokio::test]
async fn an_arche_request_outside_0048_is_refused() {
    let Some(store) = test_store().await else {
        eprintln!("TEST_DATABASE_URL is unset; skipping Postgres integration test");
        return;
    };

    let owner = account("arche-check-owner");
    AccountRepository::insert(&store, &owner, &[])
        .await
        .unwrap();
    let project = Project::new(
        format!("Arche check project {}", suffix()),
        None,
        "git@example.com:test/repo.git",
        owner.id,
    )
    .unwrap();
    ProjectRepository::insert(&store, &project).await.unwrap();
    let task = TaskDAO::new(
        project.id,
        None,
        WorkflowId::new("project"),
        1,
        "Arche check goal",
        OffsetDateTime::now_utc(),
    );
    TaskRepository::insert(&store, &task, &[], &[])
        .await
        .unwrap();

    let now = OffsetDateTime::now_utc();
    let request = |created_by: Uuid, source: &str, target: &str| ArcheMergeRequestDAO {
        id: Uuid::now_v7(),
        project_id: project.id,
        title: "Outside the schema".to_string(),
        description: String::new(),
        source_branch: source.to_string(),
        target_branch: target.to_string(),
        source_commit: "a".repeat(64),
        target_commit: "b".repeat(64),
        task_id: task.id,
        merge_commit: None,
        approved_content_digest: None,
        approved_source_commit: None,
        approved_by: None,
        approved_at: None,
        created_by,
        created_at: now,
        updated_at: now,
    };

    assert!(
        matches!(
            MergeRequestRepository::insert(&store, &request(Uuid::now_v7(), "code/task", "master"))
                .await,
            Err(RepoError::NotFound)
        ),
        "a request created by an account that does not exist was accepted"
    );
    assert!(
        matches!(
            MergeRequestRepository::insert(&store, &request(owner.id, "feature", "feature")).await,
            Err(RepoError::Invalid(_))
        ),
        "a request against its own branch was accepted"
    );

    let kept = request(owner.id, "code/task", "master");
    MergeRequestRepository::insert(&store, &kept)
        .await
        .expect("a request inside 0048 is accepted");
    let head = MergeRequestHead {
        source_branch: "feature".to_string(),
        target_branch: "feature".to_string(),
        source_commit: "c".repeat(64),
        target_commit: "d".repeat(64),
    };
    assert!(
        matches!(
            MergeRequestRepository::update_commits(&store, project.id, kept.id, &head, now).await,
            Err(RepoError::Invalid(_))
        ),
        "a commit head against its own branch was stored"
    );
    let stored = MergeRequestRepository::get(&store, project.id, kept.id)
        .await
        .unwrap()
        .expect("the request is still stored");
    assert_eq!(stored.source_branch, kept.source_branch);
    assert_eq!(stored.target_branch, kept.target_branch);

    let stored: i64 =
        sqlx::query_scalar("select count(*) from arche_merge_requests where project_id = $1")
            .bind(project.id)
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(stored, 1, "a refused request must not be stored");
}

/// The memory adapter's `a_review_thread_and_a_comment_take_a_known_author_kind`:
/// `0072_git_merge_requests.sql` has `check (author_kind in ('human', 'agent', 'system'))` on
/// `git_review_threads` and `git_review_comments`, so a review row of another kind is SQLSTATE
/// 23514 and `map_write_error` answers `Invalid` - the class the memory adapter answers.
#[tokio::test]
async fn git_review_rows_outside_0072_are_refused() {
    let Some(store) = test_store().await else {
        eprintln!("TEST_DATABASE_URL is unset; skipping Postgres integration test");
        return;
    };

    let (owner, project, request) = project_with_request(&store, "review-kind-owner").await;
    let now = OffsetDateTime::now_utc();
    let thread = |author_kind: &str| GitReviewThreadDAO {
        id: Uuid::now_v7(),
        project_id: project.id,
        merge_request_id: request.id,
        anchor_commit: request.head_commit.clone(),
        anchor: GitReviewAnchor::General,
        status: GitReviewThreadStatus::Open,
        author_kind: author_kind.to_string(),
        author_id: owner.id,
        blocking: false,
        created_at: now,
        resolved_by: None,
        resolved_at: None,
        resolution: None,
    };
    let comment = |thread: &GitReviewThreadDAO, author_kind: &str| GitReviewCommentDAO {
        id: Uuid::now_v7(),
        project_id: project.id,
        merge_request_id: request.id,
        thread_id: thread.id,
        author_kind: author_kind.to_string(),
        author_id: owner.id,
        body: "outside the schema".to_string(),
        created_at: now,
    };

    let unknown_thread_kind = thread("robot");
    assert!(
        matches!(
            GitMergeRequestRepository::insert_thread(
                &store,
                &unknown_thread_kind,
                &comment(&unknown_thread_kind, "human")
            )
            .await,
            Err(RepoError::Invalid(_))
        ),
        "a thread of an unknown author kind was accepted"
    );
    let known_thread = thread("human");
    assert!(
        matches!(
            GitMergeRequestRepository::insert_thread(
                &store,
                &known_thread,
                &comment(&known_thread, "robot")
            )
            .await,
            Err(RepoError::Invalid(_))
        ),
        "a first comment of an unknown author kind was accepted"
    );
    let threads: i64 =
        sqlx::query_scalar("select count(*) from git_review_threads where merge_request_id = $1")
            .bind(request.id)
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(threads, 0, "a refused thread must not be stored");

    GitMergeRequestRepository::insert_thread(
        &store,
        &known_thread,
        &comment(&known_thread, "human"),
    )
    .await
    .expect("a thread inside 0072 is accepted");
    let reply = comment(&known_thread, "robot");
    assert!(
        matches!(
            GitMergeRequestRepository::add_comment(&store, &reply).await,
            Err(RepoError::Invalid(_))
        ),
        "a reply of an unknown author kind was accepted"
    );
    let comments: i64 =
        sqlx::query_scalar("select count(*) from git_review_comments where merge_request_id = $1")
            .bind(request.id)
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(comments, 1, "a refused reply must not be stored");
}

/// The memory adapter's `two_comments_cannot_share_an_id` and
/// `a_comment_is_not_stored_against_an_author_that_is_gone`: `task_comments.id` is the primary
/// key and `author_account_id references accounts (id)` (`0006_tasks.sql`), so a replayed id is
/// SQLSTATE 23505 (`Duplicate`) and a missing author 23503 (`NotFound`) - the classes the memory
/// adapter answers.
#[tokio::test]
async fn task_comments_refuse_a_replayed_id_and_a_missing_author() {
    let Some(store) = test_store().await else {
        eprintln!("TEST_DATABASE_URL is unset; skipping Postgres integration test");
        return;
    };

    let owner = account("task-comment-owner");
    AccountRepository::insert(&store, &owner, &[])
        .await
        .unwrap();
    let project = Project::new(
        format!("Task comment project {}", suffix()),
        None,
        "git@example.com:test/repo.git",
        owner.id,
    )
    .unwrap();
    ProjectRepository::insert(&store, &project).await.unwrap();
    let task = TaskDAO::new(
        project.id,
        None,
        WorkflowId::new("project"),
        1,
        "Task comment goal",
        OffsetDateTime::now_utc(),
    );
    TaskRepository::insert(&store, &task, &[], &[])
        .await
        .unwrap();

    let comment = |author_account_id: Uuid| TaskCommentDAO {
        id: Uuid::now_v7(),
        task_id: task.id,
        author_account_id,
        body: "first body".to_string(),
        created_at: OffsetDateTime::now_utc(),
    };

    assert!(
        matches!(
            TaskRepository::add_comment(&store, &comment(Uuid::now_v7())).await,
            Err(RepoError::NotFound)
        ),
        "a comment of an account that does not exist was accepted"
    );

    let first = comment(owner.id);
    TaskRepository::add_comment(&store, &first).await.unwrap();
    let mut second = first.clone();
    second.body = "second body".to_string();
    assert!(
        matches!(
            TaskRepository::add_comment(&store, &second).await,
            Err(RepoError::Duplicate(_))
        ),
        "a comment id that is already stored was accepted"
    );

    let rows = TaskRepository::comments(&store, task.id, 10, 0)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1, "the refused write stored a second row");
    assert_eq!(rows[0].body, "first body");
}
