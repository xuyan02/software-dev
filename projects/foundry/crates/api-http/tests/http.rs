//! End-to-end HTTP tests for authentication, project isolation and roles.

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode, header};
use foundry_adapter_memory::{
    InMemoryEventSink, InMemoryStore, InMemoryTaskDispatcher, MemoryAgentAdmin,
};
use foundry_adapter_policy::DemoPolicy;
use foundry_api_http::{AppState, SetupState};
use foundry_app::{
    AccountFilter, AccountRepository, AccountService, ArcheGateway, ArcheGatewayError, AuthService,
    CreateProject, GitMergeRequestRepository, GitMergeRequestService, IssueRepository,
    IssueService, MergeRequestRepository, MergeRequestService, ProjectRepository, ProjectService,
    ProjectUseCases, QualityRepository, QualityService, QualityUseCases, TaskCommand,
    TaskDispatcher, TaskLinkService, TaskLinkUseCases, TaskRepository, TaskService, TaskUseCases,
    TriggerService, TriggerUseCases, WorkflowCatalog, WorkflowService, WorkflowUseCases,
};
use foundry_domain::{
    Account, AccountKind, AccountRole, ProjectRole, QualityStage, RoleKey, TaskState, WorkflowId,
};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::sync::Arc;
use tower::ServiceExt;
use uuid::Uuid;

struct TestArcheRepos;

struct TestPurger(Arc<dyn ProjectUseCases>);

#[async_trait::async_trait]
impl foundry_api_http::ProjectPurger for TestPurger {
    async fn purge(
        &self,
        actor: foundry_domain::Actor,
        project_id: Uuid,
    ) -> Result<(), foundry_app::ServiceError> {
        self.0.delete(actor, project_id).await
    }
}

/// Stable branches for merge-request API tests; branch movement is a no-op
/// because those tests assert the Task-driven approval path.
struct TestMergeGateway;

const MR_SOURCE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const MR_TARGET: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

#[async_trait::async_trait]
impl ArcheGateway for TestMergeGateway {
    async fn branches(
        &self,
        _project: &foundry_domain::Project,
    ) -> Result<Vec<String>, ArcheGatewayError> {
        Ok(vec!["main".to_string(), "feature".to_string()])
    }

    async fn branch_head(
        &self,
        _project: &foundry_domain::Project,
        branch: &str,
    ) -> Result<Option<String>, ArcheGatewayError> {
        Ok(Some(match branch {
            "main" => MR_TARGET.to_string(),
            "feature" => MR_SOURCE.to_string(),
            _ => return Ok(None),
        }))
    }

    async fn content_digest(
        &self,
        _project: &foundry_domain::Project,
        _commit: &str,
    ) -> Result<String, ArcheGatewayError> {
        Ok("test-content-digest".to_string())
    }

    async fn is_ancestor(
        &self,
        _project: &foundry_domain::Project,
        ancestor: &str,
        descendant: &str,
    ) -> Result<bool, ArcheGatewayError> {
        Ok(ancestor == MR_TARGET && descendant == MR_SOURCE)
    }

    async fn diff(
        &self,
        _project: &foundry_domain::Project,
        _from_commit: &str,
        _to_commit: &str,
    ) -> Result<foundry_domain::MergeRequestDiff, ArcheGatewayError> {
        Ok(foundry_domain::MergeRequestDiff::default())
    }

    async fn comment_count(
        &self,
        _project: &foundry_domain::Project,
        _branch: &str,
        _commit: &str,
    ) -> Result<usize, ArcheGatewayError> {
        Ok(0)
    }

    async fn fast_forward(
        &self,
        _project: &foundry_domain::Project,
        _target_branch: &str,
        _expected_target: &str,
        _source_commit: &str,
    ) -> Result<(), ArcheGatewayError> {
        Ok(())
    }

    async fn delete_branch(
        &self,
        _project: &foundry_domain::Project,
        _branch: &str,
    ) -> Result<(), ArcheGatewayError> {
        Ok(())
    }
}

#[async_trait::async_trait]
impl foundry_app::ports::ArcheProvisioner for TestArcheRepos {
    async fn create_arche(
        &self,
        repo: &str,
        _branch: &str,
        _source_url: &str,
    ) -> Result<String, String> {
        Ok(format!("http://test/{repo}"))
    }
}

struct Harness {
    router: Router,
    store: Arc<InMemoryStore>,
    admin_token: String,
    admin_id: Uuid,
    project_id: String,
    tasks: Arc<TaskService>,
    dispatcher: Arc<InMemoryTaskDispatcher>,
}

async fn harness() -> Harness {
    harness_with_editor(missing_editor_dir()).await
}

/// A directory that does not exist, so the editor route answers 503.
fn missing_editor_dir() -> std::path::PathBuf {
    std::env::temp_dir().join(format!("foundry-editor-missing-{}", Uuid::now_v7()))
}

/// Builds the console with the workflow editor served from `editor_dir`.
async fn harness_with_editor(editor_dir: std::path::PathBuf) -> Harness {
    let store = Arc::new(InMemoryStore::new());
    let events = Arc::new(InMemoryEventSink::new());
    let policy = Arc::new(DemoPolicy);
    store.seed_builtin_workflows().unwrap();

    let issues = IssueService::new(Arc::clone(&store), Arc::clone(&events), policy);
    let accounts = Arc::new(AccountService::new(Arc::clone(&store), Arc::clone(&events)));

    let admin = accounts
        .create_first_admin("admin", "Administrator", "admin-password")
        .await
        .unwrap();

    let catalog: Arc<dyn WorkflowCatalog> = store.clone();
    let dispatcher = Arc::new(InMemoryTaskDispatcher::new(Arc::clone(&store)));
    let projects = Arc::new(ProjectService::new(
        Arc::clone(&store),
        Arc::clone(&store),
        Arc::clone(&events),
        catalog.clone(),
        dispatcher.clone(),
        Arc::new(TestArcheRepos),
    ));
    let auth = Arc::new(AuthService::new(Arc::clone(&store), Arc::clone(&store), 24));
    let task_repository: Arc<dyn TaskRepository> = store.clone();
    let tasks = Arc::new(TaskService::new(
        task_repository,
        dispatcher.clone(),
        Arc::clone(&catalog),
    ));
    let workflows_admin: Arc<dyn WorkflowUseCases> = Arc::new(WorkflowService::new(
        Arc::clone(&store),
        Arc::clone(&store),
        Arc::clone(&events),
    ));
    let task_links: Arc<dyn TaskLinkUseCases> = Arc::new(TaskLinkService::new(
        Arc::clone(&store),
        Arc::clone(&store),
        Arc::clone(&store),
        Arc::clone(&store),
        Arc::clone(&events),
    ));
    let merge_requests = Arc::new(MergeRequestService::new(
        Arc::clone(&store) as Arc<dyn MergeRequestRepository>,
        Arc::clone(&tasks) as Arc<dyn TaskUseCases>,
        dispatcher.clone(),
        Arc::clone(&catalog),
        Arc::clone(&store) as Arc<dyn AccountRepository>,
        Arc::new(TestMergeGateway),
    ));

    let project = projects
        .create(
            admin.actor(),
            CreateProject {
                name: "Primary".to_string(),
                description: None,
                git_repository: "git@example.com:test/repo.git".to_string(),
                git_branch: None,
                root_workflow_id: WorkflowId::new("project"),
            },
        )
        .await
        .unwrap();
    dispatcher.dispatch_ready().await.unwrap();
    dispatcher.process_pending(100).await.unwrap();

    let triggers: Arc<dyn TriggerUseCases> = Arc::new(TriggerService::new(
        Arc::clone(&store),
        Arc::clone(&store),
        Arc::clone(&store),
        Arc::clone(&tasks),
    ));
    let project_purger = Arc::new(TestPurger(Arc::clone(&projects) as Arc<dyn ProjectUseCases>));
    let quality: Arc<dyn QualityUseCases> = Arc::new(QualityService::new(Arc::clone(&store)));
    let router = foundry_api_http::router(AppState {
        issues: Arc::new(issues),
        accounts,
        projects,
        tasks: tasks.clone(),
        triggers,
        agents: Arc::new(MemoryAgentAdmin),
        agent_logs: Arc::new(foundry_shared::AgentLogFiles::new(
            std::env::temp_dir().join(format!("foundry-agent-logs-{}", Uuid::now_v7())),
        )),
        workflows: workflows_admin,
        quality,
        task_links,
        auth,
        setup: Arc::new(SetupState::new(
            false,
            "admin".to_string(),
            "Administrator".to_string(),
            None,
        )),
        editor: Arc::new(foundry_api_http::EditorAssets::new(editor_dir)),
        arche: Arc::new(foundry_api_http::ArcheAccess::new(std::env::temp_dir())),
        code: Arc::new(foundry_api_http::CodeAccess::new(std::env::temp_dir())),
        code_comments: Arc::new(foundry_app::CodeCommentService::new(Arc::clone(&store))),
        merge_requests: merge_requests.clone(),
        git_merge_requests: Arc::new(GitMergeRequestService::new(
            Arc::clone(&store) as Arc<dyn GitMergeRequestRepository>
        )),
        project_purger: Some(project_purger),
        git_import: None,
    });

    let token = login(&router, "admin", "admin-password").await;

    Harness {
        router,
        store,
        admin_token: token,
        admin_id: admin.id,
        project_id: project.id.to_string(),
        tasks,
        dispatcher,
    }
}

async fn send(router: &Router, request: Request<Body>) -> (StatusCode, HeaderMap, String) {
    let response = router.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, headers, String::from_utf8_lossy(&bytes).to_string())
}

#[tokio::test]
async fn suspended_accounts_lose_their_sessions() {
    let harness = harness().await;

    let member = body_json(
        &harness.router,
        json_request(
            "POST",
            "/api/v1/accounts",
            Some(&harness.admin_token),
            None,
            json!({
                "handle": "temporary",
                "display_name": "Temporary",
                "password": "temporary-password"
            }),
        ),
    )
    .await;
    let member_id = member["id"].as_str().unwrap().to_string();

    let token = login(&harness.router, "temporary", "temporary-password").await;
    let (status, _, _) = send(
        &harness.router,
        json_request("GET", "/api/v1/auth/me", Some(&token), None, json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    body_json(
        &harness.router,
        json_request(
            "PATCH",
            &format!("/api/v1/accounts/{member_id}"),
            Some(&harness.admin_token),
            None,
            json!({ "status": "suspended" }),
        ),
    )
    .await;

    let (status, _, _) = send(
        &harness.router,
        json_request("GET", "/api/v1/auth/me", Some(&token), None, json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let request = json_request(
        "POST",
        "/api/v1/auth/login",
        None,
        None,
        json!({ "handle": "temporary", "password": "temporary-password" }),
    );
    let (status, _, _) = send(&harness.router, request).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn agents_cannot_create_projects() {
    let harness = harness().await;
    create_account(&harness, "automation", "agent").await;
    let agent = login(&harness.router, "automation", "automation-password").await;

    let (status, _, body) = send(
        &harness.router,
        json_request(
            "POST",
            "/api/v1/projects",
            Some(&agent),
            None,
            json!({
                "git_repository": "git@example.com:test/repo.git",
                "name": "Agent project",
                "root_workflow_id": "autonomous_software_development"
            }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(error_body(&body)["code"], "unauthorized");
}

#[tokio::test]
async fn only_owners_can_delete_a_project_and_deletion_removes_its_data() {
    let harness = harness().await;
    create_account(&harness, "observer", "human").await;

    let project = body_json(
        &harness.router,
        json_request(
            "POST",
            "/api/v1/projects",
            Some(&harness.admin_token),
            None,
            json!({ "git_repository": "git@example.com:test/repo.git", "name": "Retired", "root_workflow_id": "project" }),
        ),
    )
    .await;
    let project_id = project["id"].as_str().unwrap().to_string();
    let root_task_id = project["root_task_id"].as_str().unwrap().to_string();

    body_json(
        &harness.router,
        json_request(
            "POST",
            &format!("/api/v1/projects/{project_id}/members"),
            Some(&harness.admin_token),
            None,
            json!({ "handle": "observer", "role": "member" }),
        ),
    )
    .await;
    let observer_token = login(&harness.router, "observer", "observer-password").await;

    let issue = body_json(
        &harness.router,
        json_request(
            "POST",
            "/api/v1/issues",
            Some(&harness.admin_token),
            Some(&project_id),
            json!({ "title": "Delete with the project", "description": "scoped" }),
        ),
    )
    .await;
    let issue_id = issue["id"].as_str().unwrap().to_string();

    let (status, _, _) = send(
        &harness.router,
        json_request(
            "DELETE",
            &format!("/api/v1/projects/{project_id}"),
            Some(&observer_token),
            None,
            json!({}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, _, _) = send(
        &harness.router,
        json_request(
            "DELETE",
            &format!("/api/v1/projects/{project_id}"),
            Some(&harness.admin_token),
            None,
            json!({}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    assert!(
        IssueRepository::get(&*harness.store, Uuid::parse_str(&issue_id).unwrap())
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        TaskRepository::get(&*harness.store, Uuid::parse_str(&root_task_id).unwrap())
            .await
            .unwrap()
            .is_none()
    );

    let (status, _, _) = send(
        &harness.router,
        json_request(
            "GET",
            &format!("/api/v1/projects/{project_id}"),
            Some(&harness.admin_token),
            None,
            json!({}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, _, _) = send(
        &harness.router,
        json_request(
            "GET",
            &format!("/api/v1/issues/{issue_id}"),
            Some(&harness.admin_token),
            Some(&project_id),
            json!({}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let projects = body_json(
        &harness.router,
        json_request(
            "GET",
            "/api/v1/projects",
            Some(&harness.admin_token),
            None,
            json!({}),
        ),
    )
    .await;
    assert!(
        projects
            .as_array()
            .unwrap()
            .iter()
            .all(|value| value["id"] != project_id.as_str())
    );
}

#[tokio::test]
async fn project_console_delete_redirects_and_clears_the_project_cookie() {
    let harness = harness().await;
    let project = body_json(
        &harness.router,
        json_request(
            "POST",
            "/api/v1/projects",
            Some(&harness.admin_token),
            None,
            json!({ "git_repository": "git@example.com:test/repo.git", "name": "Console delete", "root_workflow_id": "project" }),
        ),
    )
    .await;
    let project_id = project["id"].as_str().unwrap().to_string();

    let request = Request::builder()
        .method("POST")
        .uri(format!("/projects/{project_id}/delete"))
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .header(
            header::AUTHORIZATION,
            format!("Bearer {}", harness.admin_token),
        )
        .header(header::COOKIE, format!("foundry_project={project_id}"))
        .body(Body::from(""))
        .unwrap();
    let (status, headers, _) = send(&harness.router, request).await;

    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(headers[header::LOCATION], "/projects");
    assert!(
        headers
            .get_all(header::SET_COOKIE)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .any(|value| value.contains("foundry_project=;"))
    );
    assert!(
        ProjectRepository::get(&*harness.store, Uuid::parse_str(&project_id).unwrap())
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn only_owners_manage_projects_and_archived_projects_can_be_restored() {
    let harness = harness().await;

    body_json(
        &harness.router,
        json_request(
            "POST",
            "/api/v1/accounts",
            Some(&harness.admin_token),
            None,
            json!({
                "handle": "observer",
                "display_name": "Observer",
                "password": "observer-password"
            }),
        ),
    )
    .await;

    let project = body_json(
        &harness.router,
        json_request(
            "POST",
            "/api/v1/projects",
            Some(&harness.admin_token),
            None,
            json!({ "git_repository": "git@example.com:test/repo.git", "name": "Payments", "root_workflow_id": "project" }),
        ),
    )
    .await;
    assert!(
        project["arche_url"]
            .as_str()
            .unwrap()
            .starts_with("http://test/")
    );
    assert_eq!(project["git_repository"], "git@example.com:test/repo.git");
    assert_eq!(project["git_branch"], "main");
    assert_eq!(project["arche_branch"], "main");
    let project_id = project["id"].as_str().unwrap().to_string();

    body_json(
        &harness.router,
        json_request(
            "POST",
            &format!("/api/v1/projects/{project_id}/members"),
            Some(&harness.admin_token),
            None,
            json!({ "handle": "observer", "role": "member" }),
        ),
    )
    .await;

    let observer_token = login(&harness.router, "observer", "observer-password").await;
    let (status, _, _) = send(
        &harness.router,
        json_request(
            "PATCH",
            &format!("/api/v1/projects/{project_id}"),
            Some(&observer_token),
            None,
            json!({ "name": "Hijacked" }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, _, _) = send(
        &harness.router,
        json_request(
            "POST",
            &format!("/api/v1/projects/{project_id}/members"),
            Some(&observer_token),
            None,
            json!({ "handle": "admin", "role": "viewer" }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let archived = body_json(
        &harness.router,
        json_request(
            "PATCH",
            &format!("/api/v1/projects/{project_id}"),
            Some(&harness.admin_token),
            None,
            json!({ "status": "archived" }),
        ),
    )
    .await;
    assert_eq!(archived["status"], "archived");

    let restored = body_json(
        &harness.router,
        json_request(
            "PATCH",
            &format!("/api/v1/projects/{project_id}"),
            Some(&harness.admin_token),
            None,
            json!({ "name": "Payments Restored", "status": "active" }),
        ),
    )
    .await;
    assert_eq!(restored["status"], "active");
    assert_eq!(restored["name"], "Payments Restored");
}

fn json_request(
    method: &str,
    uri: &str,
    token: Option<&str>,
    project: Option<&str>,
    body: Value,
) -> Request<Body> {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(token) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    if let Some(project) = project {
        builder = builder.header("x-foundry-project", project);
    }
    builder.body(Body::from(body.to_string())).unwrap()
}

async fn login(router: &Router, handle: &str, password: &str) -> String {
    let request = json_request(
        "POST",
        "/api/v1/auth/login",
        None,
        None,
        json!({ "handle": handle, "password": password }),
    );
    let (status, _, body) = send(router, request).await;
    assert_eq!(status, StatusCode::OK, "login failed: {body}");
    let value: Value = serde_json::from_str(&body).unwrap();
    value["token"].as_str().unwrap().to_string()
}

async fn body_json(router: &Router, request: Request<Body>) -> Value {
    let (status, _, body) = send(router, request).await;
    assert!(status.is_success(), "request failed {status}: {body}");
    serde_json::from_str(&body).unwrap()
}

fn error_body(body: &str) -> Value {
    let value: Value = serde_json::from_str(body).unwrap();
    value["error"].clone()
}

async fn create_account(harness: &Harness, handle: &str, kind: &str) -> String {
    let account = body_json(
        &harness.router,
        json_request(
            "POST",
            "/api/v1/accounts",
            Some(&harness.admin_token),
            None,
            json!({
                "handle": handle,
                "display_name": handle,
                "kind": kind,
                "password": format!("{handle}-password"),
            }),
        ),
    )
    .await;
    account["id"].as_str().unwrap().to_string()
}

/// A request carrying an optional `If-Match: "<revision>"` precondition.
fn workflow_request(
    method: &str,
    uri: &str,
    token: &str,
    revision: Option<&str>,
    body: Value,
) -> Request<Body> {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::AUTHORIZATION, format!("Bearer {token}"));
    if let Some(revision) = revision {
        builder = builder.header(header::IF_MATCH, format!("\"{revision}\""));
    }
    builder.body(Body::from(body.to_string())).unwrap()
}

async fn copy_platform_workflow(router: &Router, token: &str, title: &str) -> String {
    let created = body_json(
        router,
        json_request(
            "POST",
            "/api/v1/workflows",
            Some(token),
            None,
            json!({
                "title": title,
                "copy_from": { "workflow_id": "iteration", "version": 1 },
            }),
        ),
    )
    .await;
    created["definition"]["id"].as_str().unwrap().to_string()
}

fn simple_body() -> Value {
    json!({
        "schema_version": 1,
        "roles": [{ "name": "actor", "kind": "agent", "assignment": "custom" }],
        "initial_stage": "work",
        "stages": [
            {
                "name": "work",
                "active_roles": ["actor"],
                "vars": { "done": { "type": "bool", "display_name": "Done" } },
                "operations": [{
                    "name": "finish",
                    "display_name": "Finish",
                    "description": "Finish the task.",
                    "roles": ["actor"],
                    "action": "done = true"
                }],
                "transitions": [{
                    "on": "done",
                    "action": "result = 'done'",
                    "to": "ended"
                }]
            }
        ]
    })
}

fn child_body(workflow: &str) -> Value {
    json!({
        "schema_version": 1,
        "roles": [{ "name": "actor", "kind": "agent", "assignment": "custom" }],
        "initial_stage": "start",
        "stages": [
            {
                "name": "start",
                "active_roles": ["actor"],
                "vars": { "done": { "type": "bool", "display_name": "Done" } },
                "created": [{ "create_child": {
                    "workflow": workflow,
                    "title": format!("Child {{count_children('{workflow}')}}")
                }}],
                "operations": [{
                    "name": "run",
                    "display_name": "Run",
                    "description": "Create the child and continue.",
                    "roles": ["actor"],
                    "action": "done = true"
                }],
                "transitions": [{
                    "on": "done",
                    "action": "result = 'done'",
                    "to": "ended"
                }]
            }
        ]
    })
}

#[tokio::test]
async fn unauthenticated_requests_are_rejected() {
    let harness = harness().await;

    let (status, _, _) = send(
        &harness.router,
        json_request("GET", "/api/v1/issues", None, None, json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, headers, _) = send(
        &harness.router,
        Request::builder().uri("/").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(headers.get(header::LOCATION).unwrap(), "/login");
}

#[tokio::test]
async fn login_and_logout_revoke_the_session() {
    let harness = harness().await;

    let me = body_json(
        &harness.router,
        json_request(
            "GET",
            "/api/v1/auth/me",
            Some(&harness.admin_token),
            None,
            json!({}),
        ),
    )
    .await;
    assert_eq!(me["handle"], "admin");
    assert_eq!(me["role"], "admin");

    let (status, _, _) = send(
        &harness.router,
        json_request(
            "POST",
            "/api/v1/auth/logout",
            Some(&harness.admin_token),
            None,
            json!({}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (status, _, _) = send(
        &harness.router,
        json_request(
            "GET",
            "/api/v1/auth/me",
            Some(&harness.admin_token),
            None,
            json!({}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn task_console_lists_the_tree_and_links_the_issue() {
    let harness = harness().await;

    let request = Request::builder()
        .method("POST")
        .uri("/login")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from("handle=admin&password=admin-password&next=%2F"))
        .unwrap();
    let (status, headers, _) = send(&harness.router, request).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let cookie = headers
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();

    let list = body_json(
        &harness.router,
        json_request(
            "GET",
            "/api/v1/tasks",
            Some(&harness.admin_token),
            Some(&harness.project_id),
            json!({}),
        ),
    )
    .await;
    let child_id = list
        .as_array()
        .unwrap()
        .iter()
        .find(|task| task["workflow"] == "goal_clarification")
        .and_then(|task| task["id"].as_str())
        .unwrap()
        .to_string();

    let request = Request::builder()
        .uri("/tasks")
        .header(header::COOKIE, &cookie)
        .body(Body::empty())
        .unwrap();
    let (status, _, body) = send(&harness.router, request).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("项目文档撰写"));
    assert!(body.contains("goal_clarification"));
    assert!(body.contains("智能体"));
    assert!(body.contains(r#"name="state""#));

    let request = Request::builder()
        .uri("/tasks?state=pending")
        .header(header::COOKIE, &cookie)
        .body(Body::empty())
        .unwrap();
    let (status, _, body) = send(&harness.router, request).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("goal_clarification"));
    assert!(body.contains("当前筛选"));

    let request = Request::builder()
        .uri("/tasks?state=completed")
        .header(header::COOKIE, &cookie)
        .body(Body::empty())
        .unwrap();
    let (status, _, body) = send(&harness.router, request).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!body.contains("goal_clarification"));
    assert!(body.contains("该状态下没有任务"));

    let request = Request::builder()
        .uri(format!("/tasks/{child_id}"))
        .header(header::COOKIE, &cookie)
        .body(Body::empty())
        .unwrap();
    let (status, _, body) = send(&harness.router, request).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("项目文档撰写"));
    assert!(body.contains("Project clarification: Primary"));
    assert!(body.contains("打开议题"));
}

#[tokio::test]
async fn agents_page_is_admin_only() {
    let harness = harness().await;

    let request = Request::builder()
        .method("POST")
        .uri("/login")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from("handle=admin&password=admin-password&next=%2F"))
        .unwrap();
    let (status, headers, _) = send(&harness.router, request).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let cookie = headers
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();

    let request = Request::builder()
        .uri("/agents")
        .header(header::COOKIE, &cookie)
        .body(Body::empty())
        .unwrap();
    let (status, _, body) = send(&harness.router, request).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("智能体由平台定义"));
    assert!(body.contains("平台还没有注册智能体"));

    let request = Request::builder()
        .uri(format!("/agents/{}/logs", Uuid::now_v7()))
        .header(header::COOKIE, &cookie)
        .body(Body::empty())
        .unwrap();
    let (status, _, _) = send(&harness.router, request).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn web_login_sets_a_cookie_session() {
    let harness = harness().await;

    let request = Request::builder()
        .method("POST")
        .uri("/login")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from("handle=admin&password=admin-password&next=%2F"))
        .unwrap();
    let (status, headers, _) = send(&harness.router, request).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let cookie = headers
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(cookie.starts_with("foundry_session="));

    let request = Request::builder()
        .uri("/")
        .header(header::COOKIE, cookie.split(';').next().unwrap())
        .body(Body::empty())
        .unwrap();
    let (status, _, body) = send(&harness.router, request).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("工作台"));
}

#[tokio::test]
async fn workflows_console_lists_the_platform_catalog() {
    let harness = harness().await;

    let request = Request::builder()
        .method("POST")
        .uri("/login")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(
            "handle=admin&password=admin-password&next=%2Fworkflows",
        ))
        .unwrap();
    let (status, headers, _) = send(&harness.router, request).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let cookie = headers
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();

    let request = Request::builder()
        .uri("/workflows")
        .header(header::COOKIE, cookie)
        .body(Body::empty())
        .unwrap();
    let (status, _, body) = send(&harness.router, request).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("新建流程"));
    assert!(body.contains("Project lifecycle"));
    assert!(!body.contains("Iteration"));
    assert!(!body.contains("/workflows/editor/iteration"));
}

#[tokio::test]
async fn the_editor_answers_503_until_it_is_built() {
    let harness = harness().await;
    let request = Request::get("/workflows/editor/workflows/iteration")
        .body(Body::empty())
        .unwrap();
    let (status, _, body) = send(&harness.router, request).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(body.contains("not built"), "{body}");
}

#[tokio::test]
async fn the_editor_serves_assets_and_falls_back_to_the_spa() {
    let dir = std::env::temp_dir().join(format!("foundry-editor-{}", Uuid::now_v7()));
    std::fs::create_dir_all(dir.join("assets")).unwrap();
    std::fs::write(
        dir.join("index.html"),
        "<!doctype html><div id=root>编辑器</div>",
    )
    .unwrap();
    std::fs::write(dir.join("assets/app.js"), "console.log('editor')").unwrap();
    let harness = harness_with_editor(dir.clone()).await;

    for (path, expected) in [
        ("/workflows/editor/", "<div id=root>"),
        ("/workflows/editor/assets/app.js", "console.log"),
        ("/workflows/editor/workflows/iteration", "<div id=root>"),
    ] {
        let request = Request::get(path).body(Body::empty()).unwrap();
        let (status, _, body) = send(&harness.router, request).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        assert!(body.contains(expected), "{path}: {body}");
    }

    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn issue_can_be_created_in_a_work_pool() {
    let harness = harness().await;
    let issue = body_json(
        &harness.router,
        json_request(
            "POST",
            "/api/v1/issues",
            Some(&harness.admin_token),
            Some(&harness.project_id),
            json!({
                "title": "Design the login page",
                "description": "Create the design for the login page.",
                "kind": "task_request",
                "pool": "design"
            }),
        ),
    )
    .await;
    assert_eq!(issue["status"], "pooled");
    assert_eq!(issue["pool"], "design");
}

#[tokio::test]
async fn issue_triage_result_is_structured() {
    let harness = harness().await;
    let issue = body_json(
        &harness.router,
        json_request(
            "POST",
            "/api/v1/issues",
            Some(&harness.admin_token),
            Some(&harness.project_id),
            json!({
                "title": "Login fails",
                "description": "The login button does nothing",
                "kind": "bug",
                "severity": "s2"
            }),
        ),
    )
    .await;
    let issue_id = issue["id"].as_str().unwrap();
    let triaged = body_json(
        &harness.router,
        json_request(
            "POST",
            &format!("/api/v1/issues/{issue_id}/triage"),
            Some(&harness.admin_token),
            Some(&harness.project_id),
            json!({
                "classification": "design_defect",
                "root_cause": "The design does not define the error path",
                "confidence": "high",
                "decision": "Update the design, then fix the code",
                "notes": "Affects the login module"
            }),
        ),
    )
    .await;
    assert_eq!(triaged["triage"]["classification"], "design_defect");
    assert_eq!(triaged["triage"]["confidence"], "high");
    let fetched = body_json(
        &harness.router,
        json_request(
            "GET",
            &format!("/api/v1/issues/{issue_id}"),
            Some(&harness.admin_token),
            Some(&harness.project_id),
            json!({}),
        ),
    )
    .await;
    assert_eq!(
        fetched["triage"]["root_cause"],
        "The design does not define the error path"
    );
}

#[tokio::test]
async fn triggers_can_be_created_and_run_manually() {
    let harness = harness().await;
    let trigger = body_json(
        &harness.router,
        json_request(
            "POST",
            &format!("/api/v1/projects/{}/triggers", harness.project_id),
            Some(&harness.admin_token),
            Some(&harness.project_id),
            json!({
                "name": "Daily design check",
                "workflow_id": "design_inspection",
                "schedule": "manual",
                "input": { "scope": "design/app" }
            }),
        ),
    )
    .await;
    assert_eq!(trigger["schedule"], "manual");
    let trigger_id = trigger["id"].as_str().unwrap();

    let listed = body_json(
        &harness.router,
        json_request(
            "GET",
            &format!("/api/v1/projects/{}/triggers", harness.project_id),
            Some(&harness.admin_token),
            Some(&harness.project_id),
            json!({}),
        ),
    )
    .await;
    assert_eq!(listed.as_array().unwrap().len(), 1);

    let run = body_json(
        &harness.router,
        json_request(
            "POST",
            &format!(
                "/api/v1/projects/{}/triggers/{trigger_id}/run",
                harness.project_id
            ),
            Some(&harness.admin_token),
            Some(&harness.project_id),
            json!({}),
        ),
    )
    .await;
    assert_eq!(run["reason"], "manual");
    let task_id = run["task_id"].as_str().unwrap();
    let task = body_json(
        &harness.router,
        json_request(
            "GET",
            &format!("/api/v1/tasks/{task_id}"),
            Some(&harness.admin_token),
            Some(&harness.project_id),
            json!({}),
        ),
    )
    .await;
    assert_eq!(task["workflow"], "design_inspection");
    assert_eq!(task["input"]["scope"], "design/app");

    let (status, _, body) = send(
        &harness.router,
        json_request(
            "POST",
            &format!(
                "/api/v1/projects/{}/triggers/{trigger_id}/run",
                harness.project_id
            ),
            Some(&harness.admin_token),
            Some(&harness.project_id),
            json!({}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        error_body(&body)["message"]
            .as_str()
            .is_some_and(|message| message.contains("上一轮触发器任务还没有结束"))
    );

    body_json(
        &harness.router,
        json_request(
            "PATCH",
            &format!("/api/v1/projects/{}", harness.project_id),
            Some(&harness.admin_token),
            None,
            json!({ "status": "archived" }),
        ),
    )
    .await;
    let (status, _, _) = send(
        &harness.router,
        json_request(
            "POST",
            &format!(
                "/api/v1/projects/{}/triggers/{trigger_id}/run",
                harness.project_id
            ),
            Some(&harness.admin_token),
            Some(&harness.project_id),
            json!({}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn project_creation_creates_the_default_triggers() {
    let harness = harness().await;
    let project = body_json(
        &harness.router,
        json_request(
            "POST",
            "/api/v1/projects",
            Some(&harness.admin_token),
            None,
            json!({
                "git_repository": "git@example.com:test/repo.git",
                "name": "Deterministic setup",
                "root_workflow_id": "software_development"
            }),
        ),
    )
    .await;
    let project_id = project["id"].as_str().unwrap();
    let triggers = body_json(
        &harness.router,
        json_request(
            "GET",
            &format!("/api/v1/projects/{project_id}/triggers"),
            Some(&harness.admin_token),
            Some(project_id),
            json!({}),
        ),
    )
    .await;
    let triggers = triggers.as_array().unwrap();
    assert_eq!(triggers.len(), 1);
    assert_eq!(triggers[0]["workflow_id"], "code_optimization");
    assert_eq!(triggers[0]["name"], "代码优化");
    assert_eq!(
        triggers[0]["description"],
        "手动触发一次代码优化：L2-L5 审查、开发和人工合入。"
    );
    assert_eq!(
        triggers[0]["description_template"],
        "手动触发代码优化任务。"
    );
    assert_eq!(triggers[0]["schedule"], "manual");
}

#[tokio::test]
async fn inspections_create_specialized_tasks() {
    let harness = harness().await;
    let (status, _, body) = send(
        &harness.router,
        json_request(
            "POST",
            &format!("/api/v1/projects/{}/inspections", harness.project_id),
            Some(&harness.admin_token),
            Some(&harness.project_id),
            json!({ "kind": "consistency", "scope": "src" }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let body: Value = serde_json::from_str(&body).expect("task json");
    assert_eq!(body["workflow"], "consistency_inspection");
    assert_eq!(body["input"]["scope"], "src");
}

#[tokio::test]
async fn creating_an_issue_leaves_it_for_the_triage_check_task() {
    let harness = harness().await;
    let issue = body_json(
        &harness.router,
        json_request(
            "POST",
            "/api/v1/issues",
            Some(&harness.admin_token),
            Some(&harness.project_id),
            json!({
                "title": "Login fails",
                "description": "The login button does nothing",
                "kind": "bug",
                "severity": "s2"
            }),
        ),
    )
    .await;
    let issue_id = issue["id"].as_str().unwrap();
    harness.dispatcher.process_pending(100).await.unwrap();

    let tasks = body_json(
        &harness.router,
        json_request(
            "GET",
            "/api/v1/tasks",
            Some(&harness.admin_token),
            Some(&harness.project_id),
            json!({}),
        ),
    )
    .await;
    let tasks = tasks.as_array().unwrap();
    assert!(
        tasks.iter().all(|task| task["workflow"] != "issue_triage"),
        "the old per-issue triage task must not be created"
    );
    let issue = body_json(
        &harness.router,
        json_request(
            "GET",
            &format!("/api/v1/issues/{issue_id}"),
            Some(&harness.admin_token),
            Some(&harness.project_id),
            json!({}),
        ),
    )
    .await;
    assert_eq!(issue["status"], "open");
    assert!(issue["triage"].is_null());
}

#[tokio::test]
async fn issues_are_isolated_between_projects() {
    let harness = harness().await;

    let project = body_json(
        &harness.router,
        json_request(
            "POST",
            "/api/v1/projects",
            Some(&harness.admin_token),
            None,
            json!({ "git_repository": "git@example.com:test/repo.git", "name": "Payments", "root_workflow_id": "project" }),
        ),
    )
    .await;
    let other_id = project["id"].as_str().unwrap();

    let issue = body_json(
        &harness.router,
        json_request(
            "POST",
            "/api/v1/issues",
            Some(&harness.admin_token),
            Some(harness.project_id.as_str()),
            json!({ "title": "Only here", "description": "primary project" }),
        ),
    )
    .await;
    let issue_id = issue["id"].as_str().unwrap();
    let issue_project = issue["project_id"].as_str().unwrap();
    assert_eq!(issue_project, harness.project_id.as_str());

    let (status, _, _) = send(
        &harness.router,
        json_request(
            "GET",
            &format!("/api/v1/issues/{issue_id}"),
            Some(&harness.admin_token),
            Some(other_id),
            json!({}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let listed = body_json(
        &harness.router,
        json_request(
            "GET",
            "/api/v1/issues",
            Some(&harness.admin_token),
            Some(other_id),
            json!({}),
        ),
    )
    .await;
    // The other project has its own clarification Issue, but it must not see
    // the primary project's issue.
    assert!(
        listed
            .as_array()
            .unwrap()
            .iter()
            .all(|value| { value["project_id"] == other_id && value["id"] != issue_id })
    );

    let listed = body_json(
        &harness.router,
        json_request(
            "GET",
            "/api/v1/issues",
            Some(&harness.admin_token),
            Some(harness.project_id.as_str()),
            json!({}),
        ),
    )
    .await;
    assert!(
        listed
            .as_array()
            .unwrap()
            .iter()
            .any(|value| value["id"] == issue_id)
    );
}

#[tokio::test]
async fn project_roles_limit_contributions_and_visibility() {
    let harness = harness().await;

    body_json(
        &harness.router,
        json_request(
            "POST",
            "/api/v1/accounts",
            Some(&harness.admin_token),
            None,
            json!({
                "handle": "reviewer",
                "display_name": "Reviewer",
                "kind": "agent",
                "role": "member",
                "password": "reviewer-password"
            }),
        ),
    )
    .await;

    let project = body_json(
        &harness.router,
        json_request(
            "POST",
            "/api/v1/projects",
            Some(&harness.admin_token),
            None,
            json!({ "git_repository": "git@example.com:test/repo.git", "name": "Payments", "root_workflow_id": "project" }),
        ),
    )
    .await;
    let project_id = project["id"].as_str().unwrap();

    body_json(
        &harness.router,
        json_request(
            "POST",
            &format!("/api/v1/projects/{project_id}/members"),
            Some(&harness.admin_token),
            None,
            json!({ "handle": "reviewer", "role": "viewer" }),
        ),
    )
    .await;

    let viewer_token = login(&harness.router, "reviewer", "reviewer-password").await;

    let projects = body_json(
        &harness.router,
        json_request(
            "GET",
            "/api/v1/projects",
            Some(&viewer_token),
            None,
            json!({}),
        ),
    )
    .await;
    assert_eq!(projects.as_array().unwrap().len(), 1);
    assert_eq!(projects[0]["name"], "Payments");

    let (status, _, _) = send(
        &harness.router,
        json_request(
            "GET",
            "/api/v1/issues",
            Some(&viewer_token),
            Some(project_id),
            json!({}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // An explicit project the account cannot see is not silently replaced by
    // another visible project.
    let (status, _, _) = send(
        &harness.router,
        json_request(
            "GET",
            "/api/v1/issues",
            Some(&viewer_token),
            Some(harness.project_id.as_str()),
            json!({}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, _, _) = send(
        &harness.router,
        json_request(
            "POST",
            "/api/v1/issues",
            Some(&viewer_token),
            Some(project_id),
            json!({ "title": "Not allowed", "description": "viewer" }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn only_admins_manage_accounts() {
    let harness = harness().await;

    let member = body_json(
        &harness.router,
        json_request(
            "POST",
            "/api/v1/accounts",
            Some(&harness.admin_token),
            None,
            json!({
                "handle": "member",
                "display_name": "Member",
                "password": "member-password"
            }),
        ),
    )
    .await;
    assert_eq!(member["role"], "member");

    let member_token = login(&harness.router, "member", "member-password").await;
    let (status, _, _) = send(
        &harness.router,
        json_request(
            "GET",
            "/api/v1/accounts",
            Some(&member_token),
            None,
            json!({}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let accounts = body_json(
        &harness.router,
        json_request(
            "GET",
            "/api/v1/accounts",
            Some(&harness.admin_token),
            None,
            json!({}),
        ),
    )
    .await;
    assert_eq!(accounts.as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn mcp_requires_auth_and_uses_the_authenticated_project() {
    let harness = harness().await;

    let (status, _, _) = send(
        &harness.router,
        json_request(
            "POST",
            "/mcp",
            None,
            Some(harness.project_id.as_str()),
            json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let tools = body_json(
        &harness.router,
        json_request(
            "POST",
            "/mcp",
            Some(&harness.admin_token),
            Some(harness.project_id.as_str()),
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
        ),
    )
    .await;
    let schema = &tools["result"]["tools"][0]["inputSchema"]["properties"];
    assert!(schema.get("actor").is_none());
    let names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    assert!(names.contains(&"list_workflows"));
    assert!(names.contains(&"get_workflow"));

    let listed = body_json(
        &harness.router,
        json_request(
            "POST",
            "/mcp",
            Some(&harness.admin_token),
            Some(harness.project_id.as_str()),
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": { "name": "list_workflows", "arguments": {} }
            }),
        ),
    )
    .await;
    assert_eq!(listed["result"]["isError"], false);
    assert_eq!(
        listed["result"]["structuredContent"]
            .as_array()
            .unwrap()
            .len(),
        41
    );

    let created = body_json(
        &harness.router,
        json_request(
            "POST",
            "/mcp",
            Some(&harness.admin_token),
            Some(harness.project_id.as_str()),
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "create_issue",
                    "arguments": { "title": "From MCP", "description": "agent work" }
                }
            }),
        ),
    )
    .await;
    assert_eq!(created["result"]["isError"], false);
    assert_eq!(
        created["result"]["structuredContent"]["project_id"],
        harness.project_id.as_str()
    );
}

#[tokio::test]
async fn setup_creates_the_first_admin_and_is_unreachable_afterwards() {
    let store = Arc::new(InMemoryStore::new());
    store.seed_builtin_workflows().unwrap();
    let events = Arc::new(InMemoryEventSink::new());
    let accounts = Arc::new(AccountService::new(Arc::clone(&store), Arc::clone(&events)));
    let catalog: Arc<dyn WorkflowCatalog> = store.clone();
    let dispatcher = Arc::new(InMemoryTaskDispatcher::new(Arc::clone(&store)));
    let projects = Arc::new(ProjectService::new(
        Arc::clone(&store),
        Arc::clone(&store),
        Arc::clone(&events),
        catalog.clone(),
        dispatcher.clone(),
        Arc::new(TestArcheRepos),
    ));
    let auth = Arc::new(AuthService::new(Arc::clone(&store), Arc::clone(&store), 24));
    let task_repository: Arc<dyn TaskRepository> = store.clone();
    let tasks = Arc::new(TaskService::new(
        task_repository,
        dispatcher.clone(),
        Arc::clone(&catalog),
    ));
    let workflows_admin: Arc<dyn WorkflowUseCases> = Arc::new(WorkflowService::new(
        Arc::clone(&store),
        Arc::clone(&store),
        Arc::clone(&events),
    ));
    let task_links: Arc<dyn TaskLinkUseCases> = Arc::new(TaskLinkService::new(
        Arc::clone(&store),
        Arc::clone(&store),
        Arc::clone(&store),
        Arc::clone(&store),
        Arc::clone(&events),
    ));
    let merge_requests = Arc::new(MergeRequestService::new(
        Arc::clone(&store) as Arc<dyn MergeRequestRepository>,
        Arc::clone(&tasks) as Arc<dyn TaskUseCases>,
        dispatcher.clone(),
        Arc::clone(&catalog),
        Arc::clone(&store) as Arc<dyn AccountRepository>,
        Arc::new(TestMergeGateway),
    ));
    let issues = IssueService::new(
        Arc::clone(&store),
        Arc::clone(&events),
        Arc::new(DemoPolicy),
    );

    // Setup creates the administrator only. It must not invent a project.
    let setup = Arc::new(SetupState::new(
        true,
        "admin".to_string(),
        "Administrator".to_string(),
        Some("setup-pass"),
    ));
    let triggers: Arc<dyn TriggerUseCases> = Arc::new(TriggerService::new(
        Arc::clone(&store),
        Arc::clone(&store),
        Arc::clone(&store),
        Arc::clone(&tasks),
    ));
    let quality: Arc<dyn QualityUseCases> = Arc::new(QualityService::new(Arc::clone(&store)));
    let router = foundry_api_http::router(AppState {
        issues: Arc::new(issues),
        accounts: accounts.clone(),
        projects,
        tasks,
        triggers,
        agents: Arc::new(MemoryAgentAdmin),
        agent_logs: Arc::new(foundry_shared::AgentLogFiles::new(
            std::env::temp_dir().join(format!("foundry-agent-logs-{}", Uuid::now_v7())),
        )),
        workflows: workflows_admin,
        quality,
        task_links,
        auth: auth.clone(),
        setup: Arc::clone(&setup),
        editor: Arc::new(foundry_api_http::EditorAssets::new(missing_editor_dir())),
        arche: Arc::new(foundry_api_http::ArcheAccess::new(std::env::temp_dir())),
        code: Arc::new(foundry_api_http::CodeAccess::new(std::env::temp_dir())),
        code_comments: Arc::new(foundry_app::CodeCommentService::new(Arc::clone(&store))),
        merge_requests,
        git_merge_requests: Arc::new(GitMergeRequestService::new(
            Arc::clone(&store) as Arc<dyn GitMergeRequestRepository>
        )),
        project_purger: None,
        git_import: None,
    });

    // Every route is blocked and API calls get a 503.
    let (status, headers, _) = send(&router, Request::get("/").body(Body::empty()).unwrap()).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(headers[header::LOCATION], "/setup");

    let (status, headers, _) = send(
        &router,
        Request::get("/api/v1/issues").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(headers[header::CONTENT_TYPE], "application/json");

    // Step one asks for the configured initial identity, not the administrator
    // credentials yet.
    let (status, _, body) =
        send(&router, Request::get("/setup").body(Body::empty()).unwrap()).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("初始账号"));
    assert!(body.contains("登录初始化"));
    assert!(!body.contains("管理员密码"));

    // A wrong initial account or password is rejected and never echoed.
    let (status, _, body) = send(
        &router,
        Request::post("/setup")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from("handle=admin&password=not-the-password"))
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(body.contains("初始账号或密码不正确"));
    assert!(!body.contains("not-the-password"));
    assert!(accounts.setup_required().await.unwrap());

    let (status, _, body) = send(
        &router,
        Request::post("/setup")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from("handle=not-admin&password=setup-pass"))
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(body.contains("初始账号或密码不正确"));
    assert!(accounts.setup_required().await.unwrap());

    // The configured initial identity signs in and receives a short-lived
    // ticket. This step does not create an account.
    let (status, headers, _) = send(
        &router,
        Request::post("/setup")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from("handle=admin&password=setup-pass"))
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(headers[header::LOCATION], "/setup");
    let cookie = headers
        .get(header::SET_COOKIE)
        .expect("setup ticket cookie")
        .to_str()
        .unwrap();
    assert!(cookie.contains("foundry_setup="));
    let ticket = cookie.split(';').next().unwrap().to_string();
    assert!(accounts.setup_required().await.unwrap());

    // With the ticket, the same page offers the real administrator form.
    let (status, _, body) = send(
        &router,
        Request::get("/setup")
            .header(header::COOKIE, ticket.as_str())
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("创建管理员"));
    assert!(body.contains("管理员密码"));
    assert!(body.contains("action=\"/setup/admin\""));

    // Without the ticket, the creation endpoint is not reachable.
    let (status, headers, _) = send(
        &router,
        Request::post("/setup/admin")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(
                "handle=admin&display_name=Administrator&password=first-password&confirm_password=first-password",
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(headers[header::LOCATION], "/setup");
    assert!(accounts.setup_required().await.unwrap());

    // Mismatched confirmation is rejected without creating anything.
    let (status, _, body) = send(
        &router,
        Request::post("/setup/admin")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header(header::COOKIE, ticket.as_str())
            .body(Body::from(
                "handle=admin&display_name=Administrator&password=first-password&confirm_password=other",
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body.contains("两次输入的密码不一致"));
    assert!(accounts.setup_required().await.unwrap());

    // A valid creation makes the real administrator and a login session and
    // closes setup. The operator chooses the first project separately.
    let (status, headers, _) = send(
        &router,
        Request::post("/setup/admin")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header(header::COOKIE, ticket.as_str())
            .body(Body::from(
                "handle=admin&display_name=Administrator&password=first-password&confirm_password=first-password",
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(headers[header::LOCATION], "/projects");
    let cookies = headers
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .collect::<Vec<_>>();
    assert!(
        cookies
            .iter()
            .any(|value| value.contains("foundry_session="))
    );
    assert!(
        cookies
            .iter()
            .any(|value| value.contains("foundry_setup=") && value.contains("Max-Age=0")),
        "the setup ticket must be cleared after creation"
    );
    assert!(!setup.is_required());

    let all = AccountRepository::list(&*store, AccountFilter::default())
        .await
        .unwrap();
    assert_eq!(all.len(), 1);
    assert!(all[0].is_admin());
    assert!(auth.login("admin", "first-password").await.is_ok());
    assert!(
        auth.login("admin", "setup-pass").await.is_err(),
        "the initial credentials must not become the admin password"
    );

    let all_projects = ProjectRepository::list(&*store, Default::default())
        .await
        .unwrap();
    assert!(
        all_projects.is_empty(),
        "setup must not create a project; the administrator creates the first one explicitly"
    );

    // Setup is gone: both steps redirect to login, and the old ticket is dead.
    let (status, headers, _) =
        send(&router, Request::get("/setup").body(Body::empty()).unwrap()).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(headers[header::LOCATION], "/login");

    let (status, headers, _) = send(
        &router,
        Request::post("/setup")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from("handle=admin&password=setup-pass"))
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(headers[header::LOCATION], "/login");

    let (status, headers, _) = send(
        &router,
        Request::post("/setup/admin")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header(header::COOKIE, ticket.as_str())
            .body(Body::from(
                "handle=other&display_name=Other&password=second-password&confirm_password=second-password",
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(headers[header::LOCATION], "/login");
    assert_eq!(
        AccountRepository::list(&*store, AccountFilter::default())
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn create_first_admin_requires_an_empty_account_table() {
    let store = Arc::new(InMemoryStore::new());
    let events = Arc::new(InMemoryEventSink::new());
    let accounts = AccountService::new(Arc::clone(&store), Arc::clone(&events));

    assert!(accounts.setup_required().await.unwrap());
    assert!(
        accounts
            .create_first_admin("admin", "Administrator", "")
            .await
            .is_err(),
        "an empty password must be rejected"
    );

    let admin = accounts
        .create_first_admin("admin", "Administrator", "first-password")
        .await
        .unwrap();
    assert!(admin.is_admin());
    assert!(!accounts.setup_required().await.unwrap());

    assert!(
        accounts
            .create_first_admin("other", "Other", "second-password")
            .await
            .is_err(),
        "setup must never run once accounts exist"
    );

    let auth = AuthService::new(Arc::clone(&store), Arc::clone(&store), 24);
    assert!(auth.login("admin", "first-password").await.is_ok());

    let all = AccountRepository::list(&*store, AccountFilter::default())
        .await
        .unwrap();
    assert_eq!(all.len(), 1);
}

#[tokio::test]
async fn project_creation_creates_the_root_and_goal_clarification() {
    let harness = harness().await;

    let list = body_json(
        &harness.router,
        json_request(
            "GET",
            "/api/v1/tasks",
            Some(&harness.admin_token),
            Some(&harness.project_id),
            json!({}),
        ),
    )
    .await;
    let tasks = list.as_array().unwrap();
    assert_eq!(tasks.len(), 2);

    let root = tasks
        .iter()
        .find(|task| task["parent_id"].is_null())
        .expect("root task");
    assert_eq!(root["workflow"], "project");
    assert_eq!(root["workflow_version"], 1);
    assert_eq!(root["state"], "in_progress");
    assert_eq!(root["stage"], "goal");
    assert_eq!(root["dispatch_state"], "running");

    let child = tasks
        .iter()
        .find(|task| task["workflow"] == "goal_clarification")
        .expect("goal clarification child");
    assert_eq!(child["parent_id"], root["id"]);
    assert_eq!(child["state"], "pending");
    assert_eq!(child["stage"], "clarification");
    assert_eq!(child["dispatch_state"], "ready");

    let detail = body_json(
        &harness.router,
        json_request(
            "GET",
            &format!("/api/v1/tasks/{}", child["id"].as_str().unwrap()),
            Some(&harness.admin_token),
            Some(&harness.project_id),
            json!({}),
        ),
    )
    .await;
    assert_eq!(detail["allowed_operations"], json!([]));
    assert_eq!(detail["actors"], json!([]));
    assert_eq!(detail["role_specs"].as_array().unwrap().len(), 5);

    let ready = body_json(
        &harness.router,
        json_request(
            "GET",
            "/api/v1/tasks?dispatch_state=ready",
            Some(&harness.admin_token),
            Some(&harness.project_id),
            json!({}),
        ),
    )
    .await;
    assert_eq!(ready.as_array().unwrap().len(), 1);
    assert_eq!(ready[0]["workflow"], "goal_clarification");

    // The child's `task.created` action creates the clarification Issue and
    // links it to the Task.
    let issues = body_json(
        &harness.router,
        json_request(
            "GET",
            "/api/v1/issues",
            Some(&harness.admin_token),
            Some(&harness.project_id),
            json!({}),
        ),
    )
    .await;
    let issue = issues
        .as_array()
        .unwrap()
        .iter()
        .find(|issue| issue["title"] == "Project clarification: Primary")
        .expect("clarification issue");
    assert_eq!(issue["kind"], "question");
    assert_eq!(issue["status"], "open");

    let links = body_json(
        &harness.router,
        json_request(
            "GET",
            &format!("/api/v1/tasks/{}/links", child["id"].as_str().unwrap()),
            Some(&harness.admin_token),
            Some(&harness.project_id),
            json!({}),
        ),
    )
    .await;
    assert!(links.as_array().unwrap().iter().any(|link| {
        link["kind"] == "issue"
            && link["relation"] == "clarifies"
            && link["target_id"] == issue["id"]
    }));
}

#[tokio::test]
async fn project_creation_rejects_an_unknown_root_workflow() {
    let harness = harness().await;
    let (status, _, body) = send(
        &harness.router,
        json_request(
            "POST",
            "/api/v1/projects",
            Some(&harness.admin_token),
            None,
            json!({ "git_repository": "git@example.com:test/repo.git", "name": "Payments", "root_workflow_id": "missing" }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["error"]["code"], "workflow_not_found");
}

#[tokio::test]
async fn project_creator_can_revoke_a_human_identity() {
    let harness = harness().await;
    let project = body_json(
        &harness.router,
        json_request(
            "PUT",
            &format!(
                "/api/v1/projects/{}/identities/acceptor",
                harness.project_id
            ),
            Some(&harness.admin_token),
            None,
            json!({ "enabled": false }),
        ),
    )
    .await;
    let creator = project["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|member| member["account_id"] == harness.admin_id.to_string())
        .unwrap();
    assert_eq!(creator["revoked_identities"], json!(["acceptor"]));
}

#[tokio::test]
async fn task_work_acceptance_flow_advances_the_parent() {
    let harness = harness().await;
    let project_id: Uuid = harness.project_id.parse().unwrap();
    let list = body_json(
        &harness.router,
        json_request(
            "GET",
            "/api/v1/tasks",
            Some(&harness.admin_token),
            Some(&harness.project_id),
            json!({}),
        ),
    )
    .await;
    let child_id: Uuid = list
        .as_array()
        .unwrap()
        .iter()
        .find(|task| task["workflow"] == "goal_clarification")
        .and_then(|task| task["id"].as_str())
        .unwrap()
        .parse()
        .unwrap();
    let input_uri = format!("/api/v1/tasks/{child_id}/operations");

    // No actor is bound yet, so the public API rejects the operation.
    let (status, _, _) = send(
        &harness.router,
        json_request(
            "POST",
            &input_uri,
            Some(&harness.admin_token),
            Some(&harness.project_id),
            json!({ "operation": "clarification:started", "idempotency_key": "early" }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    harness
        .tasks
        .bind_actor(
            project_id,
            child_id,
            foundry_domain::RoleKey::new("clarifier"),
            harness.admin_id,
            harness.admin_id,
        )
        .await
        .unwrap();
    harness
        .tasks
        .bind_actor(
            project_id,
            child_id,
            foundry_domain::RoleKey::new("writer"),
            harness.admin_id,
            harness.admin_id,
        )
        .await
        .unwrap();
    harness
        .tasks
        .bind_actor(
            project_id,
            child_id,
            foundry_domain::RoleKey::new("style_reviewer"),
            harness.admin_id,
            harness.admin_id,
        )
        .await
        .unwrap();
    harness
        .tasks
        .bind_actor(
            project_id,
            child_id,
            foundry_domain::RoleKey::new("content_reviewer"),
            harness.admin_id,
            harness.admin_id,
        )
        .await
        .unwrap();
    harness
        .tasks
        .bind_actor(
            project_id,
            child_id,
            foundry_domain::RoleKey::new("acceptor"),
            harness.admin_id,
            harness.admin_id,
        )
        .await
        .unwrap();

    let allowed = body_json(
        &harness.router,
        json_request(
            "GET",
            &format!("/api/v1/tasks/{child_id}/allowed-operations"),
            Some(&harness.admin_token),
            Some(&harness.project_id),
            json!({}),
        ),
    )
    .await;
    let allowed_names: Vec<&str> = allowed
        .as_array()
        .unwrap()
        .iter()
        .map(|operation| operation["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        allowed_names,
        vec!["clarification:started", "clarification:completed"]
    );

    let task_detail = body_json(
        &harness.router,
        json_request(
            "GET",
            &format!("/api/v1/tasks/{child_id}"),
            Some(&harness.admin_token),
            Some(&harness.project_id),
            json!({}),
        ),
    )
    .await;
    let detail_names: Vec<&str> = task_detail["allowed_operations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|operation| operation["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        detail_names,
        vec!["clarification:started", "clarification:completed"]
    );

    for (index, operation) in [
        "clarification:started",
        "clarification:completed",
        "writing:started",
        "writing:completed",
        "style_review:approved",
        "content_review:approved",
    ]
    .iter()
    .enumerate()
    {
        let (status, _, body) = send(
            &harness.router,
            json_request(
                "POST",
                &input_uri,
                Some(&harness.admin_token),
                Some(&harness.project_id),
                json!({ "operation": operation, "idempotency_key": format!("{child_id}:{index}:{operation}") }),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{operation}: {body}");
    }

    // A arche submission cannot be approved without a merge request.
    let (status, _, _) = send(
        &harness.router,
        json_request(
            "POST",
            &input_uri,
            Some(&harness.admin_token),
            Some(&harness.project_id),
            json!({ "operation": "human_review:merge", "idempotency_key": "no-mr" }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let merge_request = body_json(
        &harness.router,
        json_request(
            "POST",
            &format!("/api/v1/tasks/{child_id}/merge-requests"),
            Some(&harness.admin_token),
            Some(&harness.project_id),
            json!({
                "title": "Project document: Primary",
                "description": "Project document ready for merge",
                "source_branch": "feature",
                "target_branch": "main"
            }),
        ),
    )
    .await;
    let merge_request_id = merge_request["merge_request"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let (status, _, body) = send(
        &harness.router,
        json_request(
            "POST",
            &format!(
                "/api/v1/projects/{}/merge-requests/{merge_request_id}/approve",
                harness.project_id
            ),
            Some(&harness.admin_token),
            None,
            json!({}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let detail = body_json(
        &harness.router,
        json_request(
            "GET",
            &format!("/api/v1/tasks/{child_id}"),
            Some(&harness.admin_token),
            Some(&harness.project_id),
            json!({}),
        ),
    )
    .await;
    assert_eq!(detail["state"], "completed");
    assert_eq!(detail["result"], "approved");
    assert_eq!(detail["dispatch_state"], "closed");
    assert_eq!(detail["allowed_operations"], json!([]));
    let actors = detail["actors"].as_array().unwrap();
    assert_eq!(actors.len(), 5);
    assert!(actors.iter().all(|actor| actor["active"] == false));

    let issues = body_json(
        &harness.router,
        json_request(
            "GET",
            "/api/v1/issues",
            Some(&harness.admin_token),
            Some(&harness.project_id),
            json!({}),
        ),
    )
    .await;
    let issue = issues
        .as_array()
        .unwrap()
        .iter()
        .find(|issue| {
            issue["title"]
                .as_str()
                .is_some_and(|title| title.starts_with("需求设计"))
        })
        .expect("requirements analysis issue");
    assert_eq!(issue["status"], "pooled");
    assert_eq!(issue["pool"], "requirements");

    let history = body_json(
        &harness.router,
        json_request(
            "GET",
            &format!("/api/v1/tasks/{child_id}/history"),
            Some(&harness.admin_token),
            Some(&harness.project_id),
            json!({}),
        ),
    )
    .await;
    let history = history.as_array().unwrap();
    assert_eq!(history[0]["kind"], "task_completed");
    assert!(
        history
            .iter()
            .any(|operation| operation["kind"] == "operation_received")
    );
    assert!(
        history
            .iter()
            .any(|operation| operation["kind"] == "actor_bound")
    );

    // The parent consumes ChildStateChanged, advances its stage and creates the
    // next lifecycle Task.
    harness.dispatcher.process_pending(100).await.unwrap();
    harness.dispatcher.process_pending(100).await.unwrap();

    let root = body_json(
        &harness.router,
        json_request(
            "GET",
            "/api/v1/tasks",
            Some(&harness.admin_token),
            Some(&harness.project_id),
            json!({}),
        ),
    )
    .await;
    let root = root.as_array().unwrap();
    let root = root
        .iter()
        .find(|task| task["parent_id"].is_null())
        .unwrap();
    assert_eq!(root["stage"], "requirements_analysis");

    let ready = body_json(
        &harness.router,
        json_request(
            "GET",
            "/api/v1/tasks?dispatch_state=ready",
            Some(&harness.admin_token),
            Some(&harness.project_id),
            json!({}),
        ),
    )
    .await;
    let ready = ready.as_array().unwrap();
    assert_eq!(ready.len(), 1);
    assert_eq!(ready[0]["workflow"], "requirements_analysis");
    assert_eq!(ready[0]["stage"], "work");

    // Comments are independent of the workflow and remain writable after
    // completion.
    let comment = body_json(
        &harness.router,
        json_request(
            "POST",
            &format!("/api/v1/tasks/{child_id}/comments"),
            Some(&harness.admin_token),
            Some(&harness.project_id),
            json!({ "body": "goals confirmed" }),
        ),
    )
    .await;
    assert_eq!(comment["comments"].as_array().unwrap().len(), 1);
    let comments = body_json(
        &harness.router,
        json_request(
            "GET",
            &format!("/api/v1/tasks/{child_id}/comments"),
            Some(&harness.admin_token),
            Some(&harness.project_id),
            json!({}),
        ),
    )
    .await;
    assert_eq!(comments[0]["body"], "goals confirmed");
}

#[tokio::test]
async fn workflow_definitions_are_writable_only_by_their_owner() {
    let harness = harness().await;
    let author_id = create_account(&harness, "author", "human").await;
    create_account(&harness, "stranger", "human").await;
    create_account(&harness, "automation", "agent").await;
    let author = login(&harness.router, "author", "author-password").await;
    let stranger = login(&harness.router, "stranger", "stranger-password").await;
    let agent = login(&harness.router, "automation", "automation-password").await;

    // Platform definitions are readable by every human but writable only by
    // administrators.
    let platform = body_json(
        &harness.router,
        json_request("GET", "/api/v1/workflows", Some(&author), None, json!({})),
    )
    .await;
    let platform = platform.as_array().unwrap();
    assert_eq!(platform.len(), 41);
    assert!(
        platform
            .iter()
            .all(|item| item["owner"]["kind"] == "platform")
    );
    assert!(platform.iter().all(|item| item["editable"] == false));

    let (status, _, body) = send(
        &harness.router,
        json_request(
            "POST",
            "/api/v1/workflows/iteration/draft",
            Some(&author),
            None,
            json!({}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(error_body(&body)["code"], "workflow_forbidden");

    let (status, _, _) = send(
        &harness.router,
        json_request(
            "POST",
            "/api/v1/workflows",
            Some(&author),
            None,
            json!({ "title": "Global", "scope": "platform" }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Agents never author definitions.
    let (status, _, body) = send(
        &harness.router,
        json_request(
            "POST",
            "/api/v1/workflows",
            Some(&agent),
            None,
            json!({ "title": "Agent flow" }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(error_body(&body)["code"], "workflow_forbidden");

    // Copying a platform version creates an account-owned workflow.
    let created = body_json(
        &harness.router,
        json_request(
            "POST",
            "/api/v1/workflows",
            Some(&author),
            None,
            json!({
                "title": "Custom iteration",
                "copy_from": { "workflow_id": "iteration", "version": 1 },
            }),
        ),
    )
    .await;
    let id = created["definition"]["id"].as_str().unwrap().to_string();
    assert!(id.starts_with("wf_"));
    assert_eq!(created["definition"]["owner"]["kind"], "account");
    assert_eq!(created["definition"]["owner"]["account_id"], author_id);
    assert!(created["definition"]["latest_version"].is_null());
    assert_eq!(created["definition"]["draft_revision"], 1);
    assert_eq!(created["definition"]["editable"], true);
    assert_eq!(created["draft"]["revision"], 1);
    assert_eq!(
        created["draft"]["body"]["stages"].as_array().unwrap().len(),
        3
    );

    // Another account cannot see it at all.
    let (status, _, body) = send(
        &harness.router,
        json_request(
            "GET",
            &format!("/api/v1/workflows/{id}"),
            Some(&stranger),
            None,
            json!({}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(error_body(&body)["code"], "workflow_not_found");

    let (status, _, _) = send(
        &harness.router,
        json_request(
            "POST",
            &format!("/api/v1/workflows/{id}/draft"),
            Some(&stranger),
            None,
            json!({}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // An administrator sees the definition and its draft, but cannot edit it.
    let admin_view = body_json(
        &harness.router,
        json_request(
            "GET",
            &format!("/api/v1/workflows/{id}"),
            Some(&harness.admin_token),
            None,
            json!({}),
        ),
    )
    .await;
    assert_eq!(admin_view["editable"], false);
    // Administrators may read a private draft even though they cannot write it.
    assert_eq!(admin_view["draft_revision"], 1);

    let admin_draft = body_json(
        &harness.router,
        json_request(
            "GET",
            &format!("/api/v1/workflows/{id}/draft"),
            Some(&harness.admin_token),
            None,
            json!({}),
        ),
    )
    .await;
    assert_eq!(admin_draft["revision"], 1);

    let (status, _, body) = send(
        &harness.router,
        json_request(
            "PATCH",
            &format!("/api/v1/workflows/{id}"),
            Some(&harness.admin_token),
            None,
            json!({ "title": "Hijacked" }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(error_body(&body)["code"], "workflow_forbidden");

    // The owner edits the shared definition.
    let renamed = body_json(
        &harness.router,
        json_request(
            "PATCH",
            &format!("/api/v1/workflows/{id}"),
            Some(&author),
            None,
            json!({ "title": "Custom iteration v2" }),
        ),
    )
    .await;
    assert_eq!(renamed["title"], "Custom iteration v2");

    let own = body_json(
        &harness.router,
        json_request("GET", "/api/v1/workflows", Some(&author), None, json!({})),
    )
    .await;
    assert_eq!(own.as_array().unwrap().len(), 42);
}

#[tokio::test]
async fn draft_saves_are_idempotent_and_publish_pins_a_version() {
    let harness = harness().await;
    create_account(&harness, "author", "human").await;
    let author = login(&harness.router, "author", "author-password").await;
    let id = copy_platform_workflow(&harness.router, &author, "Authored").await;
    let draft_uri = format!("/api/v1/workflows/{id}/draft");

    let client_save_id = Uuid::now_v7();
    let save = |revision: Option<&str>, client_save_id: Uuid| {
        workflow_request(
            "PUT",
            &draft_uri,
            &author,
            revision,
            json!({ "body": simple_body(), "client_save_id": client_save_id }),
        )
    };

    let saved = body_json(&harness.router, save(Some("1"), client_save_id)).await;
    assert_eq!(saved["revision"], 2);

    // Retrying the same save id is a no-op even with the old revision.
    let retried = body_json(&harness.router, save(Some("1"), client_save_id)).await;
    assert_eq!(retried["revision"], 2);

    let (status, _, body) = send(&harness.router, save(Some("1"), Uuid::now_v7())).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let error = error_body(&body);
    assert_eq!(error["code"], "draft_conflict");
    assert_eq!(error["current_revision"], 2);

    let (status, _, body) = send(&harness.router, save(None, Uuid::now_v7())).await;
    assert_eq!(status, StatusCode::PRECONDITION_REQUIRED);
    assert_eq!(error_body(&body)["code"], "precondition_required");

    let malformed = Request::builder()
        .method("PUT")
        .uri(&draft_uri)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::AUTHORIZATION, format!("Bearer {author}"))
        .header(header::IF_MATCH, "1")
        .body(Body::from(
            json!({ "body": simple_body(), "client_save_id": Uuid::now_v7() }).to_string(),
        ))
        .unwrap();
    let (status, _, body) = send(&harness.router, malformed).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error_body(&body)["code"], "invalid_if_match");

    let draft = body_json(
        &harness.router,
        json_request("GET", &draft_uri, Some(&author), None, json!({})),
    )
    .await;
    assert_eq!(draft["revision"], 2);
    assert_eq!(draft["body"]["stages"][0]["name"], "work");

    let layout = json!({ "positions": { "work": { "x": 12.0, "y": 34.0 } } });
    let layout_uri = format!("/api/v1/workflows/{id}/layout");
    let saved_layout = body_json(
        &harness.router,
        workflow_request("PUT", &layout_uri, &author, None, layout.clone()),
    )
    .await;
    assert_eq!(saved_layout, layout);
    let loaded_layout = body_json(
        &harness.router,
        json_request("GET", &layout_uri, Some(&author), None, json!({})),
    )
    .await;
    assert_eq!(loaded_layout, layout);

    let published = body_json(
        &harness.router,
        workflow_request(
            "POST",
            &format!("/api/v1/workflows/{id}/publish"),
            &author,
            Some("2"),
            json!({}),
        ),
    )
    .await;
    assert_eq!(published["version"], 1);
    assert_eq!(published["revision"], 3);
    assert_eq!(published["warnings"], json!([]));

    let (status, _, body) = send(
        &harness.router,
        workflow_request(
            "POST",
            &format!("/api/v1/workflows/{id}/publish"),
            &author,
            Some("2"),
            json!({}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let error = error_body(&body);
    assert_eq!(error["code"], "draft_conflict");
    assert_eq!(error["current_revision"], 3);

    let (status, _, body) = send(
        &harness.router,
        workflow_request(
            "POST",
            &format!("/api/v1/workflows/{id}/publish"),
            &author,
            None,
            json!({}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::PRECONDITION_REQUIRED);
    assert_eq!(error_body(&body)["code"], "precondition_required");

    let versions = body_json(
        &harness.router,
        json_request(
            "GET",
            &format!("/api/v1/workflows/{id}/versions"),
            Some(&author),
            None,
            json!({}),
        ),
    )
    .await;
    let versions = versions.as_array().unwrap();
    assert_eq!(versions.len(), 1);
    assert_eq!(versions[0]["version"], 1);
    assert_eq!(versions[0]["published_by_display_name"], "author");

    let version = body_json(
        &harness.router,
        json_request(
            "GET",
            &format!("/api/v1/workflows/{id}/versions/1"),
            Some(&author),
            None,
            json!({}),
        ),
    )
    .await;
    assert_eq!(version["body"]["stages"][0]["name"], "work");

    let definition = body_json(
        &harness.router,
        json_request(
            "GET",
            &format!("/api/v1/workflows/{id}"),
            Some(&author),
            None,
            json!({}),
        ),
    )
    .await;
    assert_eq!(definition["latest_version"], 1);
    assert_eq!(definition["draft_revision"], 3);
}

#[tokio::test]
async fn publish_accepts_platform_references_and_rejects_other_accounts() {
    let harness = harness().await;
    create_account(&harness, "alice", "human").await;
    create_account(&harness, "bob", "human").await;
    let alice = login(&harness.router, "alice", "alice-password").await;
    let bob = login(&harness.router, "bob", "bob-password").await;

    let alice_flow = copy_platform_workflow(&harness.router, &alice, "Alice flow").await;
    let published = body_json(
        &harness.router,
        workflow_request(
            "POST",
            &format!("/api/v1/workflows/{alice_flow}/publish"),
            &alice,
            Some("1"),
            json!({}),
        ),
    )
    .await;
    assert_eq!(published["version"], 1);

    let bob_flow = copy_platform_workflow(&harness.router, &bob, "Bob flow").await;
    let validate_uri = format!("/api/v1/workflows/{bob_flow}/validate");

    let validation = body_json(
        &harness.router,
        json_request(
            "POST",
            &validate_uri,
            Some(&bob),
            None,
            json!({ "body": child_body(&alice_flow) }),
        ),
    )
    .await;
    assert!(
        validation["errors"]
            .as_array()
            .unwrap()
            .iter()
            .any(|issue| issue["code"] == "unknown_workflow")
    );

    let validation = body_json(
        &harness.router,
        json_request(
            "POST",
            &validate_uri,
            Some(&bob),
            None,
            json!({ "body": child_body("iteration") }),
        ),
    )
    .await;
    assert_eq!(validation["errors"], json!([]));

    // Saving is allowed; publishing enforces the owner scope.
    let draft_uri = format!("/api/v1/workflows/{bob_flow}/draft");
    let saved = body_json(
        &harness.router,
        workflow_request(
            "PUT",
            &draft_uri,
            &bob,
            Some("1"),
            json!({ "body": child_body(&alice_flow), "client_save_id": Uuid::now_v7() }),
        ),
    )
    .await;
    assert_eq!(saved["revision"], 2);

    let (status, _, body) = send(
        &harness.router,
        workflow_request(
            "POST",
            &format!("/api/v1/workflows/{bob_flow}/publish"),
            &bob,
            Some("2"),
            json!({}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let error = error_body(&body);
    assert_eq!(error["code"], "workflow_invalid");
    assert!(
        error["errors"]
            .as_array()
            .unwrap()
            .iter()
            .any(|issue| issue["code"] == "unknown_workflow")
    );

    let saved = body_json(
        &harness.router,
        workflow_request(
            "PUT",
            &draft_uri,
            &bob,
            Some("2"),
            json!({ "body": child_body("iteration"), "client_save_id": Uuid::now_v7() }),
        ),
    )
    .await;
    assert_eq!(saved["revision"], 3);
    let published = body_json(
        &harness.router,
        workflow_request(
            "POST",
            &format!("/api/v1/workflows/{bob_flow}/publish"),
            &bob,
            Some("3"),
            json!({}),
        ),
    )
    .await;
    assert_eq!(published["version"], 1);
}

#[tokio::test]
async fn administrators_publish_platform_workflows_for_everyone() {
    let harness = harness().await;
    create_account(&harness, "author", "human").await;
    let author = login(&harness.router, "author", "author-password").await;

    let created = body_json(
        &harness.router,
        json_request(
            "POST",
            "/api/v1/workflows",
            Some(&harness.admin_token),
            None,
            json!({
                "title": "Platform iteration",
                "scope": "platform",
                "copy_from": { "workflow_id": "iteration", "version": 1 },
            }),
        ),
    )
    .await;
    let id = created["definition"]["id"].as_str().unwrap().to_string();
    assert_eq!(created["definition"]["owner"]["kind"], "platform");
    assert_eq!(created["definition"]["editable"], true);

    let published = body_json(
        &harness.router,
        workflow_request(
            "POST",
            &format!("/api/v1/workflows/{id}/publish"),
            &harness.admin_token,
            Some("1"),
            json!({}),
        ),
    )
    .await;
    assert_eq!(published["version"], 1);

    let visible = body_json(
        &harness.router,
        json_request(
            "GET",
            &format!("/api/v1/workflows/{id}"),
            Some(&author),
            None,
            json!({}),
        ),
    )
    .await;
    assert_eq!(visible["editable"], false);
    assert!(visible["draft_revision"].is_null());

    let (status, _, body) = send(
        &harness.router,
        json_request(
            "POST",
            &format!("/api/v1/workflows/{id}/draft"),
            Some(&author),
            None,
            json!({}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(error_body(&body)["code"], "workflow_forbidden");
}

#[tokio::test]
async fn project_creation_requires_a_published_root_workflow() {
    let harness = harness().await;
    let created = body_json(
        &harness.router,
        json_request(
            "POST",
            "/api/v1/workflows",
            Some(&harness.admin_token),
            None,
            json!({ "title": "Account flow", "scope": "account" }),
        ),
    )
    .await;
    let id = created["definition"]["id"].as_str().unwrap();

    let (status, _, body) = send(
        &harness.router,
        json_request(
            "POST",
            "/api/v1/projects",
            Some(&harness.admin_token),
            None,
            json!({ "git_repository": "git@example.com:test/repo.git", "name": "Blocked", "root_workflow_id": id }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(error_body(&body)["code"], "workflow_unpublished");

    let projects = body_json(
        &harness.router,
        json_request(
            "GET",
            "/api/v1/projects",
            Some(&harness.admin_token),
            None,
            json!({}),
        ),
    )
    .await;
    assert_eq!(
        projects.as_array().unwrap().len(),
        1,
        "no project is created"
    );
}

#[tokio::test]
async fn a_published_account_workflow_can_root_a_project() {
    let harness = harness().await;
    let created = body_json(
        &harness.router,
        json_request(
            "POST",
            "/api/v1/workflows",
            Some(&harness.admin_token),
            None,
            json!({ "title": "Account flow", "scope": "account" }),
        ),
    )
    .await;
    let id = created["definition"]["id"].as_str().unwrap();
    let draft_uri = format!("/api/v1/workflows/{id}/draft");

    body_json(
        &harness.router,
        workflow_request(
            "PUT",
            &draft_uri,
            &harness.admin_token,
            Some("1"),
            json!({ "body": simple_body(), "client_save_id": Uuid::now_v7() }),
        ),
    )
    .await;
    let patch = |revision: &str, uri: &str| {
        workflow_request("POST", uri, &harness.admin_token, Some(revision), json!({}))
    };
    body_json(
        &harness.router,
        patch("2", &format!("/api/v1/workflows/{id}/publish")),
    )
    .await;
    let published = body_json(
        &harness.router,
        patch("3", &format!("/api/v1/workflows/{id}/publish")),
    )
    .await;
    assert_eq!(published["version"], 2);

    let project = body_json(
        &harness.router,
        json_request(
            "POST",
            "/api/v1/projects",
            Some(&harness.admin_token),
            None,
            json!({ "git_repository": "git@example.com:test/repo.git", "name": "Account project", "root_workflow_id": id }),
        ),
    )
    .await;
    assert!(project["root_task_id"].is_string());

    let tasks = body_json(
        &harness.router,
        json_request(
            "GET",
            "/api/v1/tasks",
            Some(&harness.admin_token),
            Some(project["id"].as_str().unwrap()),
            json!({}),
        ),
    )
    .await;
    let root = tasks
        .as_array()
        .unwrap()
        .iter()
        .find(|task| task["parent_id"].is_null())
        .expect("root task");
    assert_eq!(root["workflow"], id);
    assert_eq!(root["workflow_version"], 2);
}

/// The editor's lifecycle at the API level: create, edit, save, conflict,
/// publish and finally root a project with the published account workflow.
#[tokio::test]
async fn an_account_workflow_goes_from_creation_to_a_project_root() {
    let harness = harness().await;
    create_account(&harness, "flow_owner", "human").await;
    let token = login(&harness.router, "flow_owner", "flow_owner-password").await;

    let created = body_json(
        &harness.router,
        json_request(
            "POST",
            "/api/v1/workflows",
            Some(&token),
            None,
            json!({ "title": "Lifecycle", "scope": "account" }),
        ),
    )
    .await;
    let id = created["definition"]["id"].as_str().unwrap().to_string();
    assert_eq!(created["draft"]["revision"], 1);
    assert_eq!(created["draft"]["body"]["stages"], json!([]));

    let draft_uri = format!("/api/v1/workflows/{id}/draft");
    let can_edit = |revision: &str| {
        workflow_request(
            "PUT",
            &draft_uri,
            &token,
            Some(revision),
            json!({ "body": simple_body(), "client_save_id": Uuid::now_v7() }),
        )
    };
    let saved = body_json(&harness.router, can_edit("1")).await;
    assert_eq!(saved["revision"], 2);

    let (status, _, body) = send(&harness.router, can_edit("1")).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(error_body(&body)["code"], "draft_conflict");
    assert_eq!(error_body(&body)["current_revision"], 2);

    let published = body_json(
        &harness.router,
        workflow_request(
            "POST",
            &format!("/api/v1/workflows/{id}/publish"),
            &token,
            Some("2"),
            json!({}),
        ),
    )
    .await;
    assert_eq!(published["version"], 1);
    assert_eq!(published["revision"], 3);

    let project = body_json(
        &harness.router,
        json_request(
            "POST",
            "/api/v1/projects",
            Some(&token),
            None,
            json!({ "git_repository": "git@example.com:test/repo.git", "name": "Lifecycle project", "root_workflow_id": id }),
        ),
    )
    .await;
    let project_id = project["id"].as_str().unwrap();
    let root_task_id = project["root_task_id"].as_str().unwrap();

    let tasks = body_json(
        &harness.router,
        json_request(
            "GET",
            "/api/v1/tasks",
            Some(&token),
            Some(project_id),
            json!({}),
        ),
    )
    .await;
    let root = tasks
        .as_array()
        .unwrap()
        .iter()
        .find(|task| task["id"] == root_task_id)
        .expect("root task");
    assert_eq!(root["workflow"], id);
    assert_eq!(root["workflow_version"], 1);
}

#[tokio::test]
async fn task_links_round_trip_over_http() {
    let harness = harness().await;
    let tasks = body_json(
        &harness.router,
        json_request(
            "GET",
            "/api/v1/tasks",
            Some(&harness.admin_token),
            Some(&harness.project_id),
            json!({}),
        ),
    )
    .await;
    let task_id = tasks[0]["id"].as_str().unwrap().to_string();
    let base = format!("/api/v1/tasks/{task_id}/links");

    let created = body_json(
        &harness.router,
        workflow_request(
            "POST",
            &base,
            &harness.admin_token,
            None,
            json!({
                "kind": "url",
                "url": "https://example.com/refund-spec",
                "title": "退款规范",
                "relation": "references"
            }),
        ),
    )
    .await;
    assert_eq!(created["kind"], "url");
    assert_eq!(created["title"], "退款规范");
    let link_id = created["id"].as_str().unwrap().to_string();

    let list = body_json(
        &harness.router,
        json_request("GET", &base, Some(&harness.admin_token), None, json!({})),
    )
    .await;
    assert_eq!(list.as_array().unwrap().len(), 1);

    let duplicate = send(
        &harness.router,
        workflow_request(
            "POST",
            &base,
            &harness.admin_token,
            None,
            json!({
                "kind": "url",
                "url": "https://example.com/refund-spec",
                "title": "退款规范",
                "relation": "references"
            }),
        ),
    )
    .await;
    assert_eq!(duplicate.0, StatusCode::CONFLICT);

    let removed = send(
        &harness.router,
        workflow_request(
            "DELETE",
            &format!("{base}/{link_id}"),
            &harness.admin_token,
            None,
            json!({}),
        ),
    )
    .await;
    assert_eq!(removed.0, StatusCode::NO_CONTENT);

    let list = body_json(
        &harness.router,
        json_request("GET", &base, Some(&harness.admin_token), None, json!({})),
    )
    .await;
    assert!(list.as_array().unwrap().is_empty());
}

#[tokio::test]
async fn merge_request_approval_and_merge_use_the_review_task() {
    let harness = harness().await;
    let reviewer_id = create_account(&harness, "reviewer", "human").await;
    let _ = reviewer_id;
    body_json(
        &harness.router,
        json_request(
            "POST",
            &format!("/api/v1/projects/{}/members", harness.project_id),
            Some(&harness.admin_token),
            None,
            json!({ "handle": "reviewer", "role": "maintainer" }),
        ),
    )
    .await;

    let created = body_json(
        &harness.router,
        json_request(
            "POST",
            &format!("/api/v1/projects/{}/merge-requests", harness.project_id),
            Some(&harness.admin_token),
            None,
            json!({
                "title": "Land feature",
                "description": "Arche merge",
                "source_branch": "feature",
                "target_branch": "main"
            }),
        ),
    )
    .await;
    assert_eq!(created["status"], "reviewing");
    let merge_request_id = created["merge_request"]["id"].as_str().unwrap().to_string();

    let reviewer_token = login(&harness.router, "reviewer", "reviewer-password").await;
    let (status, _, body) = send(
        &harness.router,
        json_request(
            "POST",
            &format!(
                "/api/v1/projects/{}/merge-requests/{merge_request_id}/approve",
                harness.project_id
            ),
            Some(&reviewer_token),
            None,
            json!({}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let detail = body_json(
        &harness.router,
        json_request(
            "GET",
            &format!(
                "/api/v1/projects/{}/merge-requests/{merge_request_id}",
                harness.project_id
            ),
            Some(&reviewer_token),
            None,
            json!({}),
        ),
    )
    .await;
    assert_eq!(detail["status"], "approved");
    assert!(
        detail["task"]["allowed_operations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|operation| operation["name"]
                .as_str()
                .is_some_and(|name| name.ends_with(":merge")))
    );

    let merged = body_json(
        &harness.router,
        json_request(
            "POST",
            &format!(
                "/api/v1/projects/{}/merge-requests/{merge_request_id}/merge",
                harness.project_id
            ),
            Some(&reviewer_token),
            None,
            json!({}),
        ),
    )
    .await;
    assert_eq!(merged["status"], "merged");
    assert_eq!(merged["merge_request"]["merge_commit"], MR_SOURCE);
    assert_eq!(merged["task"]["result"], "merged");
}

#[tokio::test]
async fn spawns_children_with_input_and_can_retry_a_failed_task() {
    let harness = harness().await;
    let project = body_json(
        &harness.router,
        json_request(
            "GET",
            &format!("/api/v1/projects/{}", harness.project_id),
            Some(&harness.admin_token),
            None,
            json!({}),
        ),
    )
    .await;
    let root_task_id = project["project"]["root_task_id"]
        .as_str()
        .unwrap()
        .to_string();

    let children = body_json(
        &harness.router,
        json_request(
            "POST",
            &format!("/api/v1/tasks/{root_task_id}/children"),
            Some(&harness.admin_token),
            None,
            json!({
                "sequential": true,
                "tasks": [
                    {
                        "workflow": "code_summary_group",
                        "title": "Group 1",
                        "description": "处理 src/a.rs 的设计总结，目标为集成分支 design-consistency/root。",
                        "input": { "files": ["src/a.rs"], "target_branch": "design-consistency/root" }
                    },
                    {
                        "workflow": "code_summary_group",
                        "title": "Group 2",
                        "description": "处理 src/b.rs 的设计总结，目标为集成分支 design-consistency/root。",
                        "input": { "files": ["src/b.rs"], "target_branch": "design-consistency/root" }
                    }
                ]
            }),
        ),
    )
    .await;
    let children = children.as_array().unwrap();
    assert_eq!(children.len(), 2);
    assert_eq!(children[0]["input"]["files"][0], "src/a.rs");
    assert_eq!(children[0]["parent_id"], root_task_id);
    assert_eq!(children[1]["dependencies"][0]["task_id"], children[0]["id"]);
    let child_id = children[0]["id"].as_str().unwrap().parse::<Uuid>().unwrap();

    // Process creation and bind the test administrator to the summarizer role.
    harness.dispatcher.process(child_id, None).await.unwrap();
    for role in [
        "summarizer",
        "style_reviewer",
        "content_reviewer",
        "merger",
        "conflict_resolver",
    ] {
        harness
            .dispatcher
            .process(
                child_id,
                Some(TaskCommand::BindActor {
                    role: RoleKey::new(role),
                    account_id: harness.admin_id,
                    bound_by: harness.admin_id,
                }),
            )
            .await
            .unwrap();
    }

    let (status, _, body) = send(
        &harness.router,
        json_request(
            "POST",
            &format!("/api/v1/tasks/{child_id}/operations"),
            Some(&harness.admin_token),
            None,
            json!({ "operation": "summary:failed", "idempotency_key": "fail-1" }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let failed = body_json(
        &harness.router,
        json_request(
            "GET",
            &format!("/api/v1/tasks/{child_id}"),
            Some(&harness.admin_token),
            None,
            json!({}),
        ),
    )
    .await;
    assert_eq!(failed["stage"], "failed");

    let (status, _, body) = send(
        &harness.router,
        json_request(
            "POST",
            &format!("/api/v1/tasks/{child_id}/retry"),
            Some(&harness.admin_token),
            None,
            json!({}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let retried = body_json(
        &harness.router,
        json_request(
            "GET",
            &format!("/api/v1/tasks/{child_id}"),
            Some(&harness.admin_token),
            None,
            json!({}),
        ),
    )
    .await;
    assert_eq!(retried["stage"], "summary");
    assert_eq!(retried["state"], "in_progress");
    assert_eq!(retried["input"]["files"][0], "src/a.rs");
}

#[tokio::test]
async fn abandons_a_failed_task() {
    let harness = harness().await;
    let project = body_json(
        &harness.router,
        json_request(
            "GET",
            &format!("/api/v1/projects/{}", harness.project_id),
            Some(&harness.admin_token),
            None,
            json!({}),
        ),
    )
    .await;
    let root_task_id = project["project"]["root_task_id"].as_str().unwrap();
    let children = body_json(
        &harness.router,
        json_request(
            "POST",
            &format!("/api/v1/tasks/{root_task_id}/children"),
            Some(&harness.admin_token),
            None,
            json!({
                "tasks": [{
                    "workflow": "code_summary_group",
                    "title": "Group",
                    "description": "处理 src/a.rs 的设计总结。",
                    "input": { "files": ["src/a.rs"] }
                }]
            }),
        ),
    )
    .await;
    let child_id = children[0]["id"].as_str().unwrap().parse::<Uuid>().unwrap();
    harness.dispatcher.process(child_id, None).await.unwrap();
    for role in [
        "summarizer",
        "style_reviewer",
        "content_reviewer",
        "merger",
        "conflict_resolver",
    ] {
        harness
            .dispatcher
            .process(
                child_id,
                Some(TaskCommand::BindActor {
                    role: RoleKey::new(role),
                    account_id: harness.admin_id,
                    bound_by: harness.admin_id,
                }),
            )
            .await
            .unwrap();
    }
    let (status, _, body) = send(
        &harness.router,
        json_request(
            "POST",
            &format!("/api/v1/tasks/{child_id}/operations"),
            Some(&harness.admin_token),
            None,
            json!({ "operation": "summary:failed", "idempotency_key": "fail-abandon" }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (status, _, body) = send(
        &harness.router,
        json_request(
            "POST",
            &format!("/api/v1/tasks/{child_id}/abandon"),
            Some(&harness.admin_token),
            None,
            json!({}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let abandoned = body_json(
        &harness.router,
        json_request(
            "GET",
            &format!("/api/v1/tasks/{child_id}"),
            Some(&harness.admin_token),
            None,
            json!({}),
        ),
    )
    .await;
    assert_eq!(abandoned["state"], "completed");
    assert_eq!(abandoned["result"], "abandoned");
    assert_eq!(abandoned["dispatch_state"], "closed");
    let _ = TaskState::Completed;
}

#[tokio::test]
async fn technical_design_consistency_can_be_a_project_root_workflow() {
    let harness = harness().await;
    let project = body_json(
        &harness.router,
        json_request(
            "POST",
            "/api/v1/projects",
            Some(&harness.admin_token),
            None,
            json!({
                "name": "Consistency",
                "description": null,
                "git_repository": "git@example.com:test/consistency.git",
                "root_workflow_id": "design_consistency_maintenance"
            }),
        ),
    )
    .await;
    assert!(project["root_task_id"].is_string());
    let project_id = project["id"].as_str().unwrap();
    let detail = body_json(
        &harness.router,
        json_request(
            "GET",
            &format!("/api/v1/projects/{project_id}"),
            Some(&harness.admin_token),
            None,
            json!({}),
        ),
    )
    .await;
    let root_task_id = detail["project"]["root_task_id"].as_str().unwrap();
    let task = body_json(
        &harness.router,
        json_request(
            "GET",
            &format!("/api/v1/tasks/{root_task_id}"),
            Some(&harness.admin_token),
            None,
            json!({}),
        ),
    )
    .await;
    assert_eq!(task["workflow"], "design_consistency_maintenance");
    assert_eq!(task["stage"], "dispatch");
    let root_task_id = root_task_id.to_string();
    let (status, _, body) = send(
        &harness.router,
        json_request(
            "POST",
            &format!("/api/v1/tasks/{root_task_id}/actors"),
            Some(&harness.admin_token),
            None,
            json!({ "role": "acceptor", "account_id": harness.admin_id }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let task = body_json(
        &harness.router,
        json_request(
            "GET",
            &format!("/api/v1/tasks/{root_task_id}"),
            Some(&harness.admin_token),
            None,
            json!({}),
        ),
    )
    .await;
    assert!(
        task["actors"].as_array().unwrap().iter().any(|actor| {
            actor["role_key"] == "acceptor" && actor["account_id"] == harness.admin_id.to_string()
        }),
        "{task}"
    );
}

#[tokio::test]
async fn human_task_roles_reject_agent_accounts() {
    let harness = harness().await;
    let project = body_json(
        &harness.router,
        json_request(
            "POST",
            "/api/v1/projects",
            Some(&harness.admin_token),
            None,
            json!({
                "name": "Agent binding",
                "description": null,
                "git_repository": "git@example.com:test/agent-binding.git",
                "root_workflow_id": "design_consistency_maintenance"
            }),
        ),
    )
    .await;
    let project_id = project["id"].as_str().unwrap().parse::<Uuid>().unwrap();
    let root_task_id = project["root_task_id"].as_str().unwrap();

    let agent = Account::new(
        "agent-test",
        "Agent Test",
        AccountKind::Agent,
        AccountRole::Member,
        None,
        None,
    )
    .unwrap();
    AccountRepository::insert(harness.store.as_ref(), &agent)
        .await
        .unwrap();
    let mut stored = ProjectRepository::get(harness.store.as_ref(), project_id)
        .await
        .unwrap()
        .unwrap();
    let version = stored.version;
    stored.add_member(agent.id, ProjectRole::Member).unwrap();
    ProjectRepository::save(harness.store.as_ref(), &stored, version)
        .await
        .unwrap();

    let (status, _, body) = send(
        &harness.router,
        json_request(
            "POST",
            &format!("/api/v1/tasks/{root_task_id}/actors"),
            Some(&harness.admin_token),
            None,
            json!({ "role": "acceptor", "account_id": agent.id }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(body.contains("active human project member"), "{body}");
}

#[tokio::test]
async fn project_quality_starts_at_l1_and_reports_changes() {
    let harness = harness().await;
    let uri = format!("/api/v1/projects/{}/quality", harness.project_id);
    let quality = body_json(
        &harness.router,
        json_request("GET", &uri, Some(&harness.admin_token), None, json!({})),
    )
    .await;
    assert_eq!(quality["quality"]["requirement"], 0, "{quality}");
    assert_eq!(quality["quality"]["interaction"], 0, "{quality}");
    assert_eq!(quality["quality"]["visual"], 0, "{quality}");
    assert_eq!(quality["quality"]["architecture"], 0, "{quality}");
    assert_eq!(quality["quality"]["detail"], 0, "{quality}");
    assert_eq!(quality["quality"]["code"], 0, "{quality}");
    assert_eq!(quality["quality"]["product"], 0, "{quality}");

    let project_id = harness.project_id.parse().unwrap();
    harness
        .store
        .raise_project_quality(
            project_id,
            QualityStage::Requirement,
            2,
            "review_l3",
            None,
            "reviewer 1..3 passed",
        )
        .await
        .unwrap();

    let uri = format!(
        "/api/v1/projects/{}/quality?include_changes=true",
        harness.project_id
    );
    let quality = body_json(
        &harness.router,
        json_request("GET", &uri, Some(&harness.admin_token), None, json!({})),
    )
    .await;
    assert_eq!(quality["quality"]["requirement"], 2, "{quality}");
    assert_eq!(quality["changes"][0]["stage"], "requirement", "{quality}");
    assert_eq!(quality["changes"][0]["old_level"], 0, "{quality}");
    assert_eq!(quality["changes"][0]["new_level"], 2, "{quality}");
}

#[tokio::test]
async fn project_page_allows_managers_to_adjust_quality() {
    let harness = harness().await;

    let request = Request::builder()
        .method("POST")
        .uri("/login")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from("handle=admin&password=admin-password&next=%2F"))
        .unwrap();
    let (status, headers, _) = send(&harness.router, request).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let cookie = headers
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();

    let request = Request::builder()
        .method("POST")
        .uri(format!("/projects/{}/quality", harness.project_id))
        .header(header::COOKIE, &cookie)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from("stage=code&level=3&evidence=manual"))
        .unwrap();
    let (status, headers, _) = send(&harness.router, request).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(
        headers.get(header::LOCATION).unwrap(),
        format!("/projects/{}", harness.project_id).as_str()
    );

    let uri = format!(
        "/api/v1/projects/{}/quality?include_changes=true",
        harness.project_id
    );
    let quality = body_json(
        &harness.router,
        json_request("GET", &uri, Some(&harness.admin_token), None, json!({})),
    )
    .await;
    assert_eq!(quality["quality"]["code"], 3, "{quality}");
    assert_eq!(quality["changes"][0]["stage"], "code", "{quality}");
    assert_eq!(quality["changes"][0]["source"], "manual", "{quality}");
    assert!(
        quality["changes"][0]["evidence"]
            .as_str()
            .unwrap()
            .contains("manual"),
        "{quality}"
    );
}

#[tokio::test]
async fn git_merge_request_supports_anchored_review_threads() {
    let harness = harness().await;
    let base = format!("/api/v1/projects/{}/git-merge-requests", harness.project_id);
    let created = body_json(
        &harness.router,
        json_request(
            "POST",
            &base,
            Some(&harness.admin_token),
            None,
            json!({
                "title": "Code: fix login",
                "description": "Review the login fix",
                "source_branch": "code/task-1",
                "target_branch": "main",
                "base_commit": "aaaaaaaa",
                "head_commit": "bbbbbbbb"
            }),
        ),
    )
    .await;
    assert_eq!(created["status"], "open", "{created}");
    let merge_request_id = created["id"].as_str().unwrap();
    let threads_uri = format!("{base}/{merge_request_id}/threads");

    let thread = body_json(
        &harness.router,
        json_request(
            "POST",
            &threads_uri,
            Some(&harness.admin_token),
            None,
            json!({
                "anchor": {
                    "kind": "file_line",
                    "path": "src/login.rs",
                    "line": 12,
                    "side": "head",
                    "blob_sha": "cccccccc"
                },
                "body": "This branch drops the error path.",
                "blocking": true
            }),
        ),
    )
    .await;
    assert_eq!(thread["status"], "open", "{thread}");
    assert_eq!(thread["anchor"]["kind"], "file_line", "{thread}");
    assert_eq!(thread["comments"].as_array().unwrap().len(), 1, "{thread}");
    let thread_id = thread["id"].as_str().unwrap();

    let reply = body_json(
        &harness.router,
        json_request(
            "POST",
            &format!("{threads_uri}/{thread_id}/comments"),
            Some(&harness.admin_token),
            None,
            json!({ "body": "Fixed and added a regression test." }),
        ),
    )
    .await;
    assert_eq!(
        reply["body"], "Fixed and added a regression test.",
        "{reply}"
    );

    let resolved = body_json(
        &harness.router,
        json_request(
            "POST",
            &format!("{threads_uri}/{thread_id}/resolve"),
            Some(&harness.admin_token),
            None,
            json!({ "resolution": "Regression test passes." }),
        ),
    )
    .await;
    assert_eq!(resolved["status"], "resolved", "{resolved}");

    let check = body_json(
        &harness.router,
        json_request(
            "POST",
            &format!("{base}/{merge_request_id}/checks"),
            Some(&harness.admin_token),
            None,
            json!({
                "kind": "test",
                "command": "cargo test",
                "exit_code": 0,
                "summary": "all tests passed",
                "log": "test result: ok",
                "commit": "bbbbbbbb"
            }),
        ),
    )
    .await;
    assert_eq!(check["kind"], "test", "{check}");
    assert_eq!(check["exit_code"], 0, "{check}");

    let diff = body_json(
        &harness.router,
        json_request(
            "POST",
            &format!("{base}/{merge_request_id}/diff"),
            Some(&harness.admin_token),
            None,
            json!({
                "base_commit": "aaaaaaaa",
                "head_commit": "bbbbbbbb",
                "patch": "diff --git a/src/login.rs b/src/login.rs\n+fixed\n"
            }),
        ),
    )
    .await;
    assert_eq!(diff["head_commit"], "bbbbbbbb", "{diff}");

    let detail = body_json(
        &harness.router,
        json_request(
            "GET",
            &format!("{base}/{merge_request_id}"),
            Some(&harness.admin_token),
            None,
            json!({}),
        ),
    )
    .await;
    assert_eq!(detail["threads"][0]["status"], "resolved", "{detail}");
    assert_eq!(
        detail["threads"][0]["comments"].as_array().unwrap().len(),
        2,
        "{detail}"
    );
    assert_eq!(detail["checks"][0]["kind"], "test", "{detail}");
    assert!(
        detail["diff"]["patch"].as_str().unwrap().contains("+fixed"),
        "{detail}"
    );

    let approved = body_json(
        &harness.router,
        json_request(
            "POST",
            &format!("{base}/{merge_request_id}/approve"),
            Some(&harness.admin_token),
            None,
            json!({}),
        ),
    )
    .await;
    assert!(approved["approved_by"].is_string(), "{approved}");
    let merged = body_json(
        &harness.router,
        json_request(
            "POST",
            &format!("{base}/{merge_request_id}/merge"),
            Some(&harness.admin_token),
            None,
            json!({ "merge_commit": "eeeeeeee" }),
        ),
    )
    .await;
    assert_eq!(merged["status"], "merged", "{merged}");
    assert_eq!(merged["merge_commit"], "eeeeeeee", "{merged}");
}

#[tokio::test]
async fn git_merge_request_marks_old_line_anchors_outdated() {
    let harness = harness().await;
    let base = format!("/api/v1/projects/{}/git-merge-requests", harness.project_id);
    let created = body_json(
        &harness.router,
        json_request(
            "POST",
            &base,
            Some(&harness.admin_token),
            None,
            json!({
                "title": "Code: refresh head",
                "source_branch": "code/task-2",
                "target_branch": "main",
                "base_commit": "aaaaaaaa",
                "head_commit": "bbbbbbbb"
            }),
        ),
    )
    .await;
    let merge_request_id = created["id"].as_str().unwrap();
    let threads_uri = format!("{base}/{merge_request_id}/threads");

    body_json(
        &harness.router,
        json_request(
            "POST",
            &threads_uri,
            Some(&harness.admin_token),
            None,
            json!({
                "anchor": {
                    "kind": "file_line",
                    "path": "src/login.rs",
                    "line": 12,
                    "side": "head",
                    "blob_sha": "cccccccc"
                },
                "body": "Line comment"
            }),
        ),
    )
    .await;
    body_json(
        &harness.router,
        json_request(
            "POST",
            &threads_uri,
            Some(&harness.admin_token),
            None,
            json!({
                "anchor": { "kind": "general" },
                "body": "General comment"
            }),
        ),
    )
    .await;

    let updated = body_json(
        &harness.router,
        json_request(
            "POST",
            &format!("{base}/{merge_request_id}/head"),
            Some(&harness.admin_token),
            None,
            json!({ "base_commit": "aaaaaaaa", "head_commit": "dddddddd" }),
        ),
    )
    .await;
    assert_eq!(updated["head_commit"], "dddddddd", "{updated}");

    let threads = body_json(
        &harness.router,
        json_request(
            "GET",
            &threads_uri,
            Some(&harness.admin_token),
            None,
            json!({}),
        ),
    )
    .await;
    let threads = threads.as_array().unwrap();
    assert_eq!(threads.len(), 2, "{threads:?}");
    let line = threads
        .iter()
        .find(|thread| thread["anchor"]["kind"] == "file_line")
        .unwrap();
    let general = threads
        .iter()
        .find(|thread| thread["anchor"]["kind"] == "general")
        .unwrap();
    assert_eq!(line["status"], "outdated", "{line}");
    assert_eq!(general["status"], "open", "{general}");
}

#[tokio::test]
async fn code_endpoints_read_source_and_thread_review_comments() {
    let harness = harness().await;
    let project = body_json(
        &harness.router,
        json_request(
            "POST",
            "/api/v1/projects",
            Some(&harness.admin_token),
            None,
            json!({
                "git_repository": "git@example.com:test/repo.git",
                "name": "Code comments",
                "root_workflow_id": "software_development"
            }),
        ),
    )
    .await;
    let project_id = project["id"].as_str().unwrap().to_string();
    let task_id = project["root_task_id"].as_str().unwrap().to_string();

    // Build the hosted repository the same way production does.
    let work = std::env::temp_dir().join(format!("code-work-{}", Uuid::now_v7()));
    std::fs::create_dir_all(&work).unwrap();
    let git = |dir: &std::path::Path, args: &[&str]| {
        let output = std::process::Command::new("timeout")
            .current_dir(dir)
            .args(["20", "git"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        output
    };
    git(&work, &["init", "-b", "main"]);
    git(&work, &["config", "user.email", "test@example.com"]);
    git(&work, &["config", "user.name", "Test"]);
    std::fs::write(work.join("README.md"), "hello\nworld\n").unwrap();
    git(&work, &["add", "README.md"]);
    git(&work, &["commit", "-m", "initial"]);
    let base = String::from_utf8_lossy(&git(&work, &["rev-parse", "HEAD"]).stdout)
        .trim()
        .to_string();
    let repo = std::env::temp_dir().join(format!("{project_id}.git"));
    git(&work, &["init", "--bare", repo.to_string_lossy().as_ref()]);
    git(
        &work,
        &[
            "push",
            repo.to_string_lossy().as_ref(),
            "main:refs/heads/main",
        ],
    );

    // Creating a merge request without commits creates its source branch at
    // the target branch head; no clone is involved.
    let branch_name = format!("code/{task_id}");
    let merge_request = body_json(
        &harness.router,
        json_request(
            "POST",
            &format!("/api/v1/projects/{project_id}/git-merge-requests"),
            Some(&harness.admin_token),
            Some(&project_id),
            json!({
                "task_id": task_id,
                "title": "Code optimization",
                "source_branch": branch_name,
                "target_branch": "main"
            }),
        ),
    )
    .await;
    let merge_request_id = merge_request["id"].as_str().unwrap().to_string();
    assert_eq!(merge_request["source_branch"], branch_name);
    assert_eq!(
        merge_request["base_commit"], merge_request["head_commit"],
        "{merge_request}"
    );
    git(&repo, &["rev-parse", &format!("refs/heads/{branch_name}")]);

    let tree = body_json(
        &harness.router,
        json_request(
            "GET",
            &format!("/api/v1/tasks/{task_id}/code/tree"),
            Some(&harness.admin_token),
            Some(&project_id),
            json!({}),
        ),
    )
    .await;
    assert_eq!(tree["entries"][0]["name"], "README.md", "{tree}");

    let file = body_json(
        &harness.router,
        json_request(
            "GET",
            &format!("/api/v1/tasks/{task_id}/code/file?path=README.md"),
            Some(&harness.admin_token),
            Some(&project_id),
            json!({}),
        ),
    )
    .await;
    assert_eq!(file["lines"][0]["text"], "hello", "{file}");

    let created = body_json(
        &harness.router,
        json_request(
            "POST",
            &format!("/api/v1/tasks/{task_id}/code/comments"),
            Some(&harness.admin_token),
            Some(&project_id),
            json!({ "path": "README.md", "line": 2, "body": "please explain" }),
        ),
    )
    .await;
    let comment_id = created["id"].as_str().unwrap().to_string();
    assert_eq!(created["state"], "open");
    assert_eq!(created["author"]["handle"], "admin");

    // A second revision inserts a line above the comment. The comment follows
    // its line to the new commit, and the revision diff compares both heads.
    std::fs::write(work.join("README.md"), "header\nhello\nworld\n").unwrap();
    git(&work, &["add", "README.md"]);
    git(&work, &["commit", "-m", "insert header"]);
    git(
        &work,
        &[
            "push",
            repo.to_string_lossy().as_ref(),
            &format!("HEAD:refs/heads/{branch_name}"),
        ],
    );
    let head = String::from_utf8_lossy(&git(&work, &["rev-parse", "HEAD"]).stdout)
        .trim()
        .to_string();
    let updated = body_json(
        &harness.router,
        json_request(
            "POST",
            &format!("/api/v1/projects/{project_id}/git-merge-requests/{merge_request_id}/head"),
            Some(&harness.admin_token),
            Some(&project_id),
            json!({ "base_commit": base.clone(), "head_commit": head.clone() }),
        ),
    )
    .await;
    assert_eq!(updated["head_commit"], head, "{updated}");

    let revisions = body_json(
        &harness.router,
        json_request(
            "GET",
            &format!(
                "/api/v1/projects/{project_id}/git-merge-requests/{merge_request_id}/revisions"
            ),
            Some(&harness.admin_token),
            Some(&project_id),
            json!({}),
        ),
    )
    .await;
    let revisions = revisions.as_array().unwrap();
    assert_eq!(revisions.len(), 2, "{revisions:?}");
    assert_eq!(revisions[1]["revision"], 2);
    assert_eq!(revisions[1]["head_commit"], head);

    let mapped = body_json(
        &harness.router,
        json_request(
            "GET",
            &format!("/api/v1/tasks/{task_id}/code/comments"),
            Some(&harness.admin_token),
            Some(&project_id),
            json!({}),
        ),
    )
    .await;
    let mapped = mapped
        .as_array()
        .unwrap()
        .iter()
        .find(|comment| comment["id"] == comment_id)
        .unwrap();
    assert_eq!(mapped["line"], 3, "{mapped}");
    assert_eq!(mapped["commit"], head, "{mapped}");
    assert_eq!(mapped["outdated"], false, "{mapped}");

    let revision_diff = body_json(
        &harness.router,
        json_request(
            "GET",
            &format!("/api/v1/projects/{project_id}/git-merge-requests/{merge_request_id}/diff-between?from=1&to=2"),
            Some(&harness.admin_token),
            Some(&project_id),
            json!({}),
        ),
    )
    .await;
    assert!(
        revision_diff["patch"].as_str().unwrap().contains("+header"),
        "{revision_diff}"
    );

    let replied = body_json(
        &harness.router,
        json_request(
            "POST",
            &format!("/api/v1/tasks/{task_id}/code/comments/{comment_id}/replies"),
            Some(&harness.admin_token),
            Some(&project_id),
            json!({ "body": "it is a greeting" }),
        ),
    )
    .await;
    assert_eq!(replied["replies"][0]["body"], "it is a greeting");
    assert_eq!(replied["replies"][0]["author"]["handle"], "admin");

    let resolved = body_json(
        &harness.router,
        json_request(
            "POST",
            &format!("/api/v1/tasks/{task_id}/code/comments/{comment_id}/resolve"),
            Some(&harness.admin_token),
            Some(&project_id),
            json!({}),
        ),
    )
    .await;
    assert_eq!(resolved["state"], "resolved");

    let reopened = body_json(
        &harness.router,
        json_request(
            "POST",
            &format!("/api/v1/tasks/{task_id}/code/comments/{comment_id}/reopen"),
            Some(&harness.admin_token),
            Some(&project_id),
            json!({}),
        ),
    )
    .await;
    assert_eq!(reopened["state"], "open");

    let resolved = body_json(
        &harness.router,
        json_request(
            "POST",
            &format!("/api/v1/tasks/{task_id}/code/comments/{comment_id}/resolve"),
            Some(&harness.admin_token),
            Some(&project_id),
            json!({}),
        ),
    )
    .await;
    assert_eq!(resolved["state"], "resolved");

    let closed = body_json(
        &harness.router,
        json_request(
            "POST",
            &format!("/api/v1/tasks/{task_id}/code/comments/{comment_id}/close"),
            Some(&harness.admin_token),
            Some(&project_id),
            json!({}),
        ),
    )
    .await;
    assert_eq!(closed["state"], "closed");
    assert!(closed["created_at"].is_string());

    for scope in ["all", "mine", "related"] {
        let comments = body_json(
            &harness.router,
            json_request(
                "GET",
                &format!("/api/v1/tasks/{task_id}/code/comments?scope={scope}"),
                Some(&harness.admin_token),
                Some(&project_id),
                json!({}),
            ),
        )
        .await;
        assert_eq!(comments.as_array().unwrap().len(), 1, "{scope}: {comments}");
    }

    let (status, _, _) = send(
        &harness.router,
        json_request(
            "DELETE",
            &format!("/api/v1/projects/{project_id}/git-merge-requests/{merge_request_id}"),
            Some(&harness.admin_token),
            Some(&project_id),
            json!({}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _, _) = send(
        &harness.router,
        json_request(
            "GET",
            &format!("/api/v1/projects/{project_id}/git-merge-requests/{merge_request_id}"),
            Some(&harness.admin_token),
            Some(&project_id),
            json!({}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}
