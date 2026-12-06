//! Integration tests against a real Postgres database.
//!
//! Set `TEST_DATABASE_URL` to run them:
//!
//! ```bash
//! TEST_DATABASE_URL=postgres://foundry:foundry@localhost:5432/foundry_test \
//!   cargo test -p foundry-adapter-postgres
//! ```
//!
//! Without the variable the tests report that they were skipped and pass, so
//! `cargo test --workspace` still works on a machine without Postgres. Every
//! test uses unique handles and names, so tests can run in parallel without
//! truncating shared tables.

use foundry_adapter_postgres::{
    PostgresEventSink, PostgresStore, PostgresTaskDispatcher, PostgresWorkflowCatalog,
};
use foundry_app::{
    AccountRepository, CodeCommentRepository, EventSink, FileQualityScoreRepository,
    GitMergeRequestRepository, IssueFilter, IssueRepository, MergeRequestRepository,
    ProjectRepository, RepoError, TaskDispatcher, TaskFilter, TaskLinkRepository, TaskRepository,
    TaskService, TaskViewer, WorkflowCatalog,
};
use foundry_domain::{
    Account, AccountKind, AccountRole, Actor, ArcheMergeRequestDAO, CodeCommentDAO,
    CodeCommentReplyDAO, CodeCommentState, CreateAgentDefinition, DomainEvent, DomainEventKind,
    GitMergeRequestCheckDAO, GitMergeRequestDAO, GitMergeRequestDiffDAO, GitMergeRequestStatus,
    GitReviewAnchor, GitReviewCommentDAO, GitReviewThreadDAO, GitReviewThreadStatus, Issue,
    IssueComment, IssueKind, IssueSource, IssueSourceKind, OperationName, Project, ProjectRole,
    RoleKey, StageKey, TaskDAO, TaskLink, TaskLinkKind, TaskLinkRelation, TaskState, WorkflowId,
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
        database, "foundry",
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
    let links = TaskLinkRepository::list(&*store, child.id).await.unwrap();
    assert!(links.iter().any(|link| {
        link.kind == TaskLinkKind::Issue
            && link.relation == TaskLinkRelation::Clarifies
            && link.target_id == Some(issue.id)
    }));

    // The clarifier role is an agent role with no actor bound and no
    // assignment. The Task Dispatcher sees the Ready task itself and decides.
    let ready = store.list_ready_tasks(Some(project.id)).await.unwrap();
    let view = ready
        .iter()
        .find(|view| view.task_id == child.id)
        .expect("ready task");
    assert!(view.roles.iter().any(|role| {
        role.name == "clarifier"
            && role.kind == foundry_domain::RoleKind::Agent
            && role.agent.is_none()
    }));
    assert!(view.roles.iter().any(|role| {
        role.name == "writer"
            && role.kind == foundry_domain::RoleKind::Agent
            && role.agent.is_none()
    }));
    assert!(view.roles.iter().any(|role| {
        role.name == "style_reviewer"
            && role.kind == foundry_domain::RoleKind::Agent
            && role.agent.is_none()
    }));
    assert!(view.roles.iter().any(|role| {
        role.name == "content_reviewer"
            && role.kind == foundry_domain::RoleKind::Agent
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
    let body: foundry_domain::WorkflowBody =
        serde_json::from_value(body).expect("v1 body is a workflow AST");
    let validation = foundry_domain::validate(&body, &|_| true);
    assert!(validation.is_valid(), "{:?}", validation.errors);
    assert_eq!(body.roles[0].name, "clarifier");
    assert_eq!(body.roles[0].kind, foundry_domain::RoleKind::Agent);

    let project: serde_json::Value = sqlx::query_scalar(
        "select body from workflow_versions where workflow_id = 'project' and version = 1",
    )
    .fetch_one(store.pool())
    .await
    .expect("project v1");
    let project: foundry_domain::WorkflowBody =
        serde_json::from_value(project).expect("project body is a workflow AST");
    let validation = foundry_domain::validate(&project, &|_| true);
    assert!(validation.is_valid(), "{:?}", validation.errors);
    let action = project.stages[0]
        .events
        .iter()
        .find(|event| event.event == foundry_domain::EventKind::TaskCreated)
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
    TaskLinkRepository::insert(
        &store,
        &TaskLink {
            id: Uuid::now_v7(),
            task_id: root.id,
            kind: TaskLinkKind::Url,
            target_id: None,
            url: Some("https://example.com/delete".to_string()),
            title: "Reference".to_string(),
            relation: TaskLinkRelation::References,
            active: false,
            created_by: Actor::System,
            created_at: OffsetDateTime::now_utc(),
            metadata: json!({}),
        },
    )
    .await
    .unwrap();

    let now = OffsetDateTime::now_utc();
    let comment = CodeCommentDAO {
        id: Uuid::now_v7(),
        project_id: project.id,
        task_id: root.id,
        branch: project.git_branch.clone(),
        path: "src/lib.rs".to_string(),
        line: 1,
        commit: "head".to_string(),
        body: "delete with the project".to_string(),
        author_id: owner.id,
        author_kind: owner.kind.as_str().to_string(),
        state: CodeCommentState::Open,
        outdated: false,
        created_at: now,
        updated_at: now,
        resolved_by: None,
        resolved_at: None,
        closed_by: None,
        closed_at: None,
    };
    CodeCommentRepository::insert_comment(&store, &comment)
        .await
        .unwrap();
    CodeCommentRepository::insert_reply(
        &store,
        &CodeCommentReplyDAO {
            id: Uuid::now_v7(),
            comment_id: comment.id,
            author_id: owner.id,
            author_kind: owner.kind.as_str().to_string(),
            body: "reply".to_string(),
            created_at: now,
        },
    )
    .await
    .unwrap();
    sqlx::query(
        "insert into file_quality_scores (project_id, blob_sha, level, score) values ($1, $2, 2, 7)",
    )
    .bind(project.id)
    .bind("a".repeat(40))
    .execute(store.pool())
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
              + (select count(*) from task_links where task_id = $3) \
              + (select count(*) from code_comments where project_id = $1) \
              + (select count(*) from code_comment_replies where comment_id = $4) \
              + (select count(*) from file_quality_scores where project_id = $1) \
              + (select count(*) from events \
                 where project_id = $1 or aggregate_id in ($1, $2, $3))",
    )
    .bind(project.id)
    .bind(issue.id)
    .bind(root.id)
    .bind(comment.id)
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

/// The memory adapter's `insert_comment_rejects_an_unknown_author`,
/// `insert_comment_rejects_an_unknown_resolved_or_closed_actor`,
/// `insert_comment_rejects_an_unknown_task_or_project`,
/// `insert_comment_rejects_a_duplicate_id`, `insert_reply_rejects_a_missing_comment_or_author`,
/// `insert_reply_rejects_a_duplicate_id`, `save_state_rejects_an_unknown_actor` and
/// `save_state_open_does_not_need_the_actor_row` counterparts: the foreign keys and the primary
/// keys are what the memory store re-checks by hand, and a violation has to reach the caller as
/// `NotFound`/`Duplicate` rather than as a backend error.
#[tokio::test]
async fn code_comment_writes_reject_missing_rows_and_duplicate_ids() {
    let Some(store) = test_store().await else {
        eprintln!("TEST_DATABASE_URL is unset; skipping Postgres integration test");
        return;
    };

    let author = account("comment-author");
    AccountRepository::insert(&store, &author, &[])
        .await
        .unwrap();
    let mut project = Project::new(
        format!("Comments project {}", suffix()),
        None,
        "git@example.com:test/repo.git",
        author.id,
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
    project.root_task_id = Some(root.id);
    ProjectRepository::insert_with_root(&store, &project, &root, &[root_event])
        .await
        .unwrap();

    let now = OffsetDateTime::now_utc();
    let comment = CodeCommentDAO {
        id: Uuid::now_v7(),
        project_id: project.id,
        task_id: root.id,
        branch: project.git_branch.clone(),
        path: "src/lib.rs".to_string(),
        line: 3,
        commit: "head".to_string(),
        body: "needs a test".to_string(),
        author_id: author.id,
        author_kind: author.kind.as_str().to_string(),
        state: CodeCommentState::Open,
        outdated: false,
        created_at: now,
        updated_at: now,
        resolved_by: None,
        resolved_at: None,
        closed_by: None,
        closed_at: None,
    };
    CodeCommentRepository::insert_comment(&store, &comment)
        .await
        .unwrap();
    assert!(matches!(
        CodeCommentRepository::insert_comment(&store, &comment).await,
        Err(RepoError::Duplicate(_))
    ));

    let mut unknown_author = comment.clone();
    unknown_author.id = Uuid::now_v7();
    unknown_author.author_id = Uuid::now_v7();
    assert!(matches!(
        CodeCommentRepository::insert_comment(&store, &unknown_author).await,
        Err(RepoError::NotFound)
    ));

    let mut unknown_task = comment.clone();
    unknown_task.id = Uuid::now_v7();
    unknown_task.task_id = Uuid::now_v7();
    assert!(matches!(
        CodeCommentRepository::insert_comment(&store, &unknown_task).await,
        Err(RepoError::NotFound)
    ));

    // `resolved_by` / `closed_by` are `references accounts (id)` as well, and the insert stores
    // them as the DAO carries them - the memory adapter's
    // `insert_comment_rejects_an_unknown_resolved_or_closed_actor` pins the same answer. A
    // comment that arrives already resolved or closed by an account nobody has is the same
    // foreign-key error as a comment by a missing author.
    let mut unknown_resolved = comment.clone();
    unknown_resolved.id = Uuid::now_v7();
    unknown_resolved.state = CodeCommentState::Resolved;
    unknown_resolved.resolved_by = Some(Uuid::now_v7());
    assert!(matches!(
        CodeCommentRepository::insert_comment(&store, &unknown_resolved).await,
        Err(RepoError::NotFound)
    ));

    let mut unknown_closed = comment.clone();
    unknown_closed.id = Uuid::now_v7();
    unknown_closed.state = CodeCommentState::Closed;
    unknown_closed.closed_by = Some(Uuid::now_v7());
    assert!(matches!(
        CodeCommentRepository::insert_comment(&store, &unknown_closed).await,
        Err(RepoError::NotFound)
    ));

    // Naming an account that is there - even in both columns - is accepted, so the check is
    // about the row and not about a comment being born open.
    let mut closed_by_the_author = comment.clone();
    closed_by_the_author.id = Uuid::now_v7();
    closed_by_the_author.state = CodeCommentState::Closed;
    closed_by_the_author.resolved_by = Some(author.id);
    closed_by_the_author.closed_by = Some(author.id);
    CodeCommentRepository::insert_comment(&store, &closed_by_the_author)
        .await
        .unwrap();

    let reply = CodeCommentReplyDAO {
        id: Uuid::now_v7(),
        comment_id: comment.id,
        author_id: author.id,
        author_kind: author.kind.as_str().to_string(),
        body: "fixed".to_string(),
        created_at: now,
    };
    CodeCommentRepository::insert_reply(&store, &reply)
        .await
        .unwrap();
    assert!(matches!(
        CodeCommentRepository::insert_reply(&store, &reply).await,
        Err(RepoError::Duplicate(_))
    ));

    let mut orphan = reply.clone();
    orphan.id = Uuid::now_v7();
    orphan.comment_id = Uuid::now_v7();
    assert!(matches!(
        CodeCommentRepository::insert_reply(&store, &orphan).await,
        Err(RepoError::NotFound)
    ));

    // `code_comments.resolved_by` / `closed_by` reference `accounts` as well, and the memory
    // adapter's `save_state_rejects_an_unknown_actor` pins the same answer: a state change
    // whose actor is gone is refused, and the comment keeps the state it had.
    assert!(matches!(
        CodeCommentRepository::save_state(
            &store,
            comment.id,
            CodeCommentState::Resolved,
            Uuid::now_v7(),
            now
        )
        .await,
        Err(RepoError::NotFound)
    ));
    let stored = CodeCommentRepository::get_comment(&store, comment.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.state, CodeCommentState::Open);
    assert!(stored.resolved_by.is_none());

    // A change to `open` writes neither `resolved_by` nor `closed_by`, so it stores the actor
    // id in no column and an actor who is gone is not a foreign-key error - the memory
    // adapter's `save_state_open_does_not_need_the_actor_row` pins the same answer for
    // reopening a comment.
    CodeCommentRepository::save_state(
        &store,
        comment.id,
        CodeCommentState::Open,
        Uuid::now_v7(),
        now,
    )
    .await
    .unwrap();
    let stored = CodeCommentRepository::get_comment(&store, comment.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.state, CodeCommentState::Open);
    assert!(stored.resolved_by.is_none());
}

/// `code_comments` has two independent foreign keys - `project_id references projects (id)`
/// and `task_id references tasks (id)`, both `on delete cascade` (`0088_code_comments.sql`) -
/// so a comment may name one project while its task belongs to another. Deleting the task's
/// project removes the task and, through it, the comment; the memory adapter's
/// `deleting_a_project_removes_the_comments_of_its_tasks` pins the same visible state.
#[tokio::test]
async fn deleting_a_project_removes_the_comments_of_its_tasks() {
    let Some(store) = test_store().await else {
        eprintln!("TEST_DATABASE_URL is unset; skipping Postgres integration test");
        return;
    };

    let owner = account("cascade-owner");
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
    let comment = CodeCommentDAO {
        id: Uuid::now_v7(),
        project_id: kept.id,
        task_id: task.id,
        branch: kept.git_branch.clone(),
        path: "src/lib.rs".to_string(),
        line: 1,
        commit: "head".to_string(),
        body: "follows the task".to_string(),
        author_id: owner.id,
        author_kind: owner.kind.as_str().to_string(),
        state: CodeCommentState::Open,
        outdated: false,
        created_at: now,
        updated_at: now,
        resolved_by: None,
        resolved_at: None,
        closed_by: None,
        closed_at: None,
    };
    CodeCommentRepository::insert_comment(&store, &comment)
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
        CodeCommentRepository::get_comment(&store, comment.id)
            .await
            .unwrap()
            .is_none()
    );
}

/// The memory adapter's `deleting_a_project_removes_the_requests_and_threads_of_its_tasks`:
/// `arche_merge_requests` keys `project_id` and `task_id` to the two rows independently (both
/// `on delete cascade`), `git_merge_requests.task_id` is `on delete set null` and its threads,
/// comments, checks and diffs cascade from the request (`0048`, `0072`). A request may name one
/// project while its task belongs to another; deleting the task's project takes the arche
/// request with the task, keeps the git request without the task, and takes the threads,
/// comments, checks and diff of a request of the deleted project even when they name the kept
/// one. Both adapters have to end at the same visible state.
#[tokio::test]
async fn deleting_a_project_removes_the_requests_and_threads_of_its_tasks() {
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

/// The memory adapter's `insert_thread_rejects_a_missing_project`: `git_review_threads` and
/// `git_review_comments` both name `projects` through `project_id`, so a thread (and its
/// comment) for an existing request but a project that is not there is a foreign-key
/// violation here and `NotFound` in memory - stored in neither.
#[tokio::test]
async fn insert_thread_rejects_a_missing_project() {
    let Some(store) = test_store().await else {
        eprintln!("TEST_DATABASE_URL is unset; skipping Postgres integration test");
        return;
    };

    let (owner, project, request) = project_with_request(&store, "review-thread-project").await;
    let now = OffsetDateTime::now_utc();
    let thread = GitReviewThreadDAO {
        id: Uuid::now_v7(),
        project_id: Uuid::now_v7(),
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
    let comment: GitReviewCommentDAO = GitReviewCommentDAO {
        id: Uuid::now_v7(),
        project_id: thread.project_id,
        merge_request_id: request.id,
        thread_id: thread.id,
        author_kind: owner.kind.as_str().to_string(),
        author_id: owner.id,
        body: "no project to hang off".to_string(),
        created_at: now,
    };

    assert!(matches!(
        GitMergeRequestRepository::insert_thread(&store, &thread, &comment).await,
        Err(RepoError::NotFound)
    ));
    assert!(
        GitMergeRequestRepository::threads(&store, project.id, request.id)
            .await
            .unwrap()
            .is_empty(),
        "the refused thread must not be stored"
    );
    assert!(
        GitMergeRequestRepository::comments(&store, project.id, request.id)
            .await
            .unwrap()
            .is_empty(),
        "the refused comment must not be stored"
    );
}

/// The memory adapter's `insert_thread_rejects_a_duplicate_comment_id`: `git_review_comments.id`
/// is the primary key, so the second `insert_thread` - two rows in one transaction - writes its
/// thread and then hits the unique violation on the comment, and the uncommitted transaction
/// rolls the thread back with it. The refused call has to leave the first thread and its comment
/// exactly as they were stored, the visible state the memory adapter reaches by checking the id
/// before it writes either row.
#[tokio::test]
async fn insert_thread_rejects_a_duplicate_comment_id() {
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

/// The memory adapter's `check_and_diff_writes_reject_a_missing_project`: the checks and the
/// diff cascade from the request and from the project, so a check or a diff naming a project
/// that is not there is `NotFound` in both backends.
#[tokio::test]
async fn check_and_diff_writes_reject_a_missing_project() {
    let Some(store) = test_store().await else {
        eprintln!("TEST_DATABASE_URL is unset; skipping Postgres integration test");
        return;
    };

    let (_owner, project, request) = project_with_request(&store, "review-check-project").await;
    let now = OffsetDateTime::now_utc();
    let check = GitMergeRequestCheckDAO {
        id: Uuid::now_v7(),
        project_id: Uuid::now_v7(),
        merge_request_id: request.id,
        kind: "test".to_string(),
        command: "cargo test".to_string(),
        exit_code: Some(0),
        summary: String::new(),
        log: String::new(),
        commit: request.head_commit.clone(),
        created_at: now,
    };
    assert!(matches!(
        GitMergeRequestRepository::insert_check(&store, &check).await,
        Err(RepoError::NotFound)
    ));
    let diff = GitMergeRequestDiffDAO {
        id: Uuid::now_v7(),
        project_id: Uuid::now_v7(),
        merge_request_id: request.id,
        base_commit: "base".to_string(),
        head_commit: "head".to_string(),
        patch: String::new(),
        created_at: now,
    };
    assert!(matches!(
        GitMergeRequestRepository::save_diff(&store, &diff).await,
        Err(RepoError::NotFound)
    ));
    assert!(
        GitMergeRequestRepository::checks_at_commit(
            &store,
            project.id,
            request.id,
            &request.head_commit,
        )
        .await
        .unwrap()
        .is_empty()
    );
    assert!(
        GitMergeRequestRepository::latest_diff(&store, project.id, request.id)
            .await
            .unwrap()
            .is_none()
    );
}

/// The memory adapter's `duplicate_issue_id_is_a_duplicate` and
/// `duplicate_task_id_is_a_duplicate`: both ids are primary keys, so the second insert is a
/// unique violation that the adapter reports as `Duplicate` in either backend.
#[tokio::test]
async fn duplicate_issue_and_task_ids_are_duplicate() {
    let Some(store) = test_store().await else {
        eprintln!("TEST_DATABASE_URL is unset; skipping Postgres integration test");
        return;
    };

    let owner = account("duplicate-owner");
    AccountRepository::insert(&store, &owner, &[])
        .await
        .unwrap();
    let project = Project::new(
        format!("Duplicate project {}", suffix()),
        None,
        "git@example.com:test/repo.git",
        owner.id,
    )
    .unwrap();
    ProjectRepository::insert(&store, &project).await.unwrap();

    let issue = issue(project.id, "duplicate id");
    IssueRepository::insert(&store, &issue).await.unwrap();
    assert!(matches!(
        IssueRepository::insert(&store, &issue).await,
        Err(RepoError::Duplicate(_))
    ));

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
}

/// The memory adapter's `add_comment_rejects_a_duplicate_id`: `git_review_comments.id` is the
/// primary key, so reusing an id is a unique violation that has to reach the caller as
/// `Duplicate` and leave the first comment untouched in both backends.
#[tokio::test]
async fn add_comment_rejects_a_duplicate_id() {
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

/// The memory adapter's `a_task_cannot_hang_off_a_parent_in_another_project`,
/// `a_dependency_in_another_project_is_refused` and `a_missing_parent_or_dependency_is_not_found`:
/// 0086 keys `tasks.parent_id` and `task_dependencies.depends_on_task_id` to `(id,
/// project_id)`, and the two adapters have to answer the same write with the same error - a
/// task of another project is `Invalid`, one that is not there `NotFound`.
#[tokio::test]
async fn task_parent_and_dependencies_are_checked_against_the_project() {
    let Some(store) = test_store().await else {
        eprintln!("TEST_DATABASE_URL is unset; skipping Postgres integration test");
        return;
    };

    let owner = account("task-reference-owner");
    AccountRepository::insert(&store, &owner, &[])
        .await
        .unwrap();
    let mine = Project::new(
        format!("Mine {}", suffix()),
        None,
        "git@example.com:test/mine.git",
        owner.id,
    )
    .unwrap();
    let theirs = Project::new(
        format!("Theirs {}", suffix()),
        None,
        "git@example.com:test/theirs.git",
        owner.id,
    )
    .unwrap();
    ProjectRepository::insert(&store, &mine).await.unwrap();
    ProjectRepository::insert(&store, &theirs).await.unwrap();

    let foreign = TaskDAO::new(
        theirs.id,
        None,
        WorkflowId::new("project"),
        1,
        "Their goal",
        OffsetDateTime::now_utc(),
    );
    TaskRepository::insert(&store, &foreign, &[], &[])
        .await
        .unwrap();

    let child = TaskDAO::new(
        mine.id,
        Some(foreign.id),
        WorkflowId::new("project"),
        1,
        "Child of another project",
        OffsetDateTime::now_utc(),
    );
    assert!(matches!(
        TaskRepository::insert(&store, &child, &[], &[]).await,
        Err(RepoError::Invalid(_))
    ));

    let dependent = TaskDAO::new(
        mine.id,
        None,
        WorkflowId::new("project"),
        1,
        "Dependent on another project",
        OffsetDateTime::now_utc(),
    );
    assert!(matches!(
        TaskRepository::insert(&store, &dependent, &[foreign.id], &[]).await,
        Err(RepoError::Invalid(_))
    ));

    let missing_parent = TaskDAO::new(
        mine.id,
        Some(Uuid::now_v7()),
        WorkflowId::new("project"),
        1,
        "Child of no task",
        OffsetDateTime::now_utc(),
    );
    assert!(matches!(
        TaskRepository::insert(&store, &missing_parent, &[], &[]).await,
        Err(RepoError::NotFound)
    ));

    let missing_dependency = TaskDAO::new(
        mine.id,
        None,
        WorkflowId::new("project"),
        1,
        "Dependent on no task",
        OffsetDateTime::now_utc(),
    );
    assert!(matches!(
        TaskRepository::insert(&store, &missing_dependency, &[Uuid::now_v7()], &[]).await,
        Err(RepoError::NotFound)
    ));

    // The same writes inside one project still go through.
    let parent = TaskDAO::new(
        mine.id,
        None,
        WorkflowId::new("project"),
        1,
        "Parent in the project",
        OffsetDateTime::now_utc(),
    );
    TaskRepository::insert(&store, &parent, &[], &[])
        .await
        .unwrap();
    let child = TaskDAO::new(
        mine.id,
        Some(parent.id),
        WorkflowId::new("project"),
        1,
        "Child in the project",
        OffsetDateTime::now_utc(),
    );
    TaskRepository::insert(&store, &child, &[], &[])
        .await
        .unwrap();
    let dependent = TaskDAO::new(
        mine.id,
        None,
        WorkflowId::new("project"),
        1,
        "Dependent in the project",
        OffsetDateTime::now_utc(),
    );
    TaskRepository::insert(&store, &dependent, &[parent.id], &[])
        .await
        .unwrap();
}

/// The memory adapter's `a_merge_request_is_not_written_for_a_task_whose_parent_is_gone`: the
/// task of a merge request is a task row like any other, so `insert_with_task` asks the same
/// question `TaskRepository::insert` asks before it writes one. Without the check this path was
/// left to the two keys of 0086 (`tasks_parent_id_fkey` from 0006 fires as well), where a parent
/// that is not there and a parent of another project share one `foreign_key_violation`, so the
/// answer depended on which constraint fired first.
#[tokio::test]
async fn a_merge_request_is_not_written_for_a_task_whose_parent_is_gone() {
    let Some(store) = test_store().await else {
        eprintln!("TEST_DATABASE_URL is unset; skipping Postgres integration test");
        return;
    };

    let owner = account("parent-gone-owner");
    AccountRepository::insert(&store, &owner, &[])
        .await
        .unwrap();
    let project = Project::new(
        format!("Merge request parent {}", suffix()),
        None,
        "git@example.com:test/merge-request-parent.git",
        owner.id,
    )
    .unwrap();
    ProjectRepository::insert(&store, &project).await.unwrap();

    let mut task = TaskDAO::new(
        project.id,
        Some(Uuid::now_v7()),
        WorkflowId::new("project"),
        1,
        "Review a change",
        OffsetDateTime::now_utc(),
    );
    task.state = TaskState::InProgress;
    let now = OffsetDateTime::now_utc();
    let request = ArcheMergeRequestDAO {
        id: Uuid::now_v7(),
        project_id: project.id,
        title: "Merge the change".to_string(),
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
    assert!(matches!(
        MergeRequestRepository::insert_with_task(&store, &request, &task, &[], &[]).await,
        Err(RepoError::NotFound)
    ));

    let tasks: i64 = sqlx::query_scalar("select count(*) from tasks where id = $1")
        .bind(task.id)
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(tasks, 0, "the refused write must not store the task");
    let requests: i64 =
        sqlx::query_scalar("select count(*) from arche_merge_requests where id = $1")
            .bind(request.id)
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(requests, 0, "the refused write must not store the request");
}

/// The memory adapter's `a_missing_project_is_not_found_before_a_parent_or_dependency`: a write
/// that names a project that is not there *and* a parent (or a dependency) of another project
/// is the project's `NotFound` in both adapters. `check_task_references` reads the project row
/// first, as `InMemoryStore::write_task` does; without that lookup the parent check below saw
/// the row of the other project and answered `Invalid`.
#[tokio::test]
async fn a_missing_project_is_not_found_before_a_parent_or_dependency() {
    let Some(store) = test_store().await else {
        eprintln!("TEST_DATABASE_URL is unset; skipping Postgres integration test");
        return;
    };

    let owner = account("missing-project-owner");
    AccountRepository::insert(&store, &owner, &[])
        .await
        .unwrap();
    let theirs = Project::new(
        format!("Theirs {}", suffix()),
        None,
        "git@example.com:test/theirs.git",
        owner.id,
    )
    .unwrap();
    ProjectRepository::insert(&store, &theirs).await.unwrap();

    let foreign = TaskDAO::new(
        theirs.id,
        None,
        WorkflowId::new("project"),
        1,
        "Their goal",
        OffsetDateTime::now_utc(),
    );
    TaskRepository::insert(&store, &foreign, &[], &[])
        .await
        .unwrap();

    let missing = Uuid::now_v7();
    let child = TaskDAO::new(
        missing,
        Some(foreign.id),
        WorkflowId::new("project"),
        1,
        "Child of another project under no project",
        OffsetDateTime::now_utc(),
    );
    assert!(matches!(
        TaskRepository::insert(&store, &child, &[], &[]).await,
        Err(RepoError::NotFound)
    ));
    assert!(
        TaskRepository::get(&store, child.id)
            .await
            .unwrap()
            .is_none(),
        "the refused task is not stored"
    );

    let dependent = TaskDAO::new(
        missing,
        None,
        WorkflowId::new("project"),
        1,
        "Dependent on another project under no project",
        OffsetDateTime::now_utc(),
    );
    assert!(matches!(
        TaskRepository::insert(&store, &dependent, &[foreign.id], &[]).await,
        Err(RepoError::NotFound)
    ));
    assert!(
        TaskRepository::get(&store, dependent.id)
            .await
            .unwrap()
            .is_none(),
        "the refused task is not stored"
    );
}

/// The memory adapter's `a_root_task_with_a_parent_the_project_cannot_hold_is_refused`:
/// `ProjectRepository::insert_with_root` stores a task row, so it asks the question
/// `tasks.parent_id` asks before it writes one - after the project row it names is written, in
/// this same transaction. Without the check this path was left to the two keys of 0086
/// (`tasks_parent_id_fkey` from 0006 fires as well), where a parent that is not there and a
/// parent of another project share one `foreign_key_violation`, so the answer depended on
/// which constraint fired first. The refused transaction stores neither row.
#[tokio::test]
async fn a_root_task_with_a_parent_the_project_cannot_hold_is_refused() {
    let Some(store) = test_store().await else {
        eprintln!("TEST_DATABASE_URL is unset; skipping Postgres integration test");
        return;
    };

    let owner = account("root-task-parent-owner");
    AccountRepository::insert(&store, &owner, &[])
        .await
        .unwrap();
    let other = Project::new(
        format!("Root task other {}", suffix()),
        None,
        "git@example.com:test/root-task-other.git",
        owner.id,
    )
    .unwrap();
    ProjectRepository::insert(&store, &other).await.unwrap();
    let foreign_parent = TaskDAO::new(
        other.id,
        None,
        WorkflowId::new("project"),
        1,
        "Other project goal",
        OffsetDateTime::now_utc(),
    );
    TaskRepository::insert(&store, &foreign_parent, &[], &[])
        .await
        .unwrap();

    let missing_parent = Project::new(
        format!("Root task missing {}", suffix()),
        None,
        "git@example.com:test/root-task-missing.git",
        owner.id,
    )
    .unwrap();
    let mut root = TaskDAO::new(
        missing_parent.id,
        Some(Uuid::now_v7()),
        WorkflowId::new("project"),
        1,
        "Project goal",
        OffsetDateTime::now_utc(),
    );
    root.state = TaskState::Pending;
    assert!(matches!(
        ProjectRepository::insert_with_root(&store, &missing_parent, &root, &[]).await,
        Err(RepoError::NotFound)
    ));
    let projects: i64 = sqlx::query_scalar("select count(*) from projects where id = $1")
        .bind(missing_parent.id)
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(projects, 0, "the refused write must not store the project");
    let tasks: i64 = sqlx::query_scalar("select count(*) from tasks where id = $1")
        .bind(root.id)
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(tasks, 0, "the refused write must not store the root task");

    let foreign = Project::new(
        format!("Root task foreign {}", suffix()),
        None,
        "git@example.com:test/root-task-foreign.git",
        owner.id,
    )
    .unwrap();
    let mut root = TaskDAO::new(
        foreign.id,
        Some(foreign_parent.id),
        WorkflowId::new("project"),
        1,
        "Project goal",
        OffsetDateTime::now_utc(),
    );
    root.state = TaskState::Pending;
    assert!(matches!(
        ProjectRepository::insert_with_root(&store, &foreign, &root, &[]).await,
        Err(RepoError::Invalid(_))
    ));
    let projects: i64 = sqlx::query_scalar("select count(*) from projects where id = $1")
        .bind(foreign.id)
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(projects, 0, "the refused write must not store the project");
    let tasks: i64 = sqlx::query_scalar("select count(*) from tasks where id = $1")
        .bind(root.id)
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(tasks, 0, "the refused write must not store the root task");
}

/// `file_quality_scores.project_id references projects (id) on delete cascade`
/// (`0089_file_quality_scores.sql`): a score names a project that is there, and a write for a
/// missing one is the foreign key's `NotFound`. The memory adapter's
/// `awarding_a_score_for_a_project_that_is_gone_is_not_found` pins the same answer.
#[tokio::test]
async fn awarding_a_score_for_a_project_that_is_gone_is_not_found() {
    let Some(store) = test_store().await else {
        eprintln!("TEST_DATABASE_URL is unset; skipping Postgres integration test");
        return;
    };

    let blobs = vec!["a".repeat(40)];
    assert!(matches!(
        FileQualityScoreRepository::award_file_quality_scores(&store, Uuid::now_v7(), 2, &blobs)
            .await,
        Err(RepoError::NotFound)
    ));

    // An empty award returns before the insert can touch the foreign key, so it is `Ok` for a
    // project that is not there; the memory adapter's same-named test pins the same answer.
    assert!(
        FileQualityScoreRepository::award_file_quality_scores(&store, Uuid::now_v7(), 2, &[])
            .await
            .is_ok()
    );

    let owner = account("file-quality-owner");
    AccountRepository::insert(&store, &owner, &[])
        .await
        .unwrap();
    let project = Project::new(
        format!("File quality project {}", suffix()),
        None,
        "git@example.com:test/repo.git",
        owner.id,
    )
    .unwrap();
    ProjectRepository::insert(&store, &project).await.unwrap();
    ProjectRepository::delete(&store, project.id, project.version)
        .await
        .unwrap();

    assert!(matches!(
        FileQualityScoreRepository::award_file_quality_scores(&store, project.id, 2, &blobs).await,
        Err(RepoError::NotFound)
    ));
    let remaining: i64 =
        sqlx::query_scalar("select count(*) from file_quality_scores where project_id = $1")
            .bind(project.id)
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(remaining, 0);
}

/// A score never outlives the project it names, whichever of the two writes runs first: the
/// delete's cascade takes the rows the award wrote, and an award that lands after the delete is
/// the foreign key's `NotFound`. The memory adapter's
/// `awarding_a_score_never_outlives_the_project` pins the same visible state.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn awarding_a_score_never_outlives_the_project() {
    let Some(store) = test_store().await else {
        eprintln!("TEST_DATABASE_URL is unset; skipping Postgres integration test");
        return;
    };
    let store = Arc::new(store);

    let owner = account("file-quality-race");
    AccountRepository::insert(&*store, &owner, &[])
        .await
        .unwrap();
    let project = Project::new(
        format!("File quality race {}", suffix()),
        None,
        "git@example.com:test/repo.git",
        owner.id,
    )
    .unwrap();
    ProjectRepository::insert(&*store, &project).await.unwrap();
    let blobs: Vec<String> = (0..4)
        .map(|index| format!("{index:02x}").repeat(20))
        .collect();

    let writer = {
        let store = Arc::clone(&store);
        let blobs = blobs.clone();
        let project_id = project.id;
        tokio::spawn(async move {
            FileQualityScoreRepository::award_file_quality_scores(&*store, project_id, 2, &blobs)
                .await
        })
    };
    let deleter = {
        let store = Arc::clone(&store);
        let project_id = project.id;
        let version = project.version;
        tokio::spawn(async move { ProjectRepository::delete(&*store, project_id, version).await })
    };

    let (awarded, deleted) = tokio::join!(writer, deleter);
    let awarded = awarded.expect("the award task panicked");
    deleted
        .expect("the delete task panicked")
        .expect("the project was there");
    assert!(
        matches!(awarded, Ok(()) | Err(RepoError::NotFound)),
        "the award answered {awarded:?}"
    );
    let remaining: i64 =
        sqlx::query_scalar("select count(*) from file_quality_scores where project_id = $1")
            .bind(project.id)
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(remaining, 0);
    assert!(
        ProjectRepository::get(&*store, project.id)
            .await
            .unwrap()
            .is_none()
    );
}

/// The memory adapter's `insert_check_rejects_a_duplicate_id`: `git_merge_request_checks.id` is
/// the primary key, so a second check with an id that is already stored is a unique violation
/// and `map_write_error` answers `Duplicate`. The row another request owns stays where it is -
/// `checks_at_commit` is the input of the approve/merge gate, and a silent replacement would
/// change that gate's answer.
#[tokio::test]
async fn insert_check_rejects_a_duplicate_id() {
    let Some(store) = test_store().await else {
        eprintln!("TEST_DATABASE_URL is unset; skipping Postgres integration test");
        return;
    };

    let (_owner, project, request) = project_with_request(&store, "duplicate-check").await;
    let now = OffsetDateTime::now_utc();
    let check = GitMergeRequestCheckDAO {
        id: Uuid::now_v7(),
        project_id: project.id,
        merge_request_id: request.id,
        kind: "test".to_string(),
        command: "cargo test".to_string(),
        exit_code: Some(0),
        summary: "all green".to_string(),
        log: String::new(),
        commit: request.head_commit.clone(),
        created_at: now,
    };
    GitMergeRequestRepository::insert_check(&store, &check)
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
    let mut duplicate = check.clone();
    duplicate.merge_request_id = other.id;
    duplicate.commit = other.head_commit.clone();
    duplicate.summary = "overwrite the first check".to_string();

    assert!(matches!(
        GitMergeRequestRepository::insert_check(&store, &duplicate).await,
        Err(RepoError::Duplicate(_))
    ));

    let first = GitMergeRequestRepository::checks_at_commit(
        &store,
        project.id,
        request.id,
        &request.head_commit,
    )
    .await
    .unwrap();
    assert_eq!(first.len(), 1, "the refused write must not move the row");
    assert_eq!(
        first[0].summary, "all green",
        "the stored check must keep its summary"
    );
    assert!(
        GitMergeRequestRepository::checks_at_commit(
            &store,
            other.project_id,
            other.id,
            &other.head_commit
        )
        .await
        .unwrap()
        .is_empty(),
        "the refused write must not appear under the other request"
    );
}

/// The memory adapter's `save_diff_rejects_a_duplicate_id`: `git_merge_request_diffs.id` is the
/// primary key, so an id another request already holds is refused with `Duplicate` and the
/// transaction rolls back - that request keeps its diff, the request being written keeps none.
#[tokio::test]
async fn save_diff_rejects_a_duplicate_id() {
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
