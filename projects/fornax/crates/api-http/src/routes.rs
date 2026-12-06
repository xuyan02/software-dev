use crate::ApiError;
use crate::auth::{self, ApiSession, SessionPermissions, WebAccountSession, WebSession};
use crate::dto::{
    AddMemberForm, AddMemberRequest, AgentListQuery, AssignAgentRequest, BindTaskActorRequest,
    CommentIssueForm, CommentIssueRequest, CreateAccountForm, CreateAccountRequest,
    CreateInspectionForm, CreateInspectionRequest, CreateIssueForm, CreateIssueRequest,
    CreateMergeRequestRequest, CreateProjectForm, CreateProjectRequest, CreateTriggerForm,
    CreateTriggerRequest, CreateWorkflowForm, CreateWorkflowRequest, DeleteArcheBranchRequest,
    FollowUpTaskRequest, IssueListQuery, IssueTransitionForm, LoginForm, LoginQuery, LoginRequest,
    LoginResponse, MemberRoleForm, MergeRequestCommentForm, MergeRequestOperationForm, PageQuery,
    PublishWorkflowForm, RenameWorkflowForm, RenameWorkflowRequest, SaveDraftRequest,
    SelectProjectForm, SetIssueSeverityForm, SetMemberIdentityRequest, SetMemberRoleRequest,
    SetupAdminForm, SetupLoginForm, SpawnChildTasksRequest, TaskCommentRequest, TaskListQuery,
    TaskOperationForm, TaskOperationRequest, TransitionIssueRequest, TriageIssueRequest,
    UpdateAccountForm, UpdateAccountRequest, UpdateProjectForm, UpdateProjectRequest,
    UpdateTriggerRequest, ValidateWorkflowRequest,
};
use crate::error::workflow_error;
use axum::Form;
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use fornax_app::{
    AccountFilter, AccountUseCases, AgentAdminUseCases, AuthUseCases, CreateTrigger, IssueFilter,
    IssueUseCases, NewTask, ProjectDetail, ProjectUseCases, PublishWorkflow, RemoveProjectMember,
    SaveWorkflowLayout, ServiceError, TaskFilter, TaskUseCases, TaskViewer, UpdateTrigger,
    WorkflowUseCases, hash_token, new_session_token,
};
use fornax_domain::{
    AccountRole, Actor, AllowedOperation, GitMergeRequestDiffDAO, MergeRequestStatus,
    OperationName, Project, ProjectRole, Task, WorkflowId, WorkflowLayout, WorkflowOwner,
};
use fornax_web::MemberInfo;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use time::{Duration, OffsetDateTime};
use tokio::sync::Mutex;
use uuid::Uuid;

/// Process-local state for the first-run setup flow.
///
/// The configured initial account and password are an *authorization identity*,
/// not an account: signing in with them only proves that the caller holds the
/// configuration file. A successful initial login issues a short-lived ticket
/// so the administrator creation step is tied to that browser.
pub struct SetupState {
    required: AtomicBool,
    lock: Mutex<()>,
    /// Normalized initial account handle from the config file.
    bootstrap_handle: String,
    /// Display name prefilled on the new-administrator form.
    pub bootstrap_name: String,
    /// SHA-256 of the initial password from the config file.
    bootstrap_password_hash: Option<[u8; 32]>,
    ticket: StdMutex<Option<SetupTicket>>,
}

struct SetupTicket {
    token_hash: String,
    expires_at: OffsetDateTime,
}

impl SetupState {
    pub fn new(
        required: bool,
        bootstrap_handle: String,
        bootstrap_name: String,
        bootstrap_password: Option<&str>,
    ) -> Self {
        let bootstrap_password_hash = bootstrap_password.map(|value| {
            let digest = Sha256::digest(value.as_bytes());
            let mut hash = [0u8; 32];
            hash.copy_from_slice(&digest);
            hash
        });
        Self {
            required: AtomicBool::new(required),
            lock: Mutex::new(()),
            bootstrap_handle: bootstrap_handle.trim().to_lowercase(),
            bootstrap_name,
            bootstrap_password_hash,
            ticket: StdMutex::new(None),
        }
    }

    pub fn is_required(&self) -> bool {
        self.required.load(Ordering::Relaxed)
    }

    pub fn mark_complete(&self) {
        self.required.store(false, Ordering::Relaxed);
    }

    /// Checks the initial account and password from the config file. This
    /// identity is never created as an account; it only authorizes setup.
    pub fn authorize_initial(&self, handle: &str, password: &str) -> bool {
        // Evaluate both sides so a wrong handle does not short-circuit the
        // password comparison.
        let password_ok = self.check_password(password);
        let handle_ok = handle.trim().to_lowercase() == self.bootstrap_handle;
        handle_ok & password_ok
    }

    fn check_password(&self, candidate: &str) -> bool {
        let Some(expected) = self.bootstrap_password_hash.as_ref() else {
            return false;
        };
        let actual = Sha256::digest(candidate.as_bytes());
        constant_time_eq(actual.as_slice(), expected)
    }

    /// Issues the short-lived ticket that unlocks the administrator creation
    /// step. Only its hash stays in memory.
    pub fn issue_ticket(&self) -> Option<String> {
        self.bootstrap_password_hash.as_ref()?;
        let token = new_session_token();
        let token_hash = hash_token(&token);
        let expires_at =
            OffsetDateTime::now_utc() + Duration::seconds(auth::SETUP_TICKET_TTL_SECONDS);
        let mut ticket = self.ticket.lock().ok()?;
        *ticket = Some(SetupTicket {
            token_hash,
            expires_at,
        });
        Some(token)
    }

    pub fn authorize_ticket(&self, token: &str) -> bool {
        let Ok(mut ticket) = self.ticket.lock() else {
            return false;
        };
        if ticket
            .as_ref()
            .is_some_and(|ticket| ticket.expires_at <= OffsetDateTime::now_utc())
        {
            *ticket = None;
            return false;
        }
        let Some(ticket) = ticket.as_ref() else {
            return false;
        };
        let actual = hash_token(token);
        actual.len() == ticket.token_hash.len()
            && constant_time_eq(actual.as_bytes(), ticket.token_hash.as_bytes())
    }

    pub fn clear_ticket(&self) {
        if let Ok(mut ticket) = self.ticket.lock() {
            *ticket = None;
        }
    }
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut difference = 0u8;
    for (left, right) in left.iter().zip(right.iter()) {
        difference |= *left ^ *right;
    }
    difference == 0
}

#[derive(Clone)]
pub struct AppState {
    pub issues: Arc<dyn IssueUseCases>,
    pub accounts: Arc<dyn AccountUseCases>,
    pub projects: Arc<dyn ProjectUseCases>,
    pub tasks: Arc<dyn TaskUseCases>,
    pub triggers: Arc<dyn fornax_app::TriggerUseCases>,
    pub agents: Arc<dyn AgentAdminUseCases>,
    pub agent_logs: Arc<fornax_shared::AgentLogFiles>,
    pub workflows: Arc<dyn WorkflowUseCases>,
    /// Exact workflow versions for agentd. Kept separate from the editing
    /// surface so an agent can resolve the version its task pins.
    pub workflow_catalog: Arc<dyn fornax_app::WorkflowCatalog>,
    /// Read-only access to hosted Git repositories for the `code` tool.
    pub code: Arc<crate::code::CodeAccess>,
    /// Task-scoped code review comments.
    pub code_comments: Arc<dyn fornax_app::CodeCommentUseCases>,
    /// Per-file code quality scores used to rotate review candidates.
    pub file_scores: Arc<dyn fornax_app::FileQualityScoreUseCases>,
    pub quality: Arc<dyn fornax_app::QualityUseCases>,
    pub task_relations: Arc<dyn fornax_app::TaskRelationUseCases>,
    pub auth: Arc<dyn AuthUseCases>,
    pub setup: Arc<SetupState>,
    pub editor: Arc<EditorAssets>,
    /// Local arche console reader.
    pub arche: Arc<crate::arche::ArcheAccess>,
    pub merge_requests: Arc<fornax_app::MergeRequestService>,
    pub git_merge_requests: Arc<fornax_app::GitMergeRequestService>,
    /// Deletes a project and its agent/arche resources.
    pub project_purger: Option<Arc<dyn ProjectPurger>>,
    /// Reports the initial import of a project's Git repository.
    pub git_import: Option<Arc<dyn ProjectGitImport>>,
    /// Send `Secure` on the console cookies; see `fornax_shared::Config::secure_cookies`.
    pub secure_cookies: bool,
}

/// Progress of the initial import from the project's upstream repository.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ProjectGitImportStatus {
    pub state: String,
    pub progress: u8,
    pub detail: String,
    pub error: String,
}

impl ProjectGitImportStatus {
    pub fn ready(&self) -> bool {
        self.state == "ready"
    }
}

#[async_trait::async_trait]
pub trait ProjectGitImport: Send + Sync {
    async fn status(&self, project_id: Uuid) -> Result<Option<ProjectGitImportStatus>, String>;
    async fn retry(&self, project_id: Uuid) -> Result<(), String>;
}

/// Refuse project work while the initial upstream import is still running.
pub async fn project_ready_guard(
    State(state): State<AppState>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let Some((project_id, is_api)) = project_path(request.uri().path()) else {
        return next.run(request).await;
    };
    let Some(import) = state.git_import.as_ref() else {
        return next.run(request).await;
    };
    let blocked = match import.status(project_id).await {
        Ok(Some(status)) => !status.ready(),
        Ok(None) => false,
        Err(_) => true,
    };
    if !blocked || allowed_while_importing(request.uri().path(), request.method(), is_api) {
        return next.run(request).await;
    }
    if is_api {
        (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": "git_import_running",
                "message": "项目代码仍在拉取中，完成前不能操作。",
            })),
        )
            .into_response()
    } else {
        Redirect::to(&format!("/projects/{project_id}")).into_response()
    }
}

fn project_path(path: &str) -> Option<(Uuid, bool)> {
    let segments: Vec<&str> = path.trim_matches('/').split('/').collect();
    if segments.first() == Some(&"projects") {
        return segments
            .get(1)
            .and_then(|id| id.parse().ok())
            .map(|id| (id, false));
    }
    if segments.len() >= 4
        && segments[0] == "api"
        && segments[1] == "v1"
        && segments[2] == "projects"
    {
        return segments[3].parse().ok().map(|id| (id, true));
    }
    None
}

fn allowed_while_importing(path: &str, method: &axum::http::Method, is_api: bool) -> bool {
    let segments: Vec<&str> = path.trim_matches('/').split('/').collect();
    let root = if is_api { 4 } else { 2 };
    let is_root = segments.len() == root;
    if method == axum::http::Method::GET && is_root {
        return true;
    }
    if method == axum::http::Method::DELETE && is_api && is_root {
        return true;
    }
    // A project whose import is stuck must still be deletable.
    if segments.get(root) == Some(&"delete") {
        return true;
    }
    segments.get(root) == Some(&"git-import")
}

#[async_trait::async_trait]
pub trait ProjectPurger: Send + Sync {
    async fn purge(
        &self,
        actor: fornax_domain::Actor,
        project_id: Uuid,
    ) -> Result<(), fornax_app::ServiceError>;
}

/// The built workflow-editor SPA served under `/workflows/editor/`.
#[derive(Debug, Clone)]
pub struct EditorAssets {
    pub dir: std::path::PathBuf,
}

impl EditorAssets {
    pub fn new(dir: impl Into<std::path::PathBuf>) -> Self {
        Self { dir: dir.into() }
    }
}

/// Answers 503 while the SPA has not been built, so a missing `dist/` never
/// looks like a broken console or a missing route.
pub async fn editor_guard(
    State(state): State<Arc<EditorAssets>>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let built = tokio::fs::metadata(&state.dir)
        .await
        .is_ok_and(|metadata| metadata.is_dir());
    if !built {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "workflow editor is not built; run `npm run build` in web/workflow-editor",
        )
            .into_response();
    }
    next.run(request).await
}

pub async fn health() -> Json<Value> {
    Json(json!({
        "status": "ok",
        "service": "fornax",
        "version": env!("CARGO_PKG_VERSION"),
    }))
}

/// Vendored Mermaid bundle for the arche diagram view.
pub async fn mermaid_script() -> Response {
    (
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/javascript; charset=utf-8"),
            ),
            (
                header::CACHE_CONTROL,
                HeaderValue::from_static("public, max-age=31536000, immutable"),
            ),
        ],
        fornax_web::MERMAID_SCRIPT,
    )
        .into_response()
}

// ---------------------------------------------------------------------------
// First-run setup
// ---------------------------------------------------------------------------

/// Blocks every route except the setup page while the account table is empty.
pub async fn setup_guard(
    State(state): State<AppState>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let path = request.uri().path();
    if !state.setup.is_required() || path == "/setup" || path == "/setup/admin" || path == "/health"
    {
        return next.run(request).await;
    }
    if path.starts_with("/api/") || path == "/mcp" {
        return ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "setup_required",
            "no accounts exist; complete first-run setup at /setup",
        )
        .into_response();
    }
    Redirect::to("/setup").into_response()
}

/// Shows the initial login form, or the administrator creation form once this
/// browser has completed the initial login.
pub async fn setup_page(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !state.setup.is_required() {
        return Redirect::to("/login").into_response();
    }
    // The in-memory flag can be stale if accounts were created out of band.
    // Re-read the account table before offering either form.
    match state.accounts.setup_required().await {
        Ok(true) => {
            let authorized = auth::cookie_value(&headers, auth::SETUP_COOKIE)
                .as_deref()
                .is_some_and(|ticket| state.setup.authorize_ticket(ticket));
            if authorized {
                Html(fornax_web::setup_admin_page(
                    "",
                    &state.setup.bootstrap_name,
                    None,
                ))
                .into_response()
            } else {
                Html(fornax_web::setup_login_page("", None)).into_response()
            }
        }
        Ok(false) => {
            state.setup.mark_complete();
            state.setup.clear_ticket();
            Redirect::to("/login").into_response()
        }
        Err(error) => auth::web_internal(error.to_string()),
    }
}

/// Step one: verify the initial account/password from the config file. This
/// does not create an account; success only issues a short-lived setup ticket.
pub async fn setup_login_submit(
    State(state): State<AppState>,
    Form(form): Form<SetupLoginForm>,
) -> Response {
    if !state.setup.is_required() {
        return Redirect::to("/login").into_response();
    }
    match state.accounts.setup_required().await {
        Ok(true) => {}
        Ok(false) => {
            state.setup.mark_complete();
            state.setup.clear_ticket();
            return Redirect::to("/login").into_response();
        }
        Err(error) => return auth::web_internal(error.to_string()),
    }

    let handle = form.handle.trim();
    if !state.setup.authorize_initial(handle, &form.password) {
        tracing::warn!("first-run setup rejected: invalid initial account or password");
        return (
            StatusCode::UNAUTHORIZED,
            Html(fornax_web::setup_login_page(
                handle,
                Some("初始账号或密码不正确。"),
            )),
        )
            .into_response();
    }

    let Some(ticket) = state.setup.issue_ticket() else {
        return auth::web_internal_notice("setup is not configured");
    };
    tracing::info!("first-run setup authorized with the configured initial identity");
    with_cookie(
        Redirect::to("/setup").into_response(),
        &auth::setup_cookie(&ticket, state.secure_cookies),
    )
}

/// Step two: create the real administrator account. Requires the ticket issued
/// by step one, so only the browser that proved it holds the configuration can
/// create the first account.
pub async fn setup_admin_submit(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<SetupAdminForm>,
) -> Response {
    if !state.setup.is_required() {
        return Redirect::to("/login").into_response();
    }
    let Some(ticket) = auth::cookie_value(&headers, auth::SETUP_COOKIE) else {
        return Redirect::to("/setup").into_response();
    };
    if !state.setup.authorize_ticket(&ticket) {
        return Redirect::to("/setup").into_response();
    }

    // One in-flight creation at a time: two concurrent submissions must not
    // both read an empty account table and create two administrators.
    let _guard = state.setup.lock.lock().await;

    if !state.setup.is_required() {
        return Redirect::to("/login").into_response();
    }
    match state.accounts.setup_required().await {
        Ok(true) => {}
        Ok(false) => {
            state.setup.mark_complete();
            state.setup.clear_ticket();
            return Redirect::to("/login").into_response();
        }
        Err(error) => return auth::web_internal(error.to_string()),
    }

    let handle = form.handle.trim();
    let display_name = form.display_name.trim();
    let invalid = |message: &str| {
        (
            StatusCode::BAD_REQUEST,
            Html(fornax_web::setup_admin_page(
                handle,
                display_name,
                Some(message),
            )),
        )
            .into_response()
    };
    if handle.is_empty() {
        return invalid("管理员账号不能为空。");
    }
    if display_name.is_empty() {
        return invalid("显示名称不能为空。");
    }
    if form.password.is_empty() {
        return invalid("密码不能为空。");
    }
    if form.password != form.confirm_password {
        return invalid("两次输入的密码不一致。");
    }

    let admin = match state
        .accounts
        .create_first_admin(handle, display_name, &form.password)
        .await
    {
        Ok(account) => account,
        // The table became non-empty while this request was in flight. Stop
        // advertising setup so the user is not stuck re-submitting the form.
        Err(ServiceError::Forbidden(_)) => {
            state.setup.mark_complete();
            state.setup.clear_ticket();
            return Redirect::to("/login").into_response();
        }
        Err(ServiceError::Validation(message)) => return invalid(&message),
        Err(error) => return auth::web_internal(error.to_string()),
    };

    let login = match state.auth.login(handle, &form.password).await {
        Ok(result) => result,
        Err(error) => return auth::web_internal(error.to_string()),
    };

    tracing::info!(handle = %admin.handle, "first-run setup completed");
    state.setup.mark_complete();
    state.setup.clear_ticket();
    // Setup creates the administrator, not a project. The administrator
    // chooses the first project explicitly on the projects page.
    let mut response = Redirect::to("/projects").into_response();
    response = with_cookie(
        response,
        &auth::session_cookie(&login.token, login.expires_at, state.secure_cookies),
    );
    with_cookie(response, &auth::clear_setup_cookie(state.secure_cookies))
}

/// Adds a `Set-Cookie` header without dropping any already present there.
fn with_cookie(mut response: Response, cookie: &str) -> Response {
    if let Ok(value) = HeaderValue::from_str(cookie) {
        response.headers_mut().append(header::SET_COOKIE, value);
    }
    response
}

// ---------------------------------------------------------------------------
// Authentication
// ---------------------------------------------------------------------------

pub async fn login_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<LoginQuery>,
) -> Response {
    if auth::authenticated(&state, &headers)
        .await
        .ok()
        .flatten()
        .is_some()
    {
        return Redirect::to(&auth::safe_next(query.next.as_deref().unwrap_or("/")))
            .into_response();
    }
    Html(fornax_web::login_page(
        "",
        &auth::safe_next(query.next.as_deref().unwrap_or("/")),
        None,
    ))
    .into_response()
}

pub async fn login_submit(State(state): State<AppState>, Form(form): Form<LoginForm>) -> Response {
    let next = auth::safe_next(&form.next);
    match state.auth.login(form.handle.trim(), &form.password).await {
        Ok(result) => {
            let cookie =
                auth::session_cookie(&result.token, result.expires_at, state.secure_cookies);
            let mut response = Redirect::to(&next).into_response();
            if let Ok(value) = HeaderValue::from_str(&cookie) {
                response.headers_mut().insert(header::SET_COOKIE, value);
            }
            response
        }
        Err(ServiceError::Unauthorized(_)) => (
            StatusCode::UNAUTHORIZED,
            Html(fornax_web::login_page(
                &form.handle,
                &next,
                Some("账号或密码不正确，或账户已被停用。"),
            )),
        )
            .into_response(),
        Err(error) => auth::web_internal(error.to_string()),
    }
}

pub async fn logout_submit(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(token) = auth::token_from_headers(&headers) {
        let _ = state.auth.logout(&token).await;
    }
    let mut response = Redirect::to("/login").into_response();
    if let Ok(value) = HeaderValue::from_str(&auth::clear_session_cookie(state.secure_cookies)) {
        response.headers_mut().append(header::SET_COOKIE, value);
    }
    response
}

pub async fn api_login(
    State(state): State<AppState>,
    Json(body): Json<LoginRequest>,
) -> Result<Json<LoginResponse>, ApiError> {
    let result = state.auth.login(body.handle.trim(), &body.password).await?;
    Ok(Json(LoginResponse {
        token: result.token,
        expires_at: result.expires_at,
        account: result.account,
    }))
}

pub async fn api_logout(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<StatusCode, ApiError> {
    if let Some(token) = auth::token_from_headers(&headers) {
        state.auth.logout(&token).await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

pub async fn api_me(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<fornax_domain::Account>, ApiError> {
    Ok(Json(auth::api_account(&state, &headers).await?))
}

// ---------------------------------------------------------------------------
// Accounts
// ---------------------------------------------------------------------------

pub async fn dispatch_agents(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<AgentListQuery>,
) -> Result<Json<Vec<fornax_domain::AgentDefinition>>, ApiError> {
    let account = auth::api_account(&state, &headers).await?;
    Ok(Json(
        state
            .agents
            .agents(account.actor(), query.project_id)
            .await?,
    ))
}

pub async fn dispatch_agent_definition(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<fornax_domain::AgentDefinition>, ApiError> {
    let account = auth::api_account(&state, &headers).await?;
    Ok(Json(state.agents.definition(account.actor(), id).await?))
}

#[derive(Debug, serde::Deserialize)]
pub struct WorkflowDefinitionQuery {
    #[serde(default)]
    pub version: Option<u32>,
}

pub async fn dispatch_workflow_definition(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<WorkflowDefinitionQuery>,
) -> Result<Json<fornax_domain::WorkflowBody>, ApiError> {
    let _account = auth::api_account(&state, &headers).await?;
    let workflow_id = fornax_domain::WorkflowId::new(id);
    let reference = match query.version {
        Some(version) => fornax_domain::WorkflowVersionRef {
            workflow_id,
            version,
        },
        None => match state
            .workflow_catalog
            .latest_visible(None, &workflow_id)
            .await
            .map_err(fornax_app::ServiceError::Repository)?
        {
            fornax_app::WorkflowLookup::Published(reference) => reference,
            fornax_app::WorkflowLookup::Unpublished(_) => {
                return Err(ApiError::new(
                    StatusCode::NOT_FOUND,
                    "workflow_unpublished",
                    "workflow has no published version",
                ));
            }
            fornax_app::WorkflowLookup::NotFound => {
                return Err(ApiError::new(
                    StatusCode::NOT_FOUND,
                    "workflow_not_found",
                    "workflow not found",
                ));
            }
        },
    };
    let workflow = state
        .workflow_catalog
        .pinned(&reference)
        .await
        .map_err(fornax_app::ServiceError::Repository)?
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::NOT_FOUND,
                "workflow_not_found",
                "workflow version not found",
            )
        })?;
    let body = workflow
        .body()
        .cloned()
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "workflow_not_found", "no body"))?;
    Ok(Json(body))
}

pub async fn dispatch_ready_tasks(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<AgentListQuery>,
) -> Result<Json<Vec<fornax_domain::ReadyTaskView>>, ApiError> {
    let account = auth::api_account(&state, &headers).await?;
    Ok(Json(
        state
            .agents
            .ready_tasks(account.actor(), query.project_id)
            .await?,
    ))
}

pub async fn dispatch_assign(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<AssignAgentRequest>,
) -> Result<Json<Value>, ApiError> {
    let account = auth::api_account(&state, &headers).await?;
    state
        .agents
        .assign_task(account.actor(), body.into_command())
        .await?;
    Ok(Json(json!({ "ok": true })))
}

pub async fn agents_index(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let session = match auth::web_account_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    if session.account.role != AccountRole::Admin {
        return auth::web_forbidden("仅管理员可以管理智能体。");
    }
    agents_response(&state, &session, None).await
}

/// Agents belong to the console's current project.
fn agents_scope(session: &WebAccountSession) -> Option<Uuid> {
    session
        .context
        .current
        .as_ref()
        .and_then(|project| project.id.parse::<Uuid>().ok())
}

async fn visible_agent(
    state: &AppState,
    session: &WebAccountSession,
    id: Uuid,
) -> Result<fornax_domain::AgentDefinition, Response> {
    if session.account.role != AccountRole::Admin {
        return Err(auth::web_forbidden("仅管理员可以查看智能体日志。"));
    }
    match state
        .agents
        .overview(session.account.actor(), agents_scope(session))
        .await
    {
        Ok(overview) => overview
            .definitions
            .into_iter()
            .find(|definition| definition.id == id)
            .ok_or_else(|| auth::web_error(ServiceError::not_found("agent", id))),
        Err(error) => Err(auth::web_error(error)),
    }
}

/// Read `max_bytes` from the end of one agent's log.
///
/// The control console polls `/agents/{id}/logs/state` and `/agents/{id}/logs/content` (that
/// is what `fingerprint` is for), and both read files synchronously: 256 KiB per request on a
/// request thread, with `std::fs`, stalls a tokio worker and makes every other request of this
/// process queue behind the log directory. The crate already runs its other blocking work -
/// every arche repository and git operation - through `spawn_blocking` (`crate::arche`), so the
/// log reads do the same.
async fn agent_log_tail(
    logs: Arc<fornax_shared::AgentLogFiles>,
    key: String,
) -> std::io::Result<String> {
    tokio::task::spawn_blocking(move || logs.tail(&key, 256 * 1024))
        .await
        .map_err(std::io::Error::other)?
}

/// `len:mtime` of the two log files, read off the request thread for the same reason.
async fn agent_log_fingerprint(
    logs: Arc<fornax_shared::AgentLogFiles>,
    key: String,
) -> std::io::Result<String> {
    tokio::task::spawn_blocking(move || logs.fingerprint(&key))
        .await
        .map_err(std::io::Error::other)?
}

pub async fn agent_logs_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Response {
    let session = match auth::web_account_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let definition = match visible_agent(&state, &session, id).await {
        Ok(definition) => definition,
        Err(response) => return response,
    };
    let key = id.to_string();
    let fingerprint = agent_log_fingerprint(state.agent_logs.clone(), key.clone())
        .await
        .unwrap_or_else(|_| "none".to_string());
    match agent_log_tail(state.agent_logs.clone(), key).await {
        Ok(log) => no_store(fornax_web::agent_logs_page(
            &session.context,
            &definition,
            &fornax_shared::strip_agent_log_prefixes(&log),
            &fingerprint,
        )),
        Err(error) => auth::web_internal(format!("无法读取智能体日志：{error}")),
    }
}

pub async fn agent_log_state(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Response {
    let session = match auth::web_account_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    if let Err(response) = visible_agent(&state, &session, id).await {
        return response;
    }
    match agent_log_fingerprint(state.agent_logs.clone(), id.to_string()).await {
        Ok(fingerprint) => no_store_text(fingerprint),
        Err(error) => auth::web_internal(format!("无法读取智能体日志：{error}")),
    }
}

pub async fn agent_log_content(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Response {
    let session = match auth::web_account_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    if let Err(response) = visible_agent(&state, &session, id).await {
        return response;
    }
    match agent_log_tail(state.agent_logs.clone(), id.to_string()).await {
        Ok(log) => no_store_text(fornax_shared::strip_agent_log_prefixes(&log)),
        Err(error) => auth::web_internal(format!("无法读取智能体日志：{error}")),
    }
}

pub async fn start_agent_form(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Response {
    agent_action(state, headers, id, AgentAction::Start).await
}

pub async fn stop_agent_form(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Response {
    agent_action(state, headers, id, AgentAction::Stop).await
}

pub async fn restart_agent_form(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Response {
    agent_action(state, headers, id, AgentAction::Restart).await
}

enum AgentAction {
    Start,
    Stop,
    Restart,
}

async fn agent_action(
    state: AppState,
    headers: HeaderMap,
    id: Uuid,
    action: AgentAction,
) -> Response {
    let session = match auth::web_account_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    if session.account.role != AccountRole::Admin {
        return auth::web_forbidden("仅管理员可以管理智能体。");
    }
    let actor = session.account.actor();
    match state
        .agents
        .overview(actor.clone(), agents_scope(&session))
        .await
    {
        Ok(overview)
            if overview
                .definitions
                .iter()
                .any(|definition| definition.id == id) => {}
        Ok(_) => return auth::web_error(ServiceError::not_found("agent", id)),
        Err(error) => return auth::web_error(error),
    }
    let result = match action {
        AgentAction::Start => state.agents.start(actor, id).await,
        AgentAction::Stop => state.agents.stop(actor, id).await,
        AgentAction::Restart => state.agents.restart(actor, id).await,
    };
    match result {
        Ok(()) => Redirect::to("/agents").into_response(),
        Err(error) => agents_response(&state, &session, Some(error.to_string())).await,
    }
}

async fn agents_response(
    state: &AppState,
    session: &WebAccountSession,
    error: Option<String>,
) -> Response {
    let project_id = agents_scope(session);
    match state
        .agents
        .overview(session.account.actor(), project_id)
        .await
    {
        Ok(overview) => Html(fornax_web::agents_page(
            &session.context,
            &overview,
            error.as_deref(),
        ))
        .into_response(),
        Err(error) => auth::web_error(error),
    }
}

pub async fn accounts_index(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let session = match auth::web_account_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    if !session.account.is_admin() {
        return Redirect::to(&format!("/accounts/{}", session.account.id)).into_response();
    }
    match state
        .accounts
        .list(session.account.actor(), AccountFilter::default())
        .await
    {
        Ok(accounts) => {
            Html(fornax_web::accounts_page(&session.context, &accounts, None)).into_response()
        }
        Err(error) => auth::web_error(error),
    }
}

pub async fn create_account_form(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<CreateAccountForm>,
) -> Response {
    let session = match auth::web_account_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    if !session.account.is_admin() {
        return auth::web_forbidden("只有全局管理员可以创建账户。");
    }
    match state
        .accounts
        .create(session.account.actor(), form.into_command())
        .await
    {
        Ok(account) => Redirect::to(&format!("/accounts/{}", account.id)).into_response(),
        Err(error) => accounts_error(&state, &session, error).await,
    }
}

async fn accounts_error(
    state: &AppState,
    session: &WebAccountSession,
    error: ServiceError,
) -> Response {
    let message = error.to_string();
    match state
        .accounts
        .list(session.account.actor(), AccountFilter::default())
        .await
    {
        Ok(accounts) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Html(fornax_web::accounts_page(
                &session.context,
                &accounts,
                Some(&message),
            )),
        )
            .into_response(),
        Err(_) => auth::web_error(error),
    }
}

pub async fn account_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Response {
    let session = match auth::web_account_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let can_manage = session.account.is_admin();
    if !can_manage && session.account.id != id {
        return auth::web_forbidden("只能查看自己的账户。");
    }
    match state.accounts.get(session.account.actor(), id).await {
        Ok(account) => Html(fornax_web::account_page(
            &session.context,
            &account,
            can_manage,
            None,
        ))
        .into_response(),
        Err(error) => auth::web_error(error),
    }
}

pub async fn update_account_form(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Form(form): Form<UpdateAccountForm>,
) -> Response {
    let session = match auth::web_account_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    if !session.account.is_admin() {
        return auth::web_forbidden("只有全局管理员可以修改账户。");
    }
    match state
        .accounts
        .update(session.account.actor(), form.into_command(id))
        .await
    {
        Ok(account) => Redirect::to(&format!("/accounts/{}", account.id)).into_response(),
        Err(error) => {
            let message = error.to_string();
            match state.accounts.get(session.account.actor(), id).await {
                Ok(account) => (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    Html(fornax_web::account_page(
                        &session.context,
                        &account,
                        true,
                        Some(&message),
                    )),
                )
                    .into_response(),
                Err(_) => auth::web_error(error),
            }
        }
    }
}

pub async fn list_accounts(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(_query): Query<Value>,
) -> Result<Json<Vec<fornax_domain::Account>>, ApiError> {
    let session = auth::api_account(&state, &headers).await?;
    let accounts = state
        .accounts
        .list(session.actor(), AccountFilter::default())
        .await?;
    Ok(Json(accounts))
}

pub async fn create_account(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<CreateAccountRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let session = auth::api_account(&state, &headers).await?;
    let account = state
        .accounts
        .create(session.actor(), body.into_command())
        .await?;
    Ok((StatusCode::CREATED, Json(account)))
}

pub async fn get_account(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<fornax_domain::Account>, ApiError> {
    let session = auth::api_account(&state, &headers).await?;
    Ok(Json(state.accounts.get(session.actor(), id).await?))
}

pub async fn update_account(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(body): Json<UpdateAccountRequest>,
) -> Result<Json<fornax_domain::Account>, ApiError> {
    let session = auth::api_account(&state, &headers).await?;
    Ok(Json(
        state
            .accounts
            .update(session.actor(), body.into_command(id))
            .await?,
    ))
}

// ---------------------------------------------------------------------------
// Projects
// ---------------------------------------------------------------------------

pub async fn projects_index(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let session = match auth::web_account_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let root_workflows = match state
        .projects
        .root_workflow_candidates(session.account.actor())
        .await
    {
        Ok(workflows) => workflows,
        Err(error) => return auth::web_error(error),
    };
    Html(fornax_web::projects_page(
        &session.context,
        &session.context.projects,
        &root_workflows,
        None,
    ))
    .into_response()
}

pub async fn create_project_form(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<CreateProjectForm>,
) -> Response {
    let session = match auth::web_account_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    match state
        .projects
        .create(session.account.actor(), form.into_command())
        .await
    {
        Ok(project) => {
            ensure_default_triggers(&state, project.id).await;
            Redirect::to(&format!("/projects/{}", project.id)).into_response()
        }
        Err(error) => project_form_error(&state, &session, error).await,
    }
}

async fn project_form_error(
    state: &AppState,
    session: &WebAccountSession,
    error: ServiceError,
) -> Response {
    let message = error.to_string();
    match state.projects.list_visible(session.account.actor()).await {
        Ok(projects) => {
            let root_workflows = state
                .projects
                .root_workflow_candidates(session.account.actor())
                .await
                .unwrap_or_default();
            let context = fornax_web::ConsoleContext::new(&session.account, &projects, None);
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                Html(fornax_web::projects_page(
                    &context,
                    &context.projects,
                    &root_workflows,
                    Some(&message),
                )),
            )
                .into_response()
        }
        Err(_) => auth::web_error(error),
    }
}

pub async fn select_project_form(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<SelectProjectForm>,
) -> Response {
    let session = match auth::web_account_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    if !session
        .projects
        .iter()
        .any(|project| project.id.to_string() == form.project.trim())
    {
        return Redirect::to("/projects").into_response();
    }
    let mut response = Redirect::to("/").into_response();
    if let Ok(value) =
        HeaderValue::from_str(&auth::project_cookie(&form.project, state.secure_cookies))
    {
        response.headers_mut().insert(header::SET_COOKIE, value);
    }
    response
}

pub async fn project_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Response {
    let session = match auth::web_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    match state.projects.detail(session.account.actor(), id).await {
        Ok(detail) => {
            if let Some(import) = state.git_import.as_ref()
                && let Ok(Some(status)) = import.status(id).await
                && !status.ready()
            {
                return Html(fornax_web::project_git_import_page(
                    &session.context,
                    &detail.project,
                    &status.state,
                    status.progress,
                    &status.detail,
                    &status.error,
                ))
                .into_response();
            }
            let members = member_infos(&detail);
            let triggers = state
                .triggers
                .list(session.account.actor(), id)
                .await
                .unwrap_or_default();
            let quality = state.quality.get(id).await.unwrap_or_default();
            Html(fornax_web::project_page(
                &session.context,
                &detail.project,
                &members,
                &triggers,
                &quality,
                account_can_manage(&session.account, &detail.project),
                None,
            ))
            .into_response()
        }
        Err(error) => auth::web_error(error),
    }
}

#[derive(Debug, serde::Deserialize, Default)]
pub struct ArcheQuery {
    #[serde(default)]
    pub branch: Option<String>,
}

#[derive(Debug, serde::Deserialize)]
pub struct ArcheSectionQuery {
    #[serde(default)]
    pub branch: Option<String>,
    pub qname: String,
}

fn requested_arche_branch(project: &Project, query: &ArcheQuery) -> String {
    query
        .branch
        .as_deref()
        .map(str::trim)
        .filter(|branch| !branch.is_empty())
        .unwrap_or(project.arche_branch.as_str())
        .to_string()
}

pub async fn arche_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Query(query): Query<ArcheQuery>,
) -> Response {
    let session = match auth::web_account_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let Some(project) = session_project(&session, id) else {
        return (
            StatusCode::NOT_FOUND,
            Html(fornax_web::not_found_page(&session.context)),
        )
            .into_response();
    };
    let access = &state.arche;
    let branches = access.branches(&project).await.unwrap_or_default();
    let mut branch = requested_arche_branch(&project, &query);
    if !branches.iter().any(|candidate| candidate == &branch) {
        branch = project.arche_branch.clone();
    }
    match access.overview(&project, &branch).await {
        Ok(overview) => Html(fornax_web::arche_page(
            &session.context,
            &project,
            &overview,
            &branches,
            &branch,
        ))
        .into_response(),
        Err(error) => Html(fornax_web::arche_unavailable_page(
            &session.context,
            &project,
            &error,
        ))
        .into_response(),
    }
}

pub async fn arche_image(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, hash)): Path<(Uuid, String)>,
) -> Response {
    let session = match auth::web_account_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let Some(project) = session_project(&session, id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match state.arche.image(&project, &hash).await {
        Ok((media_type, bytes)) => {
            let media_type = if media_type.eq_ignore_ascii_case("image/png")
                || media_type.eq_ignore_ascii_case("image/jpeg")
            {
                media_type
            } else {
                "application/octet-stream".to_string()
            };
            let mut response = HeaderMap::new();
            response.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_str(&media_type)
                    .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
            );
            response.insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, no-store"),
            );
            response.insert(
                HeaderName::from_static("x-content-type-options"),
                HeaderValue::from_static("nosniff"),
            );
            (response, bytes).into_response()
        }
        Err(error) => (StatusCode::NOT_FOUND, error).into_response(),
    }
}

pub async fn arche_tree(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Query(query): Query<ArcheQuery>,
) -> Response {
    let session = match auth::web_account_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let Some(project) = session_project(&session, id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "项目不存在" })),
        )
            .into_response();
    };
    let access = &state.arche;
    let branch = requested_arche_branch(&project, &query);
    match access.overview(&project, &branch).await {
        Ok(overview) => Json(overview).into_response(),
        Err(error) => (StatusCode::BAD_REQUEST, Json(json!({ "error": error }))).into_response(),
    }
}

pub async fn arche_element(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, hash)): Path<(Uuid, String)>,
    Query(query): Query<ArcheQuery>,
) -> Response {
    let session = match auth::web_account_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let Some(project) = session_project(&session, id) else {
        return (
            StatusCode::NOT_FOUND,
            Html(fornax_web::not_found_page(&session.context)),
        )
            .into_response();
    };
    let access = &state.arche;
    let branch = requested_arche_branch(&project, &query);
    let source_url = format!("/projects/{id}/arche/elements/{hash}/source?branch={branch}");
    match access.element(&project, &hash, &branch).await {
        Ok(detail) => Html(fornax_web::arche_element(&detail, &source_url)).into_response(),
        Err(error) => Html(fornax_web::arche_element_error(&error)).into_response(),
    }
}

pub async fn arche_element_section(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, hash)): Path<(Uuid, String)>,
    Query(query): Query<ArcheSectionQuery>,
) -> Response {
    let session = match auth::web_account_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let Some(project) = session_project(&session, id) else {
        return (
            StatusCode::NOT_FOUND,
            Html(fornax_web::not_found_page(&session.context)),
        )
            .into_response();
    };
    let qname = query.qname.trim();
    if qname.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Html(fornax_web::arche_section_error("缺少章节 qname")),
        )
            .into_response();
    }
    let branch = requested_arche_branch(
        &project,
        &ArcheQuery {
            branch: query.branch,
        },
    );
    match state.arche.section(&project, &hash, &branch, qname).await {
        Ok(markdown) => Html(fornax_web::arche_section(&markdown)).into_response(),
        Err(error) => Html(fornax_web::arche_section_error(&error)).into_response(),
    }
}

pub async fn arche_element_source(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, hash)): Path<(Uuid, String)>,
    Query(query): Query<ArcheQuery>,
) -> Response {
    let session = match auth::web_account_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let Some(project) = session_project(&session, id) else {
        return (
            StatusCode::NOT_FOUND,
            Html(fornax_web::not_found_page(&session.context)),
        )
            .into_response();
    };
    let access = &state.arche;
    let branch = requested_arche_branch(&project, &query);
    match access.source(&project, &hash, &branch).await {
        Ok(source) => Html(fornax_web::arche_source(&source)).into_response(),
        Err(error) => Html(fornax_web::arche_source_error(&error)).into_response(),
    }
}

// ---------------------------------------------------------------------------
// Arche merge requests
// ---------------------------------------------------------------------------

fn merge_request_viewer(account: &fornax_domain::Account) -> TaskViewer {
    if account.is_admin() {
        TaskViewer::manager(account.id)
    } else {
        TaskViewer::member(account.id)
    }
}

/// Resolve the project and require a role that may write to it.
///
/// The JSON endpoints used to check only that the project was visible, so a
/// `Viewer` could create merge requests, post checks, approve and even merge.
async fn project_for_write(
    state: &AppState,
    account: &fornax_domain::Account,
    project_id: Uuid,
) -> Result<Project, ApiError> {
    // Authorization needs the project row and its member roles, not the page a project
    // detail response assembles: asking `detail` here read one account per member on every
    // write request and threw the result away.
    let project = state.projects.get(account.actor(), project_id).await?;
    if !can_contribute_to_project(account, &project) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "forbidden",
            "project role does not allow contributions",
        ));
    }
    Ok(project)
}

/// Whether the account may contribute to the project; delegates to the shared judgement in
/// `auth`, so form handlers and sessions cannot disagree.
fn can_contribute_to_project(account: &fornax_domain::Account, project: &Project) -> bool {
    auth::can_contribute(account, project)
}

pub async fn merge_requests_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Response {
    let session = match auth::web_account_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let Some(project) = session_project(&session, id) else {
        return (
            StatusCode::NOT_FOUND,
            Html(fornax_web::not_found_page(&session.context)),
        )
            .into_response();
    };
    let viewer = merge_request_viewer(&session.account);
    let requests = match state.merge_requests.list(&project, viewer).await {
        Ok(requests) => requests,
        Err(error) => return auth::web_error(error),
    };
    let branches = state
        .merge_requests
        .branches(&project)
        .await
        .unwrap_or_default();
    Html(fornax_web::merge_requests_page(
        &session.context,
        &project,
        &requests,
        &branches,
        None,
    ))
    .into_response()
}

pub async fn create_merge_request_form(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Form(form): Form<CreateMergeRequestRequest>,
) -> Response {
    let session = match auth::web_account_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let Some(project) = session_project(&session, id) else {
        return (
            StatusCode::NOT_FOUND,
            Html(fornax_web::not_found_page(&session.context)),
        )
            .into_response();
    };
    if !can_contribute_to_project(&session.account, &project) {
        return auth::web_forbidden("当前项目角色不能创建合并请求。");
    }
    match state
        .merge_requests
        .create(&project, session.account.id, form.into_command())
        .await
    {
        Ok(view) => Redirect::to(&format!(
            "/projects/{}/merge-requests/{}",
            project.id, view.merge_request.id
        ))
        .into_response(),
        Err(ServiceError::Validation(message) | ServiceError::Forbidden(message)) => {
            let viewer = merge_request_viewer(&session.account);
            let requests = state
                .merge_requests
                .list(&project, viewer)
                .await
                .unwrap_or_default();
            let branches = state
                .merge_requests
                .branches(&project)
                .await
                .unwrap_or_default();
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                Html(fornax_web::merge_requests_page(
                    &session.context,
                    &project,
                    &requests,
                    &branches,
                    Some(&message),
                )),
            )
                .into_response()
        }
        Err(error) => auth::web_error(error),
    }
}

pub async fn merge_request_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, merge_request_id)): Path<(Uuid, Uuid)>,
) -> Response {
    let session = match auth::web_account_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let Some(project) = session_project(&session, id) else {
        return (
            StatusCode::NOT_FOUND,
            Html(fornax_web::not_found_page(&session.context)),
        )
            .into_response();
    };
    match state
        .merge_requests
        .review(
            &project,
            merge_request_id,
            merge_request_viewer(&session.account),
        )
        .await
    {
        Ok(review) => Html(fornax_web::merge_request_page(
            &session.context,
            &project,
            &review,
        ))
        .into_response(),
        Err(ServiceError::NotFound { .. } | ServiceError::NotFoundNamed { .. }) => (
            StatusCode::NOT_FOUND,
            Html(fornax_web::not_found_page(&session.context)),
        )
            .into_response(),
        Err(error) => auth::web_error(error),
    }
}

pub async fn merge_request_changes(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, merge_request_id)): Path<(Uuid, Uuid)>,
) -> Response {
    let session = match auth::web_account_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let Some(project) = session_project(&session, id) else {
        return (
            StatusCode::NOT_FOUND,
            Html(fornax_web::not_found_page(&session.context)),
        )
            .into_response();
    };
    match state
        .merge_requests
        .get(
            &project,
            merge_request_id,
            merge_request_viewer(&session.account),
        )
        .await
    {
        Ok(detail) => Html(fornax_web::merge_request_changes(&detail)).into_response(),
        Err(ServiceError::NotFound { .. } | ServiceError::NotFoundNamed { .. }) => (
            StatusCode::NOT_FOUND,
            Html(fornax_web::not_found_page(&session.context)),
        )
            .into_response(),
        Err(error) => auth::web_error(error),
    }
}

pub async fn merge_request_comment_form(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, merge_request_id)): Path<(Uuid, Uuid)>,
    Form(form): Form<MergeRequestCommentForm>,
) -> Response {
    let session = match auth::web_account_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let Some(project) = session_project(&session, id) else {
        return (
            StatusCode::NOT_FOUND,
            Html(fornax_web::not_found_page(&session.context)),
        )
            .into_response();
    };
    if !can_contribute_to_project(&session.account, &project) {
        return auth::web_forbidden("当前项目角色不能评论合并请求。");
    }
    let request = match state
        .merge_requests
        .load(project.id, merge_request_id)
        .await
    {
        Ok(request) => request,
        Err(error) => return auth::web_error(error),
    };
    match state
        .tasks
        .add_comment(
            project.id,
            request.task_id,
            session.account.id,
            form.body,
            merge_request_viewer(&session.account),
        )
        .await
    {
        Ok(_) => Redirect::to(&format!(
            "/projects/{}/merge-requests/{merge_request_id}",
            project.id
        ))
        .into_response(),
        Err(error) => auth::web_error(error),
    }
}

pub async fn approve_merge_request_form(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, merge_request_id)): Path<(Uuid, Uuid)>,
) -> Response {
    let session = match auth::web_account_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let Some(project) = session_project(&session, id) else {
        return (
            StatusCode::NOT_FOUND,
            Html(fornax_web::not_found_page(&session.context)),
        )
            .into_response();
    };
    if let Err(error) = state
        .merge_requests
        .approve(&project, merge_request_id, session.account.id)
        .await
    {
        return auth::web_error(error);
    }
    Redirect::to(&format!(
        "/projects/{}/merge-requests/{merge_request_id}",
        project.id
    ))
    .into_response()
}

pub async fn merge_request_operation_form(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, merge_request_id)): Path<(Uuid, Uuid)>,
    Form(form): Form<MergeRequestOperationForm>,
) -> Response {
    let session = match auth::web_account_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let Some(project) = session_project(&session, id) else {
        return (
            StatusCode::NOT_FOUND,
            Html(fornax_web::not_found_page(&session.context)),
        )
            .into_response();
    };
    let operation = form.operation.trim();
    let operation_name = operation
        .rsplit_once(':')
        .map(|(_, name)| name)
        .unwrap_or(operation);
    if operation_name == "approved" || operation_name == "review_approved" {
        return auth::web_forbidden("请使用合并请求页面的批准按钮，以便记录审批的设计内容摘要。");
    }
    if operation_name == "merge" {
        match state
            .merge_requests
            .merge(&project, merge_request_id, session.account.id)
            .await
        {
            Ok(_) => {}
            Err(error) => return auth::web_error(error),
        }
    } else {
        let request = match state
            .merge_requests
            .load(project.id, merge_request_id)
            .await
        {
            Ok(request) => request,
            Err(error) => return auth::web_error(error),
        };
        let idempotency = form
            .idempotency_key
            .as_deref()
            .map(str::trim)
            .filter(|key| !key.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("arche-mr:{merge_request_id}:{operation}"));
        if let Err(error) = state
            .tasks
            .send_operation(
                project.id,
                request.task_id,
                session.account.id,
                OperationName::new(operation),
                idempotency,
            )
            .await
        {
            return auth::web_error(error);
        }
    }
    Redirect::to(&format!(
        "/projects/{}/merge-requests/{merge_request_id}",
        project.id
    ))
    .into_response()
}

pub async fn create_merge_request_for_task(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(task_id): Path<Uuid>,
    Json(body): Json<CreateMergeRequestRequest>,
) -> Result<(StatusCode, Json<fornax_domain::MergeRequestReview>), ApiError> {
    let session = task_api_session(&state, &headers, task_id).await?;
    let view = state
        .merge_requests
        .create_for_task(
            &session.project,
            task_id,
            session.account.id,
            body.into_command(),
        )
        .await?;
    Ok((StatusCode::CREATED, Json(view)))
}

pub async fn get_merge_request_for_task(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(task_id): Path<Uuid>,
) -> Result<Json<fornax_domain::MergeRequestReview>, ApiError> {
    let session = task_api_session(&state, &headers, task_id).await?;
    let review = state
        .merge_requests
        .for_task_review(
            &session.project,
            task_id,
            merge_request_viewer(&session.account),
        )
        .await?
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::NOT_FOUND,
                "not_found",
                "this task has no merge request",
            )
        })?;
    Ok(Json(review))
}

pub async fn delete_arche_branch(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(project_id): Path<Uuid>,
    Json(body): Json<DeleteArcheBranchRequest>,
) -> Result<StatusCode, ApiError> {
    let account = auth::api_account(&state, &headers).await?;
    let project = state.projects.get(account.actor(), project_id).await?;
    if !can_contribute_to_project(&account, &project) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "forbidden",
            "current project role cannot delete arche branches",
        ));
    }
    state
        .merge_requests
        .delete_branch(&project, body.branch.trim())
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn list_merge_requests(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(project_id): Path<Uuid>,
) -> Result<Json<Vec<fornax_domain::MergeRequestReview>>, ApiError> {
    let account = auth::api_account(&state, &headers).await?;
    let project = state.projects.get(account.actor(), project_id).await?;
    Ok(Json(
        state
            .merge_requests
            .list(&project, merge_request_viewer(&account))
            .await?,
    ))
}

pub async fn create_merge_request(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(project_id): Path<Uuid>,
    Json(body): Json<CreateMergeRequestRequest>,
) -> Result<(StatusCode, Json<fornax_domain::MergeRequestReview>), ApiError> {
    let account = auth::api_account(&state, &headers).await?;
    let project = state.projects.get(account.actor(), project_id).await?;
    if !can_contribute_to_project(&account, &project) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "forbidden",
            "current project role cannot create merge requests",
        ));
    }
    let view = state
        .merge_requests
        .create(&project, account.id, body.into_command())
        .await?;
    Ok((StatusCode::CREATED, Json(view)))
}

pub async fn get_merge_request(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((project_id, merge_request_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<fornax_domain::MergeRequestDetail>, ApiError> {
    let account = auth::api_account(&state, &headers).await?;
    let project = state.projects.get(account.actor(), project_id).await?;
    Ok(Json(
        state
            .merge_requests
            .get(&project, merge_request_id, merge_request_viewer(&account))
            .await?,
    ))
}

pub async fn approve_merge_request(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((project_id, merge_request_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<fornax_domain::MergeRequestReview>, ApiError> {
    let account = auth::api_account(&state, &headers).await?;
    let project = state.projects.get(account.actor(), project_id).await?;
    Ok(Json(
        state
            .merge_requests
            .approve(&project, merge_request_id, account.id)
            .await?,
    ))
}

pub async fn merge_merge_request(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((project_id, merge_request_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<fornax_domain::MergeRequestReview>, ApiError> {
    let account = auth::api_account(&state, &headers).await?;
    let project = state.projects.get(account.actor(), project_id).await?;
    Ok(Json(
        state
            .merge_requests
            .merge(&project, merge_request_id, account.id)
            .await?,
    ))
}

fn session_project(session: &WebAccountSession, id: Uuid) -> Option<Project> {
    session
        .projects
        .iter()
        .find(|project| project.id == id)
        .cloned()
}

/// Resolve a task's project from the task itself. Tasks never move between
/// projects, so task endpoints do not take a project header.
async fn task_api_session(
    state: &AppState,
    headers: &HeaderMap,
    task_id: Uuid,
) -> Result<ApiSession, ApiError> {
    let account = auth::api_account(state, headers).await?;
    let project_id = state.tasks.project_id(task_id).await?;
    let projects = state.projects.list_visible(account.actor()).await?;
    let project = projects
        .into_iter()
        .find(|project| project.id == project_id)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "not_found", "task not found"))?;
    let role = project.role_of(account.id);
    Ok(ApiSession {
        account,
        project,
        role,
    })
}

pub async fn update_project_form(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Form(form): Form<UpdateProjectForm>,
) -> Response {
    let session = match auth::web_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    match can_manage_project(&state, &session.account, id).await {
        Ok(true) => {}
        Ok(false) => {
            return auth::web_forbidden("只有项目 Owner 或全局管理员可以修改项目。");
        }
        Err(error) => return auth::web_error(error),
    }
    let reevaluate = form.skip_human_review;
    match state
        .projects
        .update(session.account.actor(), form.into_command(id))
        .await
    {
        Ok(_) => {
            if reevaluate && let Err(error) = state.tasks.reevaluate_project(id).await {
                tracing::warn!(project_id = %id, %error, "cannot re-evaluate project tasks");
            }
            Redirect::to(&format!("/projects/{id}")).into_response()
        }
        Err(error) => project_detail_error(&state, &session, id, error).await,
    }
}

async fn project_detail_error(
    state: &AppState,
    session: &WebSession,
    id: Uuid,
    error: ServiceError,
) -> Response {
    let message = error.to_string();
    match state.projects.detail(session.account.actor(), id).await {
        Ok(detail) => {
            if let Some(import) = state.git_import.as_ref()
                && let Ok(Some(status)) = import.status(id).await
                && !status.ready()
            {
                return Html(fornax_web::project_git_import_page(
                    &session.context,
                    &detail.project,
                    &status.state,
                    status.progress,
                    &status.detail,
                    &status.error,
                ))
                .into_response();
            }
            let members = member_infos(&detail);
            let triggers = state
                .triggers
                .list(session.account.actor(), id)
                .await
                .unwrap_or_default();
            let quality = state.quality.get(id).await.unwrap_or_default();
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                Html(fornax_web::project_page(
                    &session.context,
                    &detail.project,
                    &members,
                    &triggers,
                    &quality,
                    account_can_manage(&session.account, &detail.project),
                    Some(&message),
                )),
            )
                .into_response()
        }
        Err(_) => auth::web_error(error),
    }
}

pub async fn delete_project_form(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Response {
    let session = match auth::web_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    if let Err(response) = require_project_manager(
        &state,
        &session,
        id,
        "只有项目 Owner 或全局管理员可以删除项目。",
    )
    .await
    {
        return response;
    }
    let Some(purger) = state.project_purger.as_ref() else {
        return project_detail_error(
            &state,
            &session,
            id,
            fornax_app::ServiceError::Internal("项目清理服务不可用".to_string()),
        )
        .await;
    };
    match purger.purge(session.account.actor(), id).await {
        Ok(()) => {
            let mut response = Redirect::to("/projects").into_response();
            if session.project.id == id
                && let Ok(value) =
                    HeaderValue::from_str(&auth::clear_project_cookie(state.secure_cookies))
            {
                response.headers_mut().append(header::SET_COOKIE, value);
            }
            response
        }
        Err(error) => project_detail_error(&state, &session, id, error).await,
    }
}

pub async fn add_member_form(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Form(form): Form<AddMemberForm>,
) -> Response {
    let session = match auth::web_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    if let Err(response) = require_project_manager(
        &state,
        &session,
        id,
        "只有项目 Owner 或全局管理员可以添加成员。",
    )
    .await
    {
        return response;
    }
    match state
        .projects
        .add_member_by_handle(session.account.actor(), form.into_command(id))
        .await
    {
        Ok(_) => Redirect::to(&format!("/projects/{id}")).into_response(),
        Err(error) => project_detail_error(&state, &session, id, error).await,
    }
}

pub async fn set_member_role_form(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, account_id)): Path<(Uuid, Uuid)>,
    Form(form): Form<MemberRoleForm>,
) -> Response {
    let session = match auth::web_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    if let Err(response) = require_project_manager(
        &state,
        &session,
        id,
        "只有项目 Owner 或全局管理员可以修改成员角色。",
    )
    .await
    {
        return response;
    }
    match state
        .projects
        .set_member_role(session.account.actor(), form.into_command(id, account_id))
        .await
    {
        Ok(_) => Redirect::to(&format!("/projects/{id}")).into_response(),
        Err(error) => project_detail_error(&state, &session, id, error).await,
    }
}

pub async fn remove_member_form(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, account_id)): Path<(Uuid, Uuid)>,
) -> Response {
    let session = match auth::web_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    if let Err(response) = require_project_manager(
        &state,
        &session,
        id,
        "只有项目 Owner 或全局管理员可以移除成员。",
    )
    .await
    {
        return response;
    }
    match state
        .projects
        .remove_member(
            session.account.actor(),
            RemoveProjectMember {
                project_id: id,
                account_id,
            },
        )
        .await
    {
        Ok(_) => Redirect::to(&format!("/projects/{id}")).into_response(),
        Err(error) => project_detail_error(&state, &session, id, error).await,
    }
}

pub async fn list_projects(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<Project>>, ApiError> {
    let session = auth::api_account(&state, &headers).await?;
    Ok(Json(state.projects.list_visible(session.actor()).await?))
}

pub async fn create_project(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<CreateProjectRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let session = auth::api_account(&state, &headers).await?;
    let project = state
        .projects
        .create(session.actor(), body.into_command())
        .await?;
    ensure_default_triggers(&state, project.id).await;
    Ok((StatusCode::CREATED, Json(project)))
}

async fn ensure_default_triggers(state: &AppState, project_id: Uuid) {
    if let Err(error) = state.triggers.ensure_code_optimization(project_id).await {
        tracing::warn!(project_id = %project_id, %error, "cannot create default code-optimization trigger");
    }
}

pub async fn get_project(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<ProjectDetail>, ApiError> {
    let session = auth::api_account(&state, &headers).await?;
    Ok(Json(state.projects.detail(session.actor(), id).await?))
}

#[derive(Debug, serde::Deserialize)]
pub struct QualityQuery {
    #[serde(default)]
    pub include_changes: bool,
}

#[derive(Debug, serde::Deserialize)]
pub struct RaiseQualityRequest {
    pub stage: String,
    pub level: u8,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub evidence: String,
    #[serde(default)]
    pub allow_decrease: bool,
}

pub async fn raise_project_quality(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(body): Json<RaiseQualityRequest>,
) -> Result<Json<fornax_domain::ProjectQuality>, ApiError> {
    let session = auth::api_account(&state, &headers).await?;
    // Writing a level is a contribution, like every other project write: this endpoint only
    // checked that the project is visible, so a Viewer - a read-only member - could raise or
    // (with `allow_decrease`) overwrite any stage level, and the row it wrote became an audit
    // entry in `project_quality_history`. The web form (`set_project_quality_form`) has always
    // required a project manager; both entries answer the same rule now.
    project_for_write(&state, &session, id).await?;
    let stage = fornax_domain::QualityStage::parse(&body.stage).ok_or_else(|| {
        ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_quality_stage",
            format!("unknown quality stage {}", body.stage),
        )
    })?;
    let quality = if body.allow_decrease {
        state
            .quality
            .set(id, stage, body.level, &body.source, &body.evidence)
            .await?
    } else {
        state
            .quality
            .raise(id, stage, body.level, &body.source, &body.evidence)
            .await?
    };
    Ok(Json(quality))
}

pub async fn get_project_quality(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Query(query): Query<QualityQuery>,
) -> Result<Json<Value>, ApiError> {
    let session = auth::api_account(&state, &headers).await?;
    // Reuse the project detail check so callers only read projects they belong to.
    let _ = state.projects.detail(session.actor(), id).await?;
    let quality = state.quality.get(id).await?;
    let changes = if query.include_changes {
        Some(state.quality.history(id).await?)
    } else {
        None
    };
    Ok(Json(json!({ "quality": quality, "changes": changes })))
}

#[derive(Debug, serde::Deserialize)]
pub struct SetProjectQualityForm {
    pub stage: String,
    pub level: u8,
    #[serde(default)]
    pub evidence: String,
}

pub async fn set_project_quality_form(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Form(form): Form<SetProjectQualityForm>,
) -> Response {
    let session = match auth::web_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    if let Err(response) = require_project_manager(
        &state,
        &session,
        id,
        "只有项目 Owner 或全局管理员可以调整质量等级。",
    )
    .await
    {
        return response;
    }
    let Some(stage) = fornax_domain::QualityStage::parse(form.stage.trim()) else {
        return project_detail_error(
            &state,
            &session,
            id,
            fornax_app::ServiceError::Validation(format!("未知的质量阶段 {}", form.stage.trim())),
        )
        .await;
    };
    if form.level > fornax_domain::MAX_STORED_LEVEL {
        return project_detail_error(
            &state,
            &session,
            id,
            fornax_app::ServiceError::Validation(format!(
                "质量等级必须在 L1..L{} 之间",
                fornax_domain::MAX_STORED_LEVEL + 1
            )),
        )
        .await;
    }
    let note = form.evidence.trim();
    let evidence = if note.is_empty() {
        format!("{} 手动调整", session.account.handle)
    } else {
        format!("{}（{} 手动调整）", note, session.account.handle)
    };
    match state
        .quality
        .set(id, stage, form.level, "manual", &evidence)
        .await
    {
        Ok(_) => Redirect::to(&format!("/projects/{id}")).into_response(),
        Err(error) => project_detail_error(&state, &session, id, error).await,
    }
}

pub async fn update_project(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(body): Json<UpdateProjectRequest>,
) -> Result<Json<Project>, ApiError> {
    let session = auth::api_account(&state, &headers).await?;
    let reevaluate = body.skip_human_review == Some(true);
    let project = state
        .projects
        .update(session.actor(), body.into_command(id))
        .await?;
    if reevaluate && let Err(error) = state.tasks.reevaluate_project(id).await {
        tracing::warn!(project_id = %id, %error, "cannot re-evaluate project tasks");
    }
    Ok(Json(project))
}

pub async fn delete_project(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    let session = auth::api_account(&state, &headers).await?;
    let Some(purger) = state.project_purger.as_ref() else {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "project_purge_unavailable",
            "项目清理服务不可用",
        ));
    };
    purger.purge(session.actor(), id).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn add_project_member(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(body): Json<AddMemberRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let session = auth::api_account(&state, &headers).await?;
    let project = state
        .projects
        .add_member_by_handle(session.actor(), body.into_command(id))
        .await?;
    Ok((StatusCode::CREATED, Json(project)))
}

pub async fn set_project_member_role(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, account_id)): Path<(Uuid, Uuid)>,
    Json(body): Json<SetMemberRoleRequest>,
) -> Result<Json<Project>, ApiError> {
    let session = auth::api_account(&state, &headers).await?;
    Ok(Json(
        state
            .projects
            .set_member_role(session.actor(), body.into_command(id, account_id))
            .await?,
    ))
}

pub async fn remove_project_member(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, account_id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, ApiError> {
    let session = auth::api_account(&state, &headers).await?;
    state
        .projects
        .remove_member(
            session.actor(),
            RemoveProjectMember {
                project_id: id,
                account_id,
            },
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn set_project_member_identity(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, identity)): Path<(Uuid, String)>,
    Json(body): Json<SetMemberIdentityRequest>,
) -> Result<Json<Project>, ApiError> {
    let session = auth::api_account(&state, &headers).await?;
    Ok(Json(
        state
            .projects
            .set_member_identity(session.actor(), body.into_command(id, identity))
            .await?,
    ))
}

async fn can_manage_project(
    state: &AppState,
    account: &fornax_domain::Account,
    project_id: Uuid,
) -> Result<bool, ServiceError> {
    if account.is_admin() {
        return Ok(true);
    }
    let project = state.projects.get(account.actor(), project_id).await?;
    Ok(auth::can_manage_members(account, &project))
}

async fn require_project_manager(
    state: &AppState,
    session: &WebSession,
    project_id: Uuid,
    message: &str,
) -> Result<(), Response> {
    match can_manage_project(state, &session.account, project_id).await {
        Ok(true) => Ok(()),
        Ok(false) => Err(auth::web_forbidden(message)),
        Err(error) => Err(auth::web_error(error)),
    }
}

/// Delegates to the shared judgement in `auth`, so form handlers and sessions agree.
fn account_can_manage(account: &fornax_domain::Account, project: &Project) -> bool {
    auth::can_manage_members(account, project)
}

fn member_infos(detail: &ProjectDetail) -> Vec<MemberInfo> {
    detail
        .members
        .iter()
        .map(|member| MemberInfo {
            account_id: member.account_id.to_string(),
            handle: member.handle.clone(),
            display_name: member.display_name.clone(),
            kind: member.kind,
            status: member.status,
            role: member.role,
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Triggers and inspections
// ---------------------------------------------------------------------------

pub async fn list_triggers(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(project_id): Path<Uuid>,
) -> Result<Json<Vec<fornax_domain::Trigger>>, ApiError> {
    let session = auth::api_session(&state, &headers).await?;
    Ok(Json(
        state
            .triggers
            .list(session.account.actor(), project_id)
            .await?,
    ))
}

pub async fn create_trigger(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(project_id): Path<Uuid>,
    Json(body): Json<CreateTriggerRequest>,
) -> Result<(StatusCode, Json<fornax_domain::Trigger>), ApiError> {
    let session = auth::api_session(&state, &headers).await?;
    let title = body.title_template.unwrap_or_else(|| body.name.clone());
    let trigger = state
        .triggers
        .create(
            session.account.actor(),
            CreateTrigger {
                project_id,
                name: body.name,
                description: body.description,
                workflow_id: body.workflow_id,
                input: body.input,
                schedule: body.schedule,
                title_template: title,
                description_template: body.description_template.unwrap_or_default(),
                created_by_id: session.account.id,
            },
        )
        .await?;
    Ok((StatusCode::CREATED, Json(trigger)))
}

pub async fn update_trigger(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((project_id, trigger_id)): Path<(Uuid, Uuid)>,
    Json(body): Json<UpdateTriggerRequest>,
) -> Result<Json<fornax_domain::Trigger>, ApiError> {
    let session = auth::api_session(&state, &headers).await?;
    Ok(Json(
        state
            .triggers
            .update(
                session.account.actor(),
                UpdateTrigger {
                    project_id,
                    id: trigger_id,
                    name: body.name,
                    description: body.description,
                    input: body.input,
                    schedule: body.schedule,
                    title_template: body.title_template,
                    description_template: body.description_template,
                    enabled: body.enabled,
                },
            )
            .await?,
    ))
}

pub async fn delete_trigger(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((project_id, trigger_id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, ApiError> {
    let session = auth::api_session(&state, &headers).await?;
    state
        .triggers
        .delete(session.account.actor(), project_id, trigger_id)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn run_trigger(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((project_id, trigger_id)): Path<(Uuid, Uuid)>,
) -> Result<(StatusCode, Json<fornax_domain::TriggerRun>), ApiError> {
    let session = auth::api_session(&state, &headers).await?;
    let run = state
        .triggers
        .run(session.account.actor(), project_id, trigger_id)
        .await?;
    Ok((StatusCode::CREATED, Json(run)))
}

pub async fn list_trigger_runs(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((project_id, trigger_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<Vec<fornax_domain::TriggerRun>>, ApiError> {
    let session = auth::api_session(&state, &headers).await?;
    Ok(Json(
        state
            .triggers
            .runs(session.account.actor(), project_id, trigger_id)
            .await?,
    ))
}

pub async fn create_trigger_form(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(project_id): Path<Uuid>,
    Form(form): Form<CreateTriggerForm>,
) -> Response {
    let session = match auth::web_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let project = match state
        .projects
        .get(session.account.actor(), project_id)
        .await
    {
        Ok(project) => project,
        Err(error) => return auth::web_error(error),
    };
    if !can_contribute_to_project(&session.account, &project) {
        return auth::web_forbidden("当前项目角色不能创建触发器。");
    }
    let input = if form.scope.trim().is_empty() {
        json!({})
    } else {
        json!({ "scope": form.scope.trim() })
    };
    match state
        .triggers
        .create(
            session.account.actor(),
            CreateTrigger {
                project_id,
                name: form.name.clone(),
                description: String::new(),
                workflow_id: form.workflow_id,
                input,
                schedule: form.schedule,
                title_template: form.name,
                description_template: "由触发器 {trigger} 启动。".to_string(),
                created_by_id: session.account.id,
            },
        )
        .await
    {
        Ok(_) => Redirect::to(&format!("/projects/{project_id}")).into_response(),
        Err(error) => auth::web_error(error),
    }
}

pub async fn run_trigger_form(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((project_id, trigger_id)): Path<(Uuid, Uuid)>,
) -> Response {
    let session = match auth::web_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    match state
        .triggers
        .run(session.account.actor(), project_id, trigger_id)
        .await
    {
        Ok(run) => Redirect::to(&format!("/tasks/{}", run.task_id)).into_response(),
        Err(error) => auth::web_error(error),
    }
}

pub async fn toggle_trigger_form(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((project_id, trigger_id)): Path<(Uuid, Uuid)>,
) -> Response {
    let session = match auth::web_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let trigger = match state
        .triggers
        .get(session.account.actor(), project_id, trigger_id)
        .await
    {
        Ok(Some(trigger)) => trigger,
        Ok(None) => return auth::web_error(ServiceError::not_found("trigger", trigger_id)),
        Err(error) => return auth::web_error(error),
    };
    match state
        .triggers
        .update(
            session.account.actor(),
            UpdateTrigger {
                project_id,
                id: trigger_id,
                name: None,
                description: None,
                input: None,
                schedule: None,
                title_template: None,
                description_template: None,
                enabled: Some(!trigger.enabled),
            },
        )
        .await
    {
        Ok(_) => Redirect::to(&format!("/projects/{project_id}")).into_response(),
        Err(error) => auth::web_error(error),
    }
}

pub async fn delete_trigger_form(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((project_id, trigger_id)): Path<(Uuid, Uuid)>,
) -> Response {
    let session = match auth::web_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    match state
        .triggers
        .delete(session.account.actor(), project_id, trigger_id)
        .await
    {
        Ok(()) => Redirect::to(&format!("/projects/{project_id}")).into_response(),
        Err(error) => auth::web_error(error),
    }
}

pub async fn create_inspection_form(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(project_id): Path<Uuid>,
    Form(form): Form<CreateInspectionForm>,
) -> Response {
    let session = match auth::web_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let project = match state
        .projects
        .get(session.account.actor(), project_id)
        .await
    {
        Ok(project) => project,
        Err(error) => return auth::web_error(error),
    };
    if !can_contribute_to_project(&session.account, &project) {
        return auth::web_forbidden("当前项目角色不能启动检查。");
    }
    let (workflow, title) = match form.kind.trim() {
        "style" => ("style_inspection", "代码风格检查"),
        "logic" => ("logic_inspection", "代码逻辑检查"),
        "cohesion" => ("cohesion_inspection", "逻辑聚合度检查"),
        "consistency" => ("consistency_inspection", "代码-设计一致性检查"),
        "design" => ("design_inspection", "设计检查"),
        _ => return auth::web_forbidden("未知的检查类型。"),
    };
    let scope = form.scope.trim().to_string();
    let description = if scope.is_empty() {
        format!("对项目执行{title}，检查现有代码/设计并把问题上报为 Issue。")
    } else {
        format!("对范围 {scope} 执行{title}，把问题上报为 Issue。")
    };
    match state
        .tasks
        .create_task(
            project_id,
            NewTask {
                parent_id: match project.root_task_id {
                    Some(parent_id) => parent_id,
                    None => return auth::web_forbidden("项目没有根任务。"),
                },
                workflow: workflow.to_string(),
                title: title.to_string(),
                description,
                input: json!({ "scope": scope }),
            },
            session.account.id,
        )
        .await
    {
        Ok(task) => Redirect::to(&format!("/tasks/{}", task.id)).into_response(),
        Err(error) => auth::web_error(error),
    }
}

pub async fn create_inspection(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(project_id): Path<Uuid>,
    Json(body): Json<CreateInspectionRequest>,
) -> Result<(StatusCode, Json<Task>), ApiError> {
    let session = auth::api_session(&state, &headers).await?;
    let project = state
        .projects
        .get(session.account.actor(), project_id)
        .await?;
    if !can_contribute_to_project(&session.account, &project) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "forbidden",
            "current project role cannot start inspections",
        ));
    }
    let (workflow, title) = match body.kind.trim() {
        "style" => ("style_inspection", "代码风格检查"),
        "logic" => ("logic_inspection", "代码逻辑检查"),
        "cohesion" => ("cohesion_inspection", "逻辑聚合度检查"),
        "consistency" => ("consistency_inspection", "代码-设计一致性检查"),
        "design" => ("design_inspection", "设计检查"),
        other => {
            return Err(ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "unknown_inspection",
                format!("unknown inspection kind: {other}"),
            ));
        }
    };
    let scope = body.scope.unwrap_or_default();
    let description = if scope.trim().is_empty() {
        format!("对项目执行{title}，检查现有代码/设计并把问题上报为 Issue。")
    } else {
        format!("对范围 {scope} 执行{title}，把问题上报为 Issue。")
    };
    let task = state
        .tasks
        .create_task(
            project_id,
            NewTask {
                parent_id: project.root_task_id.ok_or_else(|| {
                    ApiError::new(
                        StatusCode::UNPROCESSABLE_ENTITY,
                        "no_root_task",
                        "project has no root task",
                    )
                })?,
                workflow: workflow.to_string(),
                title: title.to_string(),
                description,
                input: json!({ "scope": scope }),
            },
            session.account.id,
        )
        .await?;
    Ok((StatusCode::CREATED, Json(task)))
}

// ---------------------------------------------------------------------------
// Issues
// ---------------------------------------------------------------------------

/// Serialize an Issue for the API, including the human-readable
/// `severity_label` next to the stored code.
fn issue_json(issue: &fornax_domain::Issue) -> Result<Value, ApiError> {
    issue.to_wire_value().map_err(|error| {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "issue_serialize",
            error.to_string(),
        )
    })
}

pub async fn create_issue(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<CreateIssueRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let session = auth::api_session(&state, &headers).await?;
    require_contribute(&session)?;
    let issue = state
        .issues
        .create(session.actor(), body.into_command(session.project.id))
        .await?;
    Ok((StatusCode::CREATED, Json(issue_json(&issue)?)))
}

pub async fn issue_triage_batch(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let session = auth::api_session(&state, &headers).await?;
    let issues = state
        .issues
        .list(
            session.project.id,
            IssueFilter {
                // The triage queue answers with the issues it read (`open_issues`) and with
                // the ones among them that still need triage, so a page would drop entries of
                // both lists; it stays the one read that asks for every matching issue.
                ..Default::default()
            },
        )
        .await?;
    let pending = issues
        .iter()
        .filter(|issue| issue.status == fornax_domain::IssueStatus::Open && issue.triage.is_none())
        .map(issue_json)
        .collect::<Result<Vec<_>, _>>()?;
    let open_issues = issues
        .iter()
        .map(issue_json)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Json(json!({
        "pending": pending,
        "open_issues": open_issues,
    })))
}

pub async fn get_issue(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, ApiError> {
    let session = auth::api_session(&state, &headers).await?;
    let issue = state.issues.get(session.project.id, id).await?;
    Ok(Json(issue_json(&issue)?))
}

/// How many issues `GET /api/v1/issues` returns when the caller does not ask for a size.
pub const DEFAULT_ISSUE_LIST_LIMIT: u32 = 50;
/// The most issues `GET /api/v1/issues` returns however large a `limit` it is asked for.
pub const MAX_ISSUE_LIST_LIMIT: u32 = 200;

pub async fn list_issues(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<IssueListQuery>,
) -> Result<Response, ApiError> {
    let session = auth::api_session(&state, &headers).await?;
    // `?project=<id>` used to be parsed and then never read: every request answered with
    // the session project's issues, so a caller that asked for another project either got
    // the wrong list (no filtering) or, for a project it cannot see, another project's data
    // instead of a 403/404. The parameter now selects the project and is checked against the
    // account's visible projects (`ProjectService::get` answers not-found/forbidden).
    let project_id = match query.project.as_deref() {
        Some(preferred) => {
            let id = Uuid::parse_str(preferred).map_err(|_| {
                ApiError::new(
                    StatusCode::BAD_REQUEST,
                    "invalid_project",
                    format!("project {preferred} is not a project id"),
                )
            })?;
            state.projects.get(session.account.actor(), id).await?.id
        }
        None => session.project.id,
    };
    // The listing is bounded the way the MCP tool's `list_issues` is, but the bound is part
    // of the query (`IssueFilter::limit`/`offset`) instead of a window over the answer: the
    // port used to return every matching issue and this handler kept the first page of it,
    // so one request was sized by the project's whole history. One extra row is asked for so
    // `x-fornax-truncated` still says whether the answer is a prefix - a caller can tell
    // "these are all of them" from "there are more" inside the same response shape.
    let limit = query
        .limit
        .unwrap_or(DEFAULT_ISSUE_LIST_LIMIT)
        .clamp(1, MAX_ISSUE_LIST_LIMIT) as usize;
    let virtual_in_process = query.status.as_deref() == Some("in_process");
    let status = match query.status.as_deref() {
        None => None,
        Some("in_process") => Some(fornax_domain::IssueStatus::Pooled),
        Some(value) => Some(
            serde_json::from_value::<fornax_domain::IssueStatus>(json!(value)).map_err(|_| {
                ApiError::new(
                    StatusCode::BAD_REQUEST,
                    "invalid_issue_status",
                    format!("unknown issue status {value}"),
                )
            })?,
        ),
    };
    let mut issues = state
        .issues
        .list(
            project_id,
            IssueFilter {
                status,
                kind: query.kind,
                source: query.source,
                assignee: query.assignee,
                pool: query.pool,
                text: query.text,
                limit: Some(limit + 1),
                offset: query.offset.map(|offset| offset as usize),
            },
        )
        .await?;
    let truncated = issues.len() > limit;
    issues.truncate(limit);
    // A bound Issue is not available for another task. `status=pooled` is the
    // scheduler's question ("what can be picked up?") and therefore excludes
    // them; `status=in_process` is the UI's question and keeps only them.
    let bound: std::collections::HashSet<Uuid> = state
        .task_relations
        .active_issue_ids(project_id)
        .await
        .unwrap_or_default()
        .into_iter()
        .collect();
    if virtual_in_process {
        issues.retain(|issue| bound.contains(&issue.id));
    } else if status == Some(fornax_domain::IssueStatus::Pooled) {
        issues.retain(|issue| !bound.contains(&issue.id));
    }
    let mut values = Vec::with_capacity(issues.len());
    for issue in issues {
        let in_process =
            bound.contains(&issue.id) && issue.status == fornax_domain::IssueStatus::Pooled;
        let mut value = issue_json(&issue)?;
        if in_process {
            value["status"] = json!("in_process");
        }
        values.push(value);
    }
    let mut response = Json(values).into_response();
    if truncated {
        response.headers_mut().insert(
            HeaderName::from_static("x-fornax-truncated"),
            HeaderValue::from_static("true"),
        );
    }
    Ok(response)
}

pub async fn comment_issue(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(body): Json<CommentIssueRequest>,
) -> Result<Json<Value>, ApiError> {
    let session = auth::api_session(&state, &headers).await?;
    require_contribute(&session)?;
    let issue = state
        .issues
        .comment(body.into_command(session.project.id, id, session.actor()))
        .await?;
    Ok(Json(issue_json(&issue)?))
}

pub async fn transition_issue(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(body): Json<TransitionIssueRequest>,
) -> Result<Json<Value>, ApiError> {
    let session = auth::api_session(&state, &headers).await?;
    let agent_may_advance = session.account.kind == fornax_domain::AccountKind::Agent
        && session.project.member(session.account.id).is_some();
    if !session.account.is_admin() && !session.can_dispose() && !agent_may_advance {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "forbidden",
            "only a project maintainer, administrator or project agent can transition issues",
        ));
    }
    let issue = state
        .issues
        .transition(body.into_command(session.project.id, id, session.actor()))
        .await?;
    Ok(Json(issue_json(&issue)?))
}

pub async fn triage_issue(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(body): Json<TriageIssueRequest>,
) -> Result<Json<Value>, ApiError> {
    let session = auth::api_session(&state, &headers).await?;
    require_contribute(&session)?;
    let issue = state
        .issues
        .set_triage(session.actor(), session.project.id, id, body.into_triage())
        .await?;
    Ok(Json(issue_json(&issue)?))
}

pub async fn new_issue_form(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let session = match auth::web_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    if !session.can_contribute() {
        return auth::web_forbidden("当前项目角色不允许创建议题。");
    }
    Html(fornax_web::new_issue_page(
        &session.context,
        &fornax_web::IssueFormValues::default(),
        None,
    ))
    .into_response()
}

pub async fn create_issue_form(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<CreateIssueForm>,
) -> Response {
    let session = match auth::web_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    if !session.can_contribute() {
        return auth::web_forbidden("当前项目角色不允许创建议题。");
    }
    let values = form.values();
    match state
        .issues
        .create(
            session.account.actor(),
            form.into_command(session.project.id),
        )
        .await
    {
        Ok(issue) => Redirect::to(&format!("/issues/{}", issue.id)).into_response(),
        Err(ServiceError::Validation(message)) | Err(ServiceError::Forbidden(message)) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Html(fornax_web::new_issue_page(
                &session.context,
                &values,
                Some(&message),
            )),
        )
            .into_response(),
        Err(error) => auth::web_error(error),
    }
}

pub async fn issue_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Response {
    let session = match auth::web_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    match state.issues.get(session.project.id, id).await {
        Ok(issue) => {
            let mut linked = Vec::new();
            if let Ok(relations) = state.task_relations.issue_tasks(id).await {
                for relation in relations {
                    if let Ok(task) = state
                        .tasks
                        .get(
                            session.project.id,
                            relation.task_id,
                            web_task_viewer(&session),
                        )
                        .await
                    {
                        linked.push(fornax_web::IssueLinkedTask {
                            id: relation.task_id.to_string(),
                            title: task.title,
                            workflow: task.workflow.as_str().to_string(),
                            stage: task
                                .stage
                                .as_ref()
                                .map(|stage| stage.as_str().to_string())
                                .unwrap_or_default(),
                            state: task.state.as_str().to_string(),
                            result: task
                                .result
                                .as_ref()
                                .map(|result| result.as_str().to_string())
                                .unwrap_or_default(),
                            active: relation.released_at.is_none(),
                        });
                    }
                }
            }
            Html(fornax_web::issue_page(&session.context, &issue, &linked)).into_response()
        }
        Err(ServiceError::NotFound { .. } | ServiceError::NotFoundNamed { .. }) => (
            StatusCode::NOT_FOUND,
            Html(fornax_web::not_found_page(&session.context)),
        )
            .into_response(),
        Err(error) => auth::web_error(error),
    }
}

pub async fn issue_state(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Response {
    let session = match auth::web_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    match state.issues.get(session.project.id, id).await {
        Ok(issue) => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
            format!("{}:{}", issue.version, issue.comments.len()),
        )
            .into_response(),
        Err(ServiceError::NotFound { .. } | ServiceError::NotFoundNamed { .. }) => {
            (StatusCode::NOT_FOUND, "not found").into_response()
        }
        Err(error) => auth::web_error(error),
    }
}

pub async fn comment_issue_form(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Form(form): Form<CommentIssueForm>,
) -> Response {
    let session = match auth::web_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    if !session.can_contribute() {
        return auth::web_forbidden("当前项目角色不允许评论议题。");
    }
    match state
        .issues
        .comment(form.into_command(session.project.id, id, session.actor()))
        .await
    {
        Ok(_) => Redirect::to(&format!("/issues/{id}")).into_response(),
        Err(error) => auth::web_error(error),
    }
}

pub async fn set_issue_severity_form(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Form(form): Form<SetIssueSeverityForm>,
) -> Response {
    let session = match auth::web_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    if !session.can_contribute() {
        return auth::web_forbidden("当前项目角色不允许修改议题严重度。");
    }
    let command = match form.into_command(session.project.id, id, session.actor()) {
        Ok(command) => command,
        Err(message) => return (StatusCode::UNPROCESSABLE_ENTITY, message).into_response(),
    };
    match state.issues.set_severity(command).await {
        Ok(_) => Redirect::to(&format!("/issues/{id}")).into_response(),
        Err(error) => auth::web_error(error),
    }
}

pub async fn transition_issue_form(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Form(form): Form<IssueTransitionForm>,
) -> Response {
    let session = match auth::web_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    if !session.can_dispose() {
        return auth::web_forbidden("当前项目角色不允许处置议题。");
    }
    let command = match form.into_command(session.project.id, id, session.actor()) {
        Ok(command) => command,
        Err(message) => return (StatusCode::UNPROCESSABLE_ENTITY, message).into_response(),
    };
    match state.issues.transition(command).await {
        Ok(_) => Redirect::to(&format!("/issues/{id}")).into_response(),
        Err(error) => auth::web_error(error),
    }
}

// ---------------------------------------------------------------------------
// Console pages
// ---------------------------------------------------------------------------

pub async fn index(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let session = match auth::web_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let issues = match state
        .issues
        .list(session.project.id, IssueFilter::default())
        .await
    {
        Ok(issues) => issues,
        Err(error) => return auth::web_error(error),
    };
    let tasks = match state
        .tasks
        .list(
            session.project.id,
            TaskFilter::default(),
            web_task_viewer(&session),
        )
        .await
    {
        Ok(tasks) => tasks,
        Err(error) => return auth::web_error(error),
    };
    Html(fornax_web::workbench(&session.context, &issues, &tasks)).into_response()
}

pub async fn issue_index(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let session = match auth::web_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    match state
        .issues
        .list(session.project.id, IssueFilter::default())
        .await
    {
        Ok(issues) => {
            let in_process: std::collections::BTreeSet<Uuid> = state
                .task_relations
                .active_issue_ids(session.project.id)
                .await
                .unwrap_or_default()
                .into_iter()
                .collect();
            Html(fornax_web::issue_dashboard(
                &session.context,
                &issues,
                &in_process,
            ))
            .into_response()
        }
        Err(error) => auth::web_error(error),
    }
}

pub async fn tasks_index(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<TaskListQuery>,
) -> Response {
    let session = match auth::web_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let selected = match query.state.as_deref() {
        None => "unfinished".to_string(),
        Some(value) if value.is_empty() || value == "all" => String::new(),
        Some(value) => value.to_string(),
    };
    let mut filter = match query.into_filter() {
        Ok(filter) => filter,
        Err(message) => return auth::web_error(ServiceError::Validation(message)),
    };
    if selected == "unfinished" {
        filter.unfinished = true;
    }
    let tasks = match state
        .tasks
        .list(session.project.id, filter, web_task_viewer(&session))
        .await
    {
        Ok(tasks) => tasks,
        Err(error) => return auth::web_error(error),
    };
    Html(fornax_web::tasks_page(&session.context, &tasks, &selected)).into_response()
}

pub async fn task_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Response {
    let session = match auth::web_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let task = match state
        .tasks
        .get(session.project.id, id, web_task_viewer(&session))
        .await
    {
        Ok(task) => task,
        Err(ServiceError::NotFound { .. } | ServiceError::NotFoundNamed { .. }) => {
            return (
                StatusCode::NOT_FOUND,
                Html(fornax_web::not_found_page(&session.context)),
            )
                .into_response();
        }
        Err(error) => return auth::web_error(error),
    };
    let mut issue_links = Vec::new();
    if let Ok(relations) = state.task_relations.task_issues(id).await {
        for relation in relations {
            if let Ok(issue) = state
                .issues
                .get(session.project.id, relation.issue_id)
                .await
            {
                issue_links.push(fornax_web::TaskIssueLink {
                    id: issue.id.to_string(),
                    title: issue.title.clone(),
                    state: issue.status.as_str().to_string(),
                    active: relation.released_at.is_none(),
                });
            }
        }
    }
    let mut comment_links = Vec::new();
    if let Ok(relations) = state.task_relations.task_comments(id).await {
        for relation in relations {
            if let Ok(comment) = state.code_comments.get(relation.comment_id).await {
                comment_links.push(fornax_web::TaskCommentLink {
                    id: comment.id.to_string(),
                    path: comment.path.clone(),
                    line: comment.line,
                    state: comment.state.as_str().to_string(),
                    active: relation.released_at.is_none(),
                });
            }
        }
    }
    Html(fornax_web::task_page(
        &session.context,
        &task,
        &issue_links,
        &comment_links,
    ))
    .into_response()
}

pub async fn send_task_operation_form(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Form(form): Form<TaskOperationForm>,
) -> Response {
    let session = match auth::web_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    if !session.can_contribute() {
        return auth::web_forbidden("当前项目角色不能执行任务操作。");
    }
    let task = match state
        .tasks
        .get(session.project.id, id, web_task_viewer(&session))
        .await
    {
        Ok(task) => task,
        Err(error) => return auth::web_error(error),
    };
    if task.project_id != session.project.id {
        return auth::web_error(ServiceError::not_found("task", id));
    }
    let operation = form.operation.trim();
    let operation_name = operation
        .rsplit_once(':')
        .map(|(_, name)| name)
        .unwrap_or(operation);
    let has_merge_request = state
        .merge_requests
        .has_merge_request(session.project.id, id)
        .await
        .unwrap_or(false);
    if operation_name == fornax_domain::ARCHE_MERGE_OPERATION {
        if !has_merge_request {
            return auth::web_forbidden("Arche 仓库的修改必须先创建合并请求，才能合并。");
        }
        return auth::web_forbidden(
            "这个任务有关联的合并请求，请从合并请求页面批准并合并，不能直接推进任务。",
        );
    }
    if has_merge_request && (operation_name == "approved" || operation_name == "review_approved") {
        return auth::web_forbidden(
            "这个任务有关联的合并请求，请从合并请求页面批准并记录设计内容摘要。",
        );
    }
    let idempotency = form
        .idempotency_key
        .as_deref()
        .map(str::trim)
        .filter(|key| !key.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            format!(
                "task-operation:{id}:{operation}:{}",
                OffsetDateTime::now_utc().unix_timestamp_nanos()
            )
        });
    if let Err(error) = state
        .tasks
        .send_stage_operation(
            session.project.id,
            id,
            session.account.id,
            OperationName::new(operation),
            idempotency,
        )
        .await
    {
        return auth::web_error(error);
    }
    Redirect::to(&format!("/tasks/{id}")).into_response()
}

pub async fn retry_task_form(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Response {
    task_recovery_form(state, headers, id, fornax_domain::RETRY_OPERATION).await
}

pub async fn abandon_task_form(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Response {
    task_recovery_form(state, headers, id, fornax_domain::ABANDON_OPERATION).await
}

async fn task_recovery_form(
    state: AppState,
    headers: HeaderMap,
    id: Uuid,
    operation: &str,
) -> Response {
    let session = match auth::web_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    if !session.can_dispose() {
        return auth::web_forbidden("当前项目角色不能重试或放弃任务。");
    }
    let task = match state
        .tasks
        .get(session.project.id, id, web_task_viewer(&session))
        .await
    {
        Ok(task) => task,
        Err(error) => return auth::web_error(error),
    };
    if task.project_id != session.project.id {
        return auth::web_error(ServiceError::not_found("task", id));
    }
    if let Err(error) = state
        .tasks
        .send_operation(
            session.project.id,
            id,
            session.account.id,
            OperationName::new(operation),
            format!(
                "{operation}:{id}:{}",
                OffsetDateTime::now_utc().unix_timestamp_nanos()
            ),
        )
        .await
    {
        return auth::web_error(error);
    }
    Redirect::to(&format!("/tasks/{id}")).into_response()
}

pub async fn tasks_state(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<TaskListQuery>,
) -> Response {
    let session = match auth::web_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let filter = match query.into_filter() {
        Ok(filter) => filter,
        Err(message) => return auth::web_error(ServiceError::Validation(message)),
    };
    let tasks = match state
        .tasks
        .list(session.project.id, filter, web_task_viewer(&session))
        .await
    {
        Ok(tasks) => tasks,
        Err(error) => return auth::web_error(error),
    };
    no_store(fornax_web::tasks_fingerprint(&tasks))
}

pub async fn task_state(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Response {
    let session = match auth::web_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let task = match state
        .tasks
        .get(session.project.id, id, web_task_viewer(&session))
        .await
    {
        Ok(task) => task,
        Err(error) => return auth::web_error(error),
    };
    no_store(fornax_web::task_fingerprint(&task))
}

fn no_store(body: String) -> Response {
    let mut response = Html(body).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn no_store_text(body: String) -> Response {
    let mut response = body.into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn web_task_viewer(session: &WebSession) -> TaskViewer {
    if session
        .role
        .is_some_and(|role| role >= ProjectRole::Maintainer)
    {
        TaskViewer::manager(session.account.id)
    } else {
        TaskViewer::member(session.account.id)
    }
}

// ---------------------------------------------------------------------------
// MCP
// ---------------------------------------------------------------------------

pub async fn mcp(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let session = match auth::api_session(&state, &headers).await {
        Ok(session) => session,
        Err(error) => return error.into_response(),
    };
    let actor = session.actor();
    let caller = fornax_api_mcp::Caller {
        actor: &actor,
        project_id: session.project.id,
        can_contribute: session.can_contribute(),
        can_dispose: session.can_dispose(),
    };
    let services = fornax_api_mcp::Services {
        issues: state.issues.as_ref(),
        workflows: state.workflows.as_ref(),
    };
    let response = fornax_api_mcp::handle(&services, &caller, body).await;
    if response.is_null() {
        StatusCode::ACCEPTED.into_response()
    } else {
        Json(response).into_response()
    }
}

fn require_contribute(session: &ApiSession) -> Result<(), ApiError> {
    if session.can_contribute() {
        Ok(())
    } else {
        Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "forbidden",
            "project role does not allow contributions",
        ))
    }
}

// ---------------------------------------------------------------------------
// Tasks
// ---------------------------------------------------------------------------

fn task_viewer(session: &ApiSession) -> TaskViewer {
    if session.can_manage_members() {
        TaskViewer::manager(session.account.id)
    } else {
        TaskViewer::member(session.account.id)
    }
}

pub async fn list_tasks(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<TaskListQuery>,
) -> Result<Json<Vec<fornax_domain::Task>>, ApiError> {
    let session = auth::api_session(&state, &headers).await?;
    let filter = query
        .into_filter()
        .map_err(|message| ApiError::new(StatusCode::BAD_REQUEST, "invalid_filter", message))?;
    Ok(Json(
        state
            .tasks
            .list(session.project.id, filter, task_viewer(&session))
            .await?,
    ))
}

pub async fn get_task(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<fornax_domain::Task>, ApiError> {
    let session = task_api_session(&state, &headers, id).await?;
    Ok(Json(
        state
            .tasks
            .get(session.project.id, id, task_viewer(&session))
            .await?,
    ))
}

#[derive(Debug, serde::Deserialize, Default)]
pub struct TaskRelationsRequest {
    #[serde(default)]
    pub issues: Vec<Uuid>,
    #[serde(default)]
    pub comments: Vec<Uuid>,
}

pub async fn task_relations(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, ApiError> {
    let session = task_api_session(&state, &headers, id).await?;
    state
        .tasks
        .get(session.project.id, id, task_viewer(&session))
        .await?;
    let mut issues = Vec::new();
    for relation in state.task_relations.task_issues(id).await? {
        if let Ok(issue) = state
            .issues
            .get(session.project.id, relation.issue_id)
            .await
        {
            issues.push(json!({ "relation": relation, "issue": issue_json(&issue)? }));
        }
    }
    let mut comments = Vec::new();
    for relation in state.task_relations.task_comments(id).await? {
        if let Ok(comment) = state.code_comments.get(relation.comment_id).await {
            comments.push(json!({ "relation": relation, "comment": comment }));
        }
    }
    Ok(Json(json!({ "issues": issues, "comments": comments })))
}

pub async fn bind_task_relations(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(body): Json<TaskRelationsRequest>,
) -> Result<Json<Value>, ApiError> {
    let session = task_api_session(&state, &headers, id).await?;
    state
        .tasks
        .get(session.project.id, id, task_viewer(&session))
        .await?;
    let issues = state.task_relations.bind_issues(id, &body.issues).await?;
    let comments = state
        .task_relations
        .bind_comments(id, &body.comments)
        .await?;
    Ok(Json(json!({ "issues": issues, "comments": comments })))
}

pub async fn unbind_task_relations(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(body): Json<TaskRelationsRequest>,
) -> Result<StatusCode, ApiError> {
    let session = task_api_session(&state, &headers, id).await?;
    state
        .tasks
        .get(session.project.id, id, task_viewer(&session))
        .await?;
    state.task_relations.unbind_issues(id, &body.issues).await?;
    state
        .task_relations
        .unbind_comments(id, &body.comments)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn bind_task_actor(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(body): Json<BindTaskActorRequest>,
) -> Result<StatusCode, ApiError> {
    let session = task_api_session(&state, &headers, id).await?;
    let agent_may_bind = session.account.kind == fornax_domain::AccountKind::Agent
        && session.project.member(session.account.id).is_some();
    if !session.account.is_admin() && !session.can_dispose() && !agent_may_bind {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "forbidden",
            "only a project maintainer, administrator or project agent can bind task actors",
        ));
    }
    let task = state
        .tasks
        .get(session.project.id, id, task_viewer(&session))
        .await?;
    let Some(role) = task.role_specs.iter().find(|role| role.name == body.role) else {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "unknown_role",
            format!("workflow does not declare role {}", body.role),
        ));
    };
    if role.kind != fornax_domain::RoleKind::Human {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "agent_role",
            "agent roles are bound through agent assignment, not human binding",
        ));
    }
    let detail = state
        .projects
        .detail(session.account.actor(), session.project.id)
        .await?;
    let member = detail
        .members
        .iter()
        .find(|member| member.account_id == body.account_id)
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "not_a_member",
                "the bound account is not a member of this project",
            )
        })?;
    if member.kind != fornax_domain::AccountKind::Human
        || member.status != fornax_domain::AccountStatus::Active
    {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "not_a_human",
            "human task roles require an active human project member",
        ));
    }
    if !detail
        .project
        .role_of(body.account_id)
        .is_some_and(ProjectRole::can_contribute)
    {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "viewer_cannot_approve",
            "human task roles require a project role that can contribute",
        ));
    }
    state
        .tasks
        .bind_actor(
            session.project.id,
            id,
            fornax_domain::RoleKey::new(body.role),
            body.account_id,
            session.account.id,
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn spawn_task_children(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(body): Json<SpawnChildTasksRequest>,
) -> Result<(StatusCode, Json<Vec<fornax_domain::Task>>), ApiError> {
    let session = task_api_session(&state, &headers, id).await?;
    let task = state
        .tasks
        .get(session.project.id, id, task_viewer(&session))
        .await?;
    let active = session.account.is_admin()
        || task
            .actors
            .iter()
            .any(|actor| actor.account_id == session.account.id && actor.active);
    if !active {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "forbidden",
            "only an active task actor or an administrator can spawn child tasks",
        ));
    }
    let tasks = body
        .tasks
        .into_iter()
        .map(|task| fornax_app::SpawnTask {
            workflow: task.workflow,
            title: task.title,
            description: task.description,
            depends_on: task.depends_on,
        })
        .collect();
    let children = state
        .tasks
        .spawn_children(
            session.project.id,
            id,
            tasks,
            body.sequential,
            session.account.id,
        )
        .await?;
    Ok((StatusCode::CREATED, Json(children)))
}

pub async fn create_follow_up_task(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(body): Json<FollowUpTaskRequest>,
) -> Result<(StatusCode, Json<fornax_domain::Task>), ApiError> {
    let session = task_api_session(&state, &headers, id).await?;
    let task = state
        .tasks
        .get(session.project.id, id, task_viewer(&session))
        .await?;
    let active = session.account.is_admin()
        || task
            .actors
            .iter()
            .any(|actor| actor.account_id == session.account.id && actor.active);
    if !active {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "forbidden",
            "only an active task actor or an administrator can create follow-up tasks",
        ));
    }
    if !matches!(
        body.workflow.as_str(),
        "design_baseline" | "design_correction" | "design"
    ) {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "unsupported_workflow",
            "the triage task can only create design follow-up tasks",
        ));
    }
    let root_id = session.project.root_task_id.ok_or_else(|| {
        ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "no_root_task",
            "project has no root task",
        )
    })?;
    let issue = state.issues.get(session.project.id, body.issue_id).await?;
    let mut input = if body.input.is_object() {
        body.input
    } else {
        json!({})
    };
    input["issue_id"] = json!(issue.id);
    let created = state
        .tasks
        .create_task_with_dependencies(
            session.project.id,
            NewTask {
                parent_id: root_id,
                workflow: body.workflow,
                title: body.title,
                description: body.description,
                input,
            },
            Vec::new(),
            session.account.id,
        )
        .await?;
    state
        .task_relations
        .bind_issues(created.id, &[issue.id])
        .await?;
    Ok((StatusCode::CREATED, Json(created)))
}

pub async fn send_task_operation(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(body): Json<TaskOperationRequest>,
) -> Result<StatusCode, ApiError> {
    let operation_name = body
        .operation
        .rsplit_once(':')
        .map(|(_, name)| name)
        .unwrap_or(body.operation.as_str());
    if fornax_domain::is_reserved_operation(operation_name) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "reserved_operation",
            "use the dedicated task endpoint for this operation",
        ));
    }
    if !body.operation.contains(':') {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid_operation",
            "operation must use the stage:operation form",
        ));
    }
    let session = task_api_session(&state, &headers, id).await?;
    let has_merge_request = state
        .merge_requests
        .has_merge_request(session.project.id, id)
        .await?;
    if operation_name == fornax_domain::ARCHE_MERGE_OPERATION {
        if !has_merge_request && session.account.kind == fornax_domain::AccountKind::Human {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "merge_request_required",
                "arche changes require a merge request before approval",
            ));
        }
        if has_merge_request {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "reserved_operation",
                "use the merge request merge endpoint so the branch is moved",
            ));
        }
    }
    if (operation_name == "approved" || operation_name == "review_approved") && has_merge_request {
        let task = state
            .tasks
            .get(session.project.id, id, task_viewer(&session))
            .await?;
        if matches!(
            task.stage.as_ref().map(|stage| stage.as_str()),
            Some("review" | "human_review")
        ) {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "reserved_operation",
                "use the merge request approve endpoint so the approved content digest is recorded",
            ));
        }
    }
    let task = state
        .tasks
        .get(session.project.id, id, task_viewer(&session))
        .await?;
    if task.workflow.as_str() == "design_change" {
        let stage = task.stage.as_ref().map(|stage| stage.as_str());
        if operation_name == "approved"
            && stage == Some("design_review")
            && !state
                .merge_requests
                .has_merge_request(session.project.id, id)
                .await?
        {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "merge_request_required",
                "create the design-change merge request before approving the review",
            ));
        }
        if operation_name == "merged" && stage == Some("merge") {
            let merged = state
                .merge_requests
                .for_task_review(&session.project, id, task_viewer(&session))
                .await?
                .is_some_and(|review| review.status == MergeRequestStatus::Merged);
            if !merged {
                return Err(ApiError::new(
                    StatusCode::BAD_REQUEST,
                    "merge_request_not_merged",
                    "merge the design-change MR through the merge request endpoint first",
                ));
            }
        }
    }
    state
        .tasks
        .send_stage_operation(
            session.project.id,
            id,
            session.account.id,
            OperationName::new(body.operation),
            body.idempotency_key,
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn retry_task(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    let session = task_api_session(&state, &headers, id).await?;
    if !session.account.is_admin() && !session.can_dispose() {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "forbidden",
            "only project maintainers can retry tasks",
        ));
    }
    state
        .tasks
        .send_operation(
            session.project.id,
            id,
            session.account.id,
            OperationName::new(fornax_domain::RETRY_OPERATION),
            format!(
                "retry:{id}:{}",
                OffsetDateTime::now_utc().unix_timestamp_nanos()
            ),
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn abandon_task(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    let session = task_api_session(&state, &headers, id).await?;
    if !session.account.is_admin() && !session.can_dispose() {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "forbidden",
            "only project maintainers can abandon tasks",
        ));
    }
    state
        .tasks
        .send_operation(
            session.project.id,
            id,
            session.account.id,
            OperationName::new(fornax_domain::ABANDON_OPERATION),
            format!(
                "abandon:{id}:{}",
                OffsetDateTime::now_utc().unix_timestamp_nanos()
            ),
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn start_task(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    let session = task_api_session(&state, &headers, id).await?;
    if session.account.role != AccountRole::Admin {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "forbidden",
            "only administrators can start tasks",
        ));
    }
    let task = state
        .tasks
        .get(session.project.id, id, task_viewer(&session))
        .await?;
    match task.dispatch_state {
        fornax_domain::TaskDispatchState::Ready => {}
        fornax_domain::TaskDispatchState::Running => return Ok(StatusCode::NO_CONTENT),
        fornax_domain::TaskDispatchState::Blocked
        | fornax_domain::TaskDispatchState::Failed
        | fornax_domain::TaskDispatchState::Closed => {
            return Err(ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "not_ready",
                "task is not Ready",
            ));
        }
    }
    let ready = state
        .agents
        .ready_tasks(session.account.actor(), Some(session.project.id))
        .await?;
    let Some(view) = ready.iter().find(|view| view.task_id == id) else {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "not_ready",
            "task is not a Ready dispatch candidate",
        ));
    };
    if view.roles.iter().any(|role| {
        role.kind == fornax_domain::RoleKind::Agent
            && role.agent.as_ref().is_none_or(|agent| !agent.enabled)
    }) {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "roles_unassigned",
            "assign every agent role before starting the task",
        ));
    }
    state
        .tasks
        .send_operation(
            session.project.id,
            id,
            session.account.id,
            OperationName::new(fornax_domain::START_OPERATION),
            // A task can return to the ready pool after a failure or reset.
            // Reusing a constant key would make every later start an
            // idempotent no-op and leave the task pending forever.
            format!(
                "start:{id}:{}",
                OffsetDateTime::now_utc().unix_timestamp_nanos()
            ),
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn task_allowed_operations(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<Vec<AllowedOperation>>, ApiError> {
    let session = task_api_session(&state, &headers, id).await?;
    let task = state
        .tasks
        .get(session.project.id, id, task_viewer(&session))
        .await?;
    Ok(Json(task.allowed_operations))
}

pub async fn list_task_comments(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Query(query): Query<PageQuery>,
) -> Result<Json<Vec<fornax_domain::TaskComment>>, ApiError> {
    let session = task_api_session(&state, &headers, id).await?;
    let (limit, offset) = query.page(50);
    Ok(Json(
        state
            .tasks
            .comments(session.project.id, id, limit, offset)
            .await?,
    ))
}

pub async fn add_task_comment(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(body): Json<TaskCommentRequest>,
) -> Result<(StatusCode, Json<fornax_domain::Task>), ApiError> {
    let session = task_api_session(&state, &headers, id).await?;
    let viewer = task_viewer(&session);
    let task = state
        .tasks
        .add_comment(
            session.project.id,
            id,
            session.account.id,
            body.body,
            viewer,
        )
        .await?;
    Ok((StatusCode::CREATED, Json(task)))
}

pub async fn task_history(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Query(query): Query<PageQuery>,
) -> Result<Json<Vec<fornax_domain::TaskOperation>>, ApiError> {
    let session = task_api_session(&state, &headers, id).await?;
    let (limit, offset) = query.page(50);
    Ok(Json(
        state
            .tasks
            .history(session.project.id, id, task_viewer(&session), limit, offset)
            .await?,
    ))
}

// ---------------------------------------------------------------------------
// Workflows
// ---------------------------------------------------------------------------

/// Parses `If-Match: "<revision>"`. Missing headers are a precondition error;
/// anything that is not a single quoted integer is a format error.
fn if_match(headers: &HeaderMap) -> Result<u64, ApiError> {
    let Some(value) = headers.get(header::IF_MATCH) else {
        return Err(ApiError::new(
            StatusCode::PRECONDITION_REQUIRED,
            "precondition_required",
            "If-Match is required",
        ));
    };
    let invalid = || {
        ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid_if_match",
            "If-Match must be a quoted revision, for example \"7\"",
        )
    };
    let text = value.to_str().map_err(|_| invalid())?.trim();
    let revision = text
        .strip_prefix('"')
        .and_then(|text| text.strip_suffix('"'))
        .ok_or_else(invalid)?;
    revision.parse().map_err(|_| invalid())
}

pub async fn list_workflows(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<fornax_domain::WorkflowDefinition>>, ApiError> {
    let account = auth::api_account(&state, &headers).await?;
    Ok(Json(workflow_error(
        state.workflows.list(account.actor()).await,
    )?))
}

pub async fn create_workflow(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<CreateWorkflowRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let account = auth::api_account(&state, &headers).await?;
    let (definition, draft) = workflow_error(
        state
            .workflows
            .create(account.actor(), body.into_command())
            .await,
    )?;
    Ok((
        StatusCode::CREATED,
        Json(json!({ "definition": definition, "draft": draft })),
    ))
}

pub async fn get_workflow(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<fornax_domain::WorkflowDefinition>, ApiError> {
    let account = auth::api_account(&state, &headers).await?;
    Ok(Json(workflow_error(
        state
            .workflows
            .get(account.actor(), WorkflowId::new(id))
            .await,
    )?))
}

pub async fn rename_workflow(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<RenameWorkflowRequest>,
) -> Result<Json<fornax_domain::WorkflowDefinition>, ApiError> {
    let account = auth::api_account(&state, &headers).await?;
    let command = body.into_command(WorkflowId::new(id));
    Ok(Json(workflow_error(
        state.workflows.rename(account.actor(), command).await,
    )?))
}

pub async fn list_workflow_versions(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Vec<fornax_domain::WorkflowVersionInfo>>, ApiError> {
    let account = auth::api_account(&state, &headers).await?;
    Ok(Json(workflow_error(
        state
            .workflows
            .versions(account.actor(), WorkflowId::new(id))
            .await,
    )?))
}

pub async fn get_workflow_version(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, version)): Path<(String, u32)>,
) -> Result<Json<fornax_domain::WorkflowVersion>, ApiError> {
    let account = auth::api_account(&state, &headers).await?;
    Ok(Json(workflow_error(
        state
            .workflows
            .version(account.actor(), WorkflowId::new(id), version)
            .await,
    )?))
}

pub async fn open_workflow_draft(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<fornax_domain::WorkflowDraftView>, ApiError> {
    let account = auth::api_account(&state, &headers).await?;
    Ok(Json(workflow_error(
        state
            .workflows
            .open_draft(account.actor(), WorkflowId::new(id))
            .await,
    )?))
}

pub async fn get_workflow_draft(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<fornax_domain::WorkflowDraftView>, ApiError> {
    let account = auth::api_account(&state, &headers).await?;
    Ok(Json(workflow_error(
        state
            .workflows
            .get_draft(account.actor(), WorkflowId::new(id))
            .await,
    )?))
}

pub async fn save_workflow_draft(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<SaveDraftRequest>,
) -> Result<Json<fornax_app::DraftSaved>, ApiError> {
    let account = auth::api_account(&state, &headers).await?;
    let revision = if_match(&headers)?;
    let command = body.into_command(WorkflowId::new(id), revision);
    Ok(Json(workflow_error(
        state.workflows.save_draft(account.actor(), command).await,
    )?))
}

pub async fn validate_workflow(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<ValidateWorkflowRequest>,
) -> Result<Json<fornax_domain::Validation>, ApiError> {
    let account = auth::api_account(&state, &headers).await?;
    Ok(Json(workflow_error(
        state
            .workflows
            .validate(account.actor(), WorkflowId::new(id), body.body)
            .await,
    )?))
}

pub async fn publish_workflow(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<fornax_app::WorkflowPublished>, ApiError> {
    let account = auth::api_account(&state, &headers).await?;
    let command = PublishWorkflow {
        id: WorkflowId::new(id),
        expected_revision: if_match(&headers)?,
    };
    Ok(Json(workflow_error(
        state.workflows.publish(account.actor(), command).await,
    )?))
}

pub async fn get_workflow_layout(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<WorkflowLayout>, ApiError> {
    let account = auth::api_account(&state, &headers).await?;
    Ok(Json(workflow_error(
        state
            .workflows
            .layout(account.actor(), WorkflowId::new(id))
            .await,
    )?))
}

pub async fn save_workflow_layout(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(layout): Json<WorkflowLayout>,
) -> Result<Json<WorkflowLayout>, ApiError> {
    let account = auth::api_account(&state, &headers).await?;
    let command = SaveWorkflowLayout {
        id: WorkflowId::new(id),
        layout,
    };
    Ok(Json(workflow_error(
        state.workflows.save_layout(account.actor(), command).await,
    )?))
}

pub async fn workflows_index(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let session = match auth::web_account_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    render_workflows(&state, &session, None).await
}

pub async fn create_workflow_form(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<CreateWorkflowForm>,
) -> Response {
    let session = match auth::web_account_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    match state
        .workflows
        .create(session.account.actor(), form.into_command())
        .await
    {
        Ok(_) => Redirect::to("/workflows").into_response(),
        Err(ServiceError::Forbidden(message)) => auth::web_forbidden(&message),
        Err(error) => workflow_form_error(&state, &session, error).await,
    }
}

pub async fn rename_workflow_form(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Form(form): Form<RenameWorkflowForm>,
) -> Response {
    let session = match auth::web_account_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let command = fornax_app::RenameWorkflow {
        id: WorkflowId::new(id),
        title: form.title,
    };
    match state
        .workflows
        .rename(session.account.actor(), command)
        .await
    {
        Ok(_) => Redirect::to("/workflows").into_response(),
        Err(ServiceError::Forbidden(message)) => auth::web_forbidden(&message),
        Err(error) => workflow_form_error(&state, &session, error).await,
    }
}

pub async fn publish_workflow_form(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Form(form): Form<PublishWorkflowForm>,
) -> Response {
    let session = match auth::web_account_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let Ok(expected_revision) = form.revision.trim().parse::<u64>() else {
        return (StatusCode::UNPROCESSABLE_ENTITY, "草稿版本号无效。").into_response();
    };
    let command = PublishWorkflow {
        id: WorkflowId::new(id),
        expected_revision,
    };
    match state
        .workflows
        .publish(session.account.actor(), command)
        .await
    {
        Ok(_) => Redirect::to("/workflows").into_response(),
        Err(ServiceError::Forbidden(message)) => auth::web_forbidden(&message),
        Err(error) => workflow_form_error(&state, &session, error).await,
    }
}

async fn render_workflows(
    state: &AppState,
    session: &WebAccountSession,
    error: Option<&str>,
) -> Response {
    match state.workflows.list(session.account.actor()).await {
        Ok(mut workflows) => {
            // The file-system definitions are the current platform workflow set. The
            // database still carries the older builtins the binary was seeded with;
            // they stay resolvable for tasks pinned to them but are not offered here.
            let file_workflows = fornax_domain::task::definition::files::all();
            if !file_workflows.is_empty() {
                workflows.retain(|workflow| {
                    !matches!(workflow.owner, WorkflowOwner::Platform)
                        || fornax_domain::builtin_title(workflow.id.as_str()).is_none()
                });
                let now = OffsetDateTime::now_utc();
                workflows.extend(file_workflows.into_iter().map(|workflow| {
                    fornax_domain::WorkflowDefinition {
                        id: WorkflowId::new(workflow.id),
                        title: workflow.title,
                        owner: WorkflowOwner::Platform,
                        latest_version: Some(workflow.version),
                        draft_revision: None,
                        editable: false,
                        created_at: now,
                        updated_at: now,
                    }
                }));
            }
            workflows
                .sort_by(|left, right| left.title.cmp(&right.title).then(left.id.cmp(&right.id)));
            Html(fornax_web::workflows_page(
                &session.context,
                &workflows,
                error,
            ))
            .into_response()
        }
        Err(error) => auth::web_error(error),
    }
}

async fn workflow_form_error(
    state: &AppState,
    session: &WebAccountSession,
    error: ServiceError,
) -> Response {
    let message = error.to_string();
    let mut response = render_workflows(state, session, Some(&message)).await;
    *response.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
    response
}

// ---------------------------------------------------------------------------
// Git merge requests
// ---------------------------------------------------------------------------

#[derive(Debug, serde::Deserialize)]
pub struct CreateGitMergeRequestRequest {
    #[serde(default)]
    pub task_id: Option<Uuid>,
    pub title: String,
    #[serde(default)]
    pub description: String,
    pub source_branch: String,
    pub target_branch: String,
    pub base_commit: String,
    pub head_commit: String,
}

#[derive(Debug, serde::Deserialize)]
pub struct CreateGitReviewThreadRequest {
    pub anchor: fornax_domain::GitReviewAnchor,
    pub body: String,
    #[serde(default)]
    pub blocking: bool,
}

#[derive(Debug, serde::Deserialize)]
pub struct ReplyGitReviewThreadRequest {
    pub body: String,
}

#[derive(Debug, serde::Deserialize)]
pub struct ResolveGitReviewThreadRequest {
    pub resolution: String,
}

#[derive(Debug, serde::Deserialize)]
pub struct ListGitMergeRequestsQuery {
    /// Only the open merge request of this task.
    ///
    /// A review round starts by asking for "the request of my task"; without this filter the
    /// only way to answer was to download every merge request of the project and search the
    /// list in memory, so the cost of starting a review grew with the project's whole
    /// delivery history. The list itself stays available for the project view.
    #[serde(default)]
    pub task_id: Option<Uuid>,
}

pub async fn list_git_merge_requests(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(project_id): Path<Uuid>,
    Query(query): Query<ListGitMergeRequestsQuery>,
) -> Result<Json<Vec<fornax_domain::GitMergeRequest>>, ApiError> {
    let session = auth::api_account(&state, &headers).await?;
    let _ = state.projects.detail(session.actor(), project_id).await?;
    let requests = match query.task_id {
        Some(task_id) => state
            .git_merge_requests
            .find_open_for_task(project_id, task_id)
            .await?
            .into_iter()
            .collect::<Vec<_>>(),
        None => state.git_merge_requests.list(project_id).await?,
    };
    Ok(Json(
        requests
            .into_iter()
            .map(|request| request.into_view())
            .collect(),
    ))
}

pub async fn create_git_merge_request(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(project_id): Path<Uuid>,
    Json(body): Json<CreateGitMergeRequestRequest>,
) -> Result<Json<fornax_domain::GitMergeRequest>, ApiError> {
    let session = auth::api_account(&state, &headers).await?;
    let _project = project_for_write(&state, &session, project_id).await?;
    // `task_id` is request input: without this check a caller could attach a merge
    // request to a task of another project. It was stored as given and then could never
    // be approved - `require_human_review_stage` loads the task inside *this* project and
    // answers `not_found` - leaving a dead row in the list that nothing can clean up.
    if let Some(task_id) = body.task_id {
        state
            .tasks
            .get(project_id, task_id, TaskViewer::system())
            .await?;
    }
    // A task's merge request names a branch that has to exist in the hosted
    // repository. Create it at the base ref when it does not exist yet, and
    // record resolved commits instead of letting a ref name (such as `master`)
    // into the row.
    let mut base_commit = body.base_commit;
    let mut head_commit = body.head_commit;
    if body.task_id.is_some()
        && !body.source_branch.trim().is_empty()
        && !base_commit.trim().is_empty()
    {
        let branch = state
            .code
            .ensure_branch(project_id, &body.source_branch, &base_commit)
            .await
            .map_err(code_error)?;
        base_commit = branch.base_commit;
        head_commit = branch.head_commit;
    }
    let request = state
        .git_merge_requests
        .create(
            project_id,
            session.id,
            fornax_app::CreateGitMergeRequest {
                task_id: body.task_id,
                title: body.title,
                description: body.description,
                source_branch: body.source_branch,
                target_branch: body.target_branch,
                base_commit,
                head_commit,
            },
        )
        .await?;
    Ok(Json(request.into_view()))
}

pub async fn get_git_merge_request(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((project_id, merge_request_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<fornax_domain::GitMergeRequestDetail>, ApiError> {
    let session = auth::api_account(&state, &headers).await?;
    let _ = state.projects.detail(session.actor(), project_id).await?;
    Ok(Json(
        state
            .git_merge_requests
            .detail(project_id, merge_request_id)
            .await?,
    ))
}

pub async fn list_git_merge_request_revisions(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((project_id, merge_request_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<Vec<fornax_domain::GitMergeRequestRevisionDAO>>, ApiError> {
    let session = auth::api_account(&state, &headers).await?;
    let _ = state.projects.detail(session.actor(), project_id).await?;
    Ok(Json(
        state
            .git_merge_requests
            .revisions(project_id, merge_request_id)
            .await?,
    ))
}

pub async fn list_git_review_threads(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((project_id, merge_request_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<Vec<fornax_domain::GitReviewThread>>, ApiError> {
    let session = auth::api_account(&state, &headers).await?;
    let _ = state.projects.detail(session.actor(), project_id).await?;
    Ok(Json(
        state
            .git_merge_requests
            .threads(project_id, merge_request_id)
            .await?,
    ))
}

pub async fn create_git_review_thread(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((project_id, merge_request_id)): Path<(Uuid, Uuid)>,
    Json(body): Json<CreateGitReviewThreadRequest>,
) -> Result<Json<fornax_domain::GitReviewThread>, ApiError> {
    let session = auth::api_account(&state, &headers).await?;
    let _project = project_for_write(&state, &session, project_id).await?;
    let thread = state
        .git_merge_requests
        .create_thread(
            project_id,
            merge_request_id,
            session.id,
            fornax_app::CreateGitReviewThread {
                author_kind: session.kind.as_str().to_string(),
                anchor: body.anchor,
                body: body.body,
                blocking: body.blocking,
            },
        )
        .await?;
    Ok(Json(thread))
}

pub async fn reply_git_review_thread(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((project_id, merge_request_id, thread_id)): Path<(Uuid, Uuid, Uuid)>,
    Json(body): Json<ReplyGitReviewThreadRequest>,
) -> Result<Json<fornax_domain::GitReviewCommentDAO>, ApiError> {
    let session = auth::api_account(&state, &headers).await?;
    let _project = project_for_write(&state, &session, project_id).await?;
    Ok(Json(
        state
            .git_merge_requests
            .reply(
                project_id,
                merge_request_id,
                thread_id,
                session.id,
                session.kind.as_str().to_string(),
                body.body,
            )
            .await?,
    ))
}

pub async fn resolve_git_review_thread(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((project_id, merge_request_id, thread_id)): Path<(Uuid, Uuid, Uuid)>,
    Json(body): Json<ResolveGitReviewThreadRequest>,
) -> Result<Json<fornax_domain::GitReviewThreadDAO>, ApiError> {
    let session = auth::api_account(&state, &headers).await?;
    let _project = project_for_write(&state, &session, project_id).await?;
    Ok(Json(
        state
            .git_merge_requests
            .resolve_thread(
                project_id,
                merge_request_id,
                thread_id,
                session.id,
                body.resolution,
            )
            .await?,
    ))
}

#[derive(Debug, serde::Deserialize)]
pub struct CreateGitMergeRequestForm {
    pub title: String,
    #[serde(default)]
    pub description: String,
    pub source_branch: String,
    pub target_branch: String,
    pub base_commit: String,
    pub head_commit: String,
}

#[derive(Debug, serde::Deserialize)]
pub struct GitMergeRequestCommentForm {
    pub body: String,
}

#[derive(Debug, serde::Deserialize)]
pub struct GitReviewLineForm {
    pub path: String,
    pub line: u32,
    pub side: String,
    pub blob_sha: String,
    pub body: String,
    #[serde(default)]
    pub blocking: Option<String>,
}

#[derive(Debug, serde::Deserialize)]
pub struct GitReviewReplyForm {
    pub body: String,
}

#[derive(Debug, serde::Deserialize)]
pub struct GitReviewResolveForm {
    pub resolution: String,
}

pub async fn git_merge_requests_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Response {
    let session = match auth::web_account_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let Some(project) = session_project(&session, id) else {
        return (
            StatusCode::NOT_FOUND,
            Html(fornax_web::not_found_page(&session.context)),
        )
            .into_response();
    };
    let requests = match state.git_merge_requests.list(project.id).await {
        Ok(requests) => requests
            .into_iter()
            .map(|request| request.into_view())
            .collect::<Vec<_>>(),
        Err(error) => return auth::web_error(error),
    };
    Html(fornax_web::git_merge_requests_page(
        &session.context,
        &project,
        &requests,
        None,
    ))
    .into_response()
}

pub async fn create_git_merge_request_form(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Form(form): Form<CreateGitMergeRequestForm>,
) -> Response {
    let session = match auth::web_account_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let Some(project) = session_project(&session, id) else {
        return (
            StatusCode::NOT_FOUND,
            Html(fornax_web::not_found_page(&session.context)),
        )
            .into_response();
    };
    if !can_contribute_to_project(&session.account, &project) {
        return auth::web_forbidden("当前项目角色不能创建合并请求。");
    }
    let request = match state
        .git_merge_requests
        .create(
            project.id,
            session.account.id,
            fornax_app::CreateGitMergeRequest {
                task_id: None,
                title: form.title,
                description: form.description,
                source_branch: form.source_branch,
                target_branch: form.target_branch,
                base_commit: form.base_commit,
                head_commit: form.head_commit,
            },
        )
        .await
    {
        Ok(request) => request,
        Err(error) => return auth::web_error(error),
    };
    Redirect::to(&format!(
        "/projects/{}/git-merge-requests/{}",
        project.id, request.id
    ))
    .into_response()
}

#[derive(serde::Deserialize)]
pub struct GitMergeRequestPageQuery {
    from: Option<String>,
    to: Option<String>,
}

pub async fn git_merge_request_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, merge_request_id)): Path<(Uuid, Uuid)>,
    Query(query): Query<GitMergeRequestPageQuery>,
) -> Response {
    let session = match auth::web_account_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let Some(project) = session_project(&session, id) else {
        return (
            StatusCode::NOT_FOUND,
            Html(fornax_web::not_found_page(&session.context)),
        )
            .into_response();
    };
    let detail = match state
        .git_merge_requests
        .detail(project.id, merge_request_id)
        .await
    {
        Ok(detail) => detail,
        Err(error) => return auth::web_error(error),
    };
    let revisions = match state
        .git_merge_requests
        .revisions(project.id, merge_request_id)
        .await
    {
        Ok(revisions) => revisions,
        Err(error) => return auth::web_error(error),
    };
    // `?from=<revision|base>&to=<revision>` shows the diff between two stored
    // revisions, so every round's change can be read without keeping a patch
    // viewer on each card. Without a selection the live MR diff is shown.
    let mut detail = detail;
    let mut selection_error = None;
    let selection = revision_selection(&query, &detail, &revisions);
    if let Some((from, to)) = selection {
        let from_commit = revision_commit(&detail, &revisions, from);
        let to_commit = revision_commit(&detail, &revisions, Some(to));
        match state
            .code
            .diff_commits(project.id, &from_commit, &to_commit)
            .await
        {
            Ok(patch) => {
                detail.diff = Some(GitMergeRequestDiffDAO {
                    id: Uuid::now_v7(),
                    project_id: project.id,
                    merge_request_id,
                    base_commit: from_commit,
                    head_commit: to_commit,
                    patch,
                    created_at: OffsetDateTime::now_utc(),
                });
            }
            Err(error) => {
                selection_error = Some(format!("无法生成所选版本的 diff：{error}"));
            }
        }
    }
    Html(fornax_web::git_merge_request_page(
        &session.context,
        &project,
        &detail,
        &revisions,
        selection,
        selection_error.as_deref(),
    ))
    .into_response()
}

/// Parse `?from=&to=` into revision numbers. `None` means "keep the live diff":
/// either the query named no selection, or it did not resolve to stored
/// revisions (a stale link), or it is exactly the live base..head range.
fn revision_selection(
    query: &GitMergeRequestPageQuery,
    detail: &fornax_domain::GitMergeRequestDetail,
    revisions: &[fornax_domain::GitMergeRequestRevisionDAO],
) -> Option<(Option<u32>, u32)> {
    if query.from.is_none() && query.to.is_none() {
        return None;
    }
    let latest = revisions.iter().map(|revision| revision.revision).max()?;
    let from = match query.from.as_deref() {
        None | Some("") | Some("base") => None,
        Some(value) => match value.parse::<u32>() {
            Ok(number) if revisions.iter().any(|revision| revision.revision == number) => {
                Some(number)
            }
            _ => return None,
        },
    };
    let to = match query.to.as_deref() {
        None | Some("") => latest,
        Some(value) => match value.parse::<u32>() {
            Ok(number) if revisions.iter().any(|revision| revision.revision == number) => number,
            _ => return None,
        },
    };
    // The live diff already covers base..head; keep its stored patch and inline
    // threads when the selection names that same range.
    if from.is_none() && to == latest && rev_is_current(detail, revisions, to) {
        return None;
    }
    Some((from, to))
}

/// The commit a selection side resolves to: `None` is the MR base, a revision
/// number is that revision's head.
fn revision_commit(
    detail: &fornax_domain::GitMergeRequestDetail,
    revisions: &[fornax_domain::GitMergeRequestRevisionDAO],
    number: Option<u32>,
) -> String {
    match number {
        None => detail.merge_request.base_commit.clone(),
        Some(number) => revisions
            .iter()
            .find(|revision| revision.revision == number)
            .map(|revision| revision.head_commit.clone())
            .unwrap_or_else(|| detail.merge_request.head_commit.clone()),
    }
}

fn rev_is_current(
    detail: &fornax_domain::GitMergeRequestDetail,
    revisions: &[fornax_domain::GitMergeRequestRevisionDAO],
    number: u32,
) -> bool {
    revisions
        .iter()
        .find(|revision| revision.revision == number)
        .is_some_and(|revision| revision.head_commit == detail.merge_request.head_commit)
}

pub async fn create_git_merge_request_comment(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, merge_request_id)): Path<(Uuid, Uuid)>,
    Form(form): Form<GitMergeRequestCommentForm>,
) -> Response {
    let session = match auth::web_account_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let Some(project) = session_project(&session, id) else {
        return (
            StatusCode::NOT_FOUND,
            Html(fornax_web::not_found_page(&session.context)),
        )
            .into_response();
    };
    if !can_contribute_to_project(&session.account, &project) {
        return auth::web_forbidden("当前项目角色不能评论合并请求。");
    }
    let result = state
        .git_merge_requests
        .create_thread(
            project.id,
            merge_request_id,
            session.account.id,
            fornax_app::CreateGitReviewThread {
                author_kind: session.account.kind.as_str().to_string(),
                anchor: fornax_domain::GitReviewAnchor::General,
                body: form.body,
                blocking: false,
            },
        )
        .await;
    if let Err(error) = result {
        return auth::web_error(error);
    }
    Redirect::to(&format!(
        "/projects/{}/git-merge-requests/{merge_request_id}",
        project.id
    ))
    .into_response()
}

pub async fn create_git_review_line(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, merge_request_id)): Path<(Uuid, Uuid)>,
    Form(form): Form<GitReviewLineForm>,
) -> Response {
    let session = match auth::web_account_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let Some(project) = session_project(&session, id) else {
        return (
            StatusCode::NOT_FOUND,
            Html(fornax_web::not_found_page(&session.context)),
        )
            .into_response();
    };
    if !can_contribute_to_project(&session.account, &project) {
        return auth::web_forbidden("当前项目角色不能评论合并请求。");
    }
    let side = match form.side.as_str() {
        "base" => fornax_domain::GitReviewSide::Base,
        "head" => fornax_domain::GitReviewSide::Head,
        _ => {
            return auth::web_forbidden("side 必须是 base 或 head。");
        }
    };
    let result = state
        .git_merge_requests
        .create_thread(
            project.id,
            merge_request_id,
            session.account.id,
            fornax_app::CreateGitReviewThread {
                author_kind: session.account.kind.as_str().to_string(),
                anchor: fornax_domain::GitReviewAnchor::FileLine {
                    path: form.path,
                    line: form.line,
                    side,
                    blob_sha: form.blob_sha,
                },
                body: form.body,
                blocking: form.blocking.as_deref() == Some("true"),
            },
        )
        .await;
    if let Err(error) = result {
        return auth::web_error(error);
    }
    Redirect::to(&format!(
        "/projects/{}/git-merge-requests/{merge_request_id}",
        project.id
    ))
    .into_response()
}

pub async fn reply_git_review_thread_form(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, merge_request_id, thread_id)): Path<(Uuid, Uuid, Uuid)>,
    Form(form): Form<GitReviewReplyForm>,
) -> Response {
    let session = match auth::web_account_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let Some(project) = session_project(&session, id) else {
        return (
            StatusCode::NOT_FOUND,
            Html(fornax_web::not_found_page(&session.context)),
        )
            .into_response();
    };
    if !can_contribute_to_project(&session.account, &project) {
        return auth::web_forbidden("当前项目角色不能评论合并请求。");
    }
    if let Err(error) = state
        .git_merge_requests
        .reply(
            project.id,
            merge_request_id,
            thread_id,
            session.account.id,
            session.account.kind.as_str().to_string(),
            form.body,
        )
        .await
    {
        return auth::web_error(error);
    }
    Redirect::to(&format!(
        "/projects/{}/git-merge-requests/{merge_request_id}",
        project.id
    ))
    .into_response()
}

pub async fn resolve_git_review_thread_form(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, merge_request_id, thread_id)): Path<(Uuid, Uuid, Uuid)>,
    Form(form): Form<GitReviewResolveForm>,
) -> Response {
    let session = match auth::web_account_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let Some(project) = session_project(&session, id) else {
        return (
            StatusCode::NOT_FOUND,
            Html(fornax_web::not_found_page(&session.context)),
        )
            .into_response();
    };
    if !can_contribute_to_project(&session.account, &project) {
        return auth::web_forbidden("当前项目角色不能处理合并请求评论。");
    }
    if let Err(error) = state
        .git_merge_requests
        .resolve_thread(
            project.id,
            merge_request_id,
            thread_id,
            session.account.id,
            form.resolution,
        )
        .await
    {
        return auth::web_error(error);
    }
    Redirect::to(&format!(
        "/projects/{}/git-merge-requests/{merge_request_id}",
        project.id
    ))
    .into_response()
}

#[derive(Debug, serde::Deserialize)]
pub struct UpdateGitMergeRequestHeadRequest {
    pub base_commit: String,
    pub head_commit: String,
}

pub async fn update_git_merge_request_head(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((project_id, merge_request_id)): Path<(Uuid, Uuid)>,
    Json(body): Json<UpdateGitMergeRequestHeadRequest>,
) -> Result<Json<fornax_domain::GitMergeRequest>, ApiError> {
    let session = auth::api_account(&state, &headers).await?;
    let _project = project_for_write(&state, &session, project_id).await?;
    Ok(Json(
        state
            .git_merge_requests
            .update_head(
                project_id,
                merge_request_id,
                body.base_commit,
                body.head_commit,
            )
            .await?
            .into_view(),
    ))
}

#[derive(Debug, serde::Deserialize)]
pub struct CreateGitMergeRequestCheckRequest {
    pub kind: String,
    pub command: String,
    #[serde(default)]
    pub exit_code: Option<i32>,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub log: String,
    pub commit: String,
}

pub async fn create_git_merge_request_check(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((project_id, merge_request_id)): Path<(Uuid, Uuid)>,
    Json(body): Json<CreateGitMergeRequestCheckRequest>,
) -> Result<Json<fornax_domain::GitMergeRequestCheckDAO>, ApiError> {
    let session = auth::api_account(&state, &headers).await?;
    let _project = project_for_write(&state, &session, project_id).await?;
    Ok(Json(
        state
            .git_merge_requests
            .add_check(
                project_id,
                merge_request_id,
                fornax_app::AddGitMergeRequestCheck {
                    kind: body.kind,
                    command: body.command,
                    exit_code: body.exit_code,
                    summary: body.summary,
                    log: body.log,
                    commit: body.commit,
                },
            )
            .await?,
    ))
}

#[derive(Debug, serde::Deserialize)]
pub struct SetGitMergeRequestDiffRequest {
    pub base_commit: String,
    pub head_commit: String,
    pub patch: String,
}

pub async fn set_git_merge_request_diff(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((project_id, merge_request_id)): Path<(Uuid, Uuid)>,
    Json(body): Json<SetGitMergeRequestDiffRequest>,
) -> Result<Json<fornax_domain::GitMergeRequestDiffDAO>, ApiError> {
    let session = auth::api_account(&state, &headers).await?;
    let _project = project_for_write(&state, &session, project_id).await?;
    Ok(Json(
        state
            .git_merge_requests
            .set_diff(
                project_id,
                merge_request_id,
                body.base_commit,
                body.head_commit,
                body.patch,
            )
            .await?,
    ))
}

pub async fn get_git_merge_request_diff(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((project_id, merge_request_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<Option<fornax_domain::GitMergeRequestDiffDAO>>, ApiError> {
    let session = auth::api_account(&state, &headers).await?;
    let _ = state.projects.detail(session.actor(), project_id).await?;
    Ok(Json(
        state
            .git_merge_requests
            .detail(project_id, merge_request_id)
            .await?
            .diff,
    ))
}

pub async fn approve_git_merge_request(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((project_id, merge_request_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<fornax_domain::GitMergeRequest>, ApiError> {
    let session = auth::api_account(&state, &headers).await?;
    let _project = project_for_write(&state, &session, project_id).await?;
    // `human_review` is a human gate: an agent must not approve its own work by
    // binding itself as the acceptor.
    if session.kind != fornax_domain::AccountKind::Human {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "forbidden",
            "human review must be approved by a human account",
        ));
    }
    // Fail before recording the approval when the task cannot take it: the
    // approval row already exists at that point and nothing rolls it back.
    require_human_review_stage(&state, project_id, merge_request_id, session.id).await?;
    let approved = state
        .git_merge_requests
        .approve(project_id, merge_request_id, session.id)
        .await?;
    advance_git_merge_request_task(&state, project_id, &approved, session.id).await?;
    Ok(Json(approved.into_view()))
}

#[derive(Debug, serde::Deserialize)]
pub struct MergeGitMergeRequestRequest {
    #[serde(default)]
    pub merge_commit: Option<String>,
}

pub async fn merge_git_merge_request(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((project_id, merge_request_id)): Path<(Uuid, Uuid)>,
    Json(body): Json<MergeGitMergeRequestRequest>,
) -> Result<Json<fornax_domain::GitMergeRequest>, ApiError> {
    let session = auth::api_account(&state, &headers).await?;
    let project = project_for_write(&state, &session, project_id).await?;
    let merge_request = match body.merge_commit.filter(|commit| !commit.trim().is_empty()) {
        Some(merge_commit) => {
            state
                .git_merge_requests
                .merge(project_id, merge_request_id, session.id, merge_commit)
                .await?
        }
        None => {
            state
                .git_merge_requests
                .deliver_merge(
                    project_id,
                    merge_request_id,
                    session.id,
                    &project.git_repository,
                )
                .await?
        }
    };
    Ok(Json(merge_request.into_view()))
}

pub async fn approve_git_merge_request_form(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, merge_request_id)): Path<(Uuid, Uuid)>,
) -> Response {
    let session = match auth::web_account_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let Some(project) = session_project(&session, id) else {
        return (
            StatusCode::NOT_FOUND,
            Html(fornax_web::not_found_page(&session.context)),
        )
            .into_response();
    };
    if !can_contribute_to_project(&session.account, &project) {
        return auth::web_forbidden("当前项目角色不能批准合并请求。");
    }
    if session.account.kind != fornax_domain::AccountKind::Human {
        return auth::web_forbidden("人审只能由人类账号批准。");
    }
    if let Err(error) =
        require_human_review_stage(&state, project.id, merge_request_id, session.account.id).await
    {
        return error.into_response();
    }
    let approved = match state
        .git_merge_requests
        .approve(project.id, merge_request_id, session.account.id)
        .await
    {
        Ok(approved) => approved,
        Err(error) => return auth::web_error(error),
    };
    if let Err(error) =
        advance_git_merge_request_task(&state, project.id, &approved, session.account.id).await
    {
        return error.into_response();
    }
    Redirect::to(&format!(
        "/projects/{}/git-merge-requests/{merge_request_id}",
        project.id
    ))
    .into_response()
}

/// The stage in which a merge request approval also advances the task.
const HUMAN_REVIEW_STAGE: &str = "human_review";

/// Reject an approval the task cannot take, before the approval is recorded.
async fn require_human_review_stage(
    state: &AppState,
    project_id: Uuid,
    merge_request_id: Uuid,
    account_id: Uuid,
) -> Result<(), ApiError> {
    let Some(task_id) = state
        .git_merge_requests
        .detail(project_id, merge_request_id)
        .await?
        .merge_request
        .task_id
    else {
        return Ok(());
    };
    let task = state
        .tasks
        .get(project_id, task_id, TaskViewer::manager(account_id))
        .await?;
    if task.stage.as_deref() == Some(HUMAN_REVIEW_STAGE) {
        return Ok(());
    }
    // `skip_human_review` projects never stop in `human_review`: the dispatcher
    // auto-approves the stage (migration 0054, `PostgresTaskDispatcher`) and the
    // task moves on, so requiring the stage here made every merge request of such
    // a project impossible to approve. `approved_by` is what `deliver_merge` and
    // `merge` require, so the merge request could never be delivered either.
    // The Arche merge request path handles the same switch the same way
    // (`MergeRequestService::create` self-approves in these projects).
    let project = state.projects.get(Actor::System, project_id).await?;
    if project.skip_human_review {
        return Ok(());
    }
    Err(ApiError::new(
        StatusCode::CONFLICT,
        "invalid_transition",
        format!(
            "task {task_id} is in stage {}; human review is approved in {HUMAN_REVIEW_STAGE}",
            task.stage.as_deref().unwrap_or("-")
        ),
    ))
}

async fn advance_git_merge_request_task(
    state: &AppState,
    project_id: Uuid,
    merge_request: &fornax_domain::GitMergeRequestDAO,
    actor_id: Uuid,
) -> Result<(), ApiError> {
    let Some(task_id) = merge_request.task_id else {
        return Ok(());
    };
    state
        .tasks
        .bind_actor(
            project_id,
            task_id,
            fornax_domain::RoleKey::new("acceptor"),
            actor_id,
            actor_id,
        )
        .await?;
    state
        .tasks
        .send_operation(
            project_id,
            task_id,
            actor_id,
            OperationName::new("human_review:approved"),
            format!(
                "git-mr-approval:{}:{}",
                merge_request.id, merge_request.head_commit
            ),
        )
        .await?;
    Ok(())
}

pub async fn merge_git_merge_request_form(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, merge_request_id)): Path<(Uuid, Uuid)>,
) -> Response {
    let session = match auth::web_account_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let Some(project) = session_project(&session, id) else {
        return (
            StatusCode::NOT_FOUND,
            Html(fornax_web::not_found_page(&session.context)),
        )
            .into_response();
    };
    if !can_contribute_to_project(&session.account, &project) {
        return auth::web_forbidden("当前项目角色不能合入合并请求。");
    }
    if let Err(error) = state
        .git_merge_requests
        .deliver_merge(
            project.id,
            merge_request_id,
            session.account.id,
            &project.git_repository,
        )
        .await
    {
        return auth::web_error(error);
    }
    Redirect::to(&format!(
        "/projects/{}/git-merge-requests/{merge_request_id}",
        project.id
    ))
    .into_response()
}

// ---------------------------------------------------------------------------
// Code inspection and review comments (`code` tool)
// ---------------------------------------------------------------------------

#[derive(Debug, serde::Deserialize, Default)]
pub struct CodeTreeQuery {
    #[serde(default)]
    pub path: String,
    #[serde(alias = "ref")]
    pub revision: String,
    #[serde(default)]
    pub recursive: bool,
}

#[derive(Debug, serde::Deserialize)]
pub struct CodeFileQuery {
    pub path: String,
    #[serde(alias = "ref")]
    pub revision: String,
    #[serde(default)]
    pub offset: Option<u32>,
    #[serde(default)]
    pub limit: Option<u32>,
}

#[derive(Debug, serde::Deserialize)]
pub struct CodeDiffQuery {
    pub from: String,
    pub to: String,
}

#[derive(Debug, serde::Deserialize)]
pub struct CodeRevisionQuery {
    #[serde(alias = "ref")]
    pub revision: String,
}

#[derive(Debug, serde::Deserialize)]
pub struct CodeCommentsQuery {
    /// Branch the comments belong to. Comments are scoped by branch; a
    /// commit is not accepted here.
    #[serde(alias = "branch", alias = "ref")]
    pub revision: String,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub scope: Option<String>,
}

#[derive(Debug, serde::Deserialize)]
pub struct CreateCodeCommentRequest {
    pub path: String,
    pub line: u32,
    pub body: String,
    /// Branch the comment is written against. Required; commits are not a
    /// comment scope.
    #[serde(alias = "ref")]
    pub revision: String,
}

#[derive(Debug, serde::Deserialize)]
pub struct ReplyCodeCommentRequest {
    pub body: String,
}

#[derive(Debug, serde::Serialize)]
pub struct CodeDiffView {
    pub merge_request_id: Option<Uuid>,
    pub base_commit: String,
    pub head_commit: String,
    pub patch: String,
}

fn code_error(error: String) -> ApiError {
    ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, "code", error)
}

pub async fn code_tree(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(task_id): Path<Uuid>,
    Query(query): Query<CodeTreeQuery>,
) -> Result<Json<crate::code::CodeTree>, ApiError> {
    let session = task_api_session(&state, &headers, task_id).await?;
    state
        .tasks
        .get(session.project.id, task_id, task_viewer(&session))
        .await?;
    let tree = state
        .code
        .tree(
            session.project.id,
            &query.revision,
            &query.path,
            query.recursive,
        )
        .await
        .map_err(code_error)?;
    Ok(Json(tree))
}

pub async fn code_file(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(task_id): Path<Uuid>,
    Query(query): Query<CodeFileQuery>,
) -> Result<Json<crate::code::CodeFile>, ApiError> {
    let session = task_api_session(&state, &headers, task_id).await?;
    state
        .tasks
        .get(session.project.id, task_id, task_viewer(&session))
        .await?;
    let file = state
        .code
        .file(
            session.project.id,
            &query.revision,
            &query.path,
            query.offset,
            query.limit,
        )
        .await
        .map_err(code_error)?;
    Ok(Json(file))
}

pub async fn code_diff(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(task_id): Path<Uuid>,
    Query(query): Query<CodeDiffQuery>,
) -> Result<Json<CodeDiffView>, ApiError> {
    let session = task_api_session(&state, &headers, task_id).await?;
    state
        .tasks
        .get(session.project.id, task_id, task_viewer(&session))
        .await?;
    let merge_request = state
        .git_merge_requests
        .find_open_for_task(session.project.id, task_id)
        .await?;
    if query.from.trim().is_empty() || query.to.trim().is_empty() {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "code_diff_revision",
            "diff requires both from and to revisions",
        ));
    }
    let patch = state
        .code
        .diff_commits(session.project.id, query.from.trim(), query.to.trim())
        .await
        .map_err(code_error)?;
    Ok(Json(CodeDiffView {
        merge_request_id: merge_request.map(|merge_request| merge_request.id),
        base_commit: query.from,
        head_commit: query.to,
        patch,
    }))
}

pub async fn list_code_comments(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(task_id): Path<Uuid>,
    Query(query): Query<CodeCommentsQuery>,
) -> Result<Json<Vec<fornax_domain::CodeComment>>, ApiError> {
    let session = task_api_session(&state, &headers, task_id).await?;
    state
        .tasks
        .get(session.project.id, task_id, task_viewer(&session))
        .await?;
    Ok(Json(
        list_comments(&state, session.project.id, session.account.id, &query).await?,
    ))
}

/// Shared by the task- and project-scoped comment listings: a comment belongs
/// to a branch, not to a task.
async fn list_comments(
    state: &AppState,
    project_id: Uuid,
    viewer_id: Uuid,
    query: &CodeCommentsQuery,
) -> Result<Vec<fornax_domain::CodeComment>, ApiError> {
    let revision = query.revision.trim();
    if revision.is_empty() || fornax_domain::valid_blob_sha(revision) {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "code_comment_branch",
            "comments are scoped by branch; pass a branch name as revision",
        ));
    }
    let state_filter = match query.state.as_deref() {
        Some(value) => Some(
            fornax_domain::CodeCommentState::parse(value).ok_or_else(|| {
                ApiError::new(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "code_comment_state",
                    format!("unknown code comment state {value}"),
                )
            })?,
        ),
        None => None,
    };
    let scope = match query.scope.as_deref() {
        Some(value) => fornax_domain::CodeCommentScope::parse(value).ok_or_else(|| {
            ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "code_comment_scope",
                format!("unknown code comment scope {value}"),
            )
        })?,
        None => fornax_domain::CodeCommentScope::All,
    };
    Ok(state
        .code_comments
        .list(
            project_id,
            viewer_id,
            revision,
            query.path.clone(),
            state_filter,
            scope,
        )
        .await?)
}

pub async fn project_git_import_status(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<ProjectGitImportStatus>, ApiError> {
    let session = auth::web_account_session(&state, &headers)
        .await
        .map_err(|response| {
            ApiError::new(
                StatusCode::UNAUTHORIZED,
                "unauthorized",
                response.status().to_string(),
            )
        })?;
    state.projects.detail(session.account.actor(), id).await?;
    let status = match state.git_import.as_ref() {
        Some(import) => import.status(id).await.map_err(|error| {
            ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "git_import", error)
        })?,
        None => None,
    };
    Ok(Json(status.unwrap_or(ProjectGitImportStatus {
        state: "ready".to_string(),
        progress: 100,
        detail: String::new(),
        error: String::new(),
    })))
}

pub async fn retry_project_git_import(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Response {
    let session = match auth::web_account_session(&state, &headers).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    if let Err(error) = state.projects.detail(session.account.actor(), id).await {
        return auth::web_error(error);
    }
    if let Some(import) = state.git_import.as_ref()
        && let Err(error) = import.retry(id).await
    {
        tracing::warn!(project_id = %id, %error, "cannot retry the Git import");
    }
    Redirect::to(&format!("/projects/{id}")).into_response()
}

pub async fn get_project_git_import(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<ProjectGitImportStatus>, ApiError> {
    let session = auth::api_account(&state, &headers).await?;
    state.projects.detail(session.actor(), id).await?;
    let status = match state.git_import.as_ref() {
        Some(import) => import.status(id).await.map_err(|error| {
            ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "git_import", error)
        })?,
        None => None,
    };
    Ok(Json(status.unwrap_or(ProjectGitImportStatus {
        state: "ready".to_string(),
        progress: 100,
        detail: String::new(),
        error: String::new(),
    })))
}

pub async fn list_project_code_comments(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(project_id): Path<Uuid>,
    Query(query): Query<CodeCommentsQuery>,
) -> Result<Json<Vec<fornax_domain::CodeComment>>, ApiError> {
    let account = auth::api_account(&state, &headers).await?;
    state.projects.get(account.actor(), project_id).await?;
    Ok(Json(
        list_comments(&state, project_id, account.id, &query).await?,
    ))
}

pub async fn create_code_comment(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(task_id): Path<Uuid>,
    Json(body): Json<CreateCodeCommentRequest>,
) -> Result<(StatusCode, Json<fornax_domain::CodeComment>), ApiError> {
    let session = task_api_session(&state, &headers, task_id).await?;
    state
        .tasks
        .get(session.project.id, task_id, task_viewer(&session))
        .await?;
    let branch = body.revision.trim();
    if branch.is_empty() || fornax_domain::valid_blob_sha(branch) {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "code_comment_branch",
            "comments are scoped by branch; pass a branch name as revision",
        ));
    }
    let comment = state
        .code_comments
        .create(
            session.account.id,
            session.account.kind.as_str(),
            session.project.id,
            branch.to_string(),
            body.path,
            body.line,
            body.body,
        )
        .await?;
    Ok((StatusCode::CREATED, Json(comment)))
}

pub async fn reply_code_comment(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((task_id, comment_id)): Path<(Uuid, Uuid)>,
    Json(body): Json<ReplyCodeCommentRequest>,
) -> Result<Json<fornax_domain::CodeComment>, ApiError> {
    let session = task_api_session(&state, &headers, task_id).await?;
    ensure_code_comment(&state, session.project.id, comment_id).await?;
    Ok(Json(
        state
            .code_comments
            .reply(
                session.account.id,
                session.account.kind.as_str(),
                comment_id,
                body.body,
            )
            .await?,
    ))
}

pub async fn resolve_code_comment(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((task_id, comment_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<fornax_domain::CodeComment>, ApiError> {
    let session = task_api_session(&state, &headers, task_id).await?;
    ensure_code_comment(&state, session.project.id, comment_id).await?;
    Ok(Json(
        state
            .code_comments
            .resolve(session.account.id, comment_id)
            .await?,
    ))
}

pub async fn close_code_comment(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((task_id, comment_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<fornax_domain::CodeComment>, ApiError> {
    let session = task_api_session(&state, &headers, task_id).await?;
    ensure_code_comment(&state, session.project.id, comment_id).await?;
    Ok(Json(
        state
            .code_comments
            .close(session.account.id, comment_id)
            .await?,
    ))
}

pub async fn reopen_code_comment(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((task_id, comment_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<fornax_domain::CodeComment>, ApiError> {
    let session = task_api_session(&state, &headers, task_id).await?;
    ensure_code_comment(&state, session.project.id, comment_id).await?;
    Ok(Json(
        state
            .code_comments
            .reopen(session.account.id, comment_id)
            .await?,
    ))
}

async fn ensure_code_comment(
    state: &AppState,
    project_id: Uuid,
    comment_id: Uuid,
) -> Result<(), ApiError> {
    let comment = state.code_comments.get(comment_id).await?;
    if comment.project_id == project_id {
        Ok(())
    } else {
        Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "code_comment",
            "code comment not found",
        ))
    }
}

// ---------------------------------------------------------------------------
// Per-file code quality scores
// ---------------------------------------------------------------------------

#[derive(Debug, serde::Deserialize)]
pub struct CodeFilesQuery {
    pub level: u8,
    #[serde(alias = "ref")]
    pub revision: String,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct CodeFileScore {
    pub path: String,
    pub blob_sha: String,
    pub score: u8,
}

#[derive(Debug, serde::Serialize)]
pub struct CodeFiles {
    pub commit: String,
    pub level: u8,
    pub entries: Vec<CodeFileScore>,
}

#[derive(Debug, serde::Deserialize)]
pub struct ScoreFileRef {
    pub path: String,
    pub blob_sha: String,
}

#[derive(Debug, serde::Deserialize)]
pub struct AwardCodeScoresRequest {
    pub level: u8,
    #[serde(alias = "ref")]
    pub revision: String,
    #[serde(default)]
    pub files: Vec<ScoreFileRef>,
}

#[derive(Debug, serde::Serialize)]
pub struct AwardedCodeScores {
    pub level: u8,
    pub awarded: Vec<fornax_domain::FileQualityScoreDAO>,
}

pub async fn code_files(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(task_id): Path<Uuid>,
    Query(query): Query<CodeFilesQuery>,
) -> Result<Json<CodeFiles>, ApiError> {
    if !(1..=4).contains(&query.level) {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "code_review",
            "level is outside 1..=4",
        ));
    }
    let session = task_api_session(&state, &headers, task_id).await?;
    state
        .tasks
        .get(session.project.id, task_id, task_viewer(&session))
        .await?;
    let commit = state
        .code
        .resolve_commit(session.project.id, &query.revision)
        .await
        .map_err(code_error)?;
    let tree = state
        .code
        .tree(session.project.id, &commit, "", true)
        .await
        .map_err(code_error)?;
    let text_paths = state
        .code
        .text_paths(session.project.id, &commit)
        .await
        .map_err(code_error)?;
    let files: Vec<(String, String)> = tree
        .entries
        .into_iter()
        .filter(|entry| entry.kind == "file" && text_paths.contains(&entry.path))
        .filter_map(|entry| entry.blob_sha.map(|blob_sha| (entry.path, blob_sha)))
        .collect();
    let blobs: Vec<String> = files.iter().map(|(_, blob)| blob.clone()).collect();
    let scores = state
        .file_scores
        .scores(session.project.id, Some(query.level), &blobs)
        .await?;
    let score_by_blob: std::collections::HashMap<String, u8> = scores
        .into_iter()
        .map(|score| (score.blob_sha, score.score))
        .collect();
    let mut entries: Vec<CodeFileScore> = files
        .into_iter()
        .map(|(path, blob_sha)| CodeFileScore {
            score: score_by_blob.get(&blob_sha).copied().unwrap_or(0),
            path,
            blob_sha,
        })
        .collect();
    entries.sort_by(|left, right| left.path.cmp(&right.path));
    Ok(Json(CodeFiles {
        commit,
        level: query.level,
        entries,
    }))
}

pub async fn award_code_scores(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(task_id): Path<Uuid>,
    Json(body): Json<AwardCodeScoresRequest>,
) -> Result<Json<AwardedCodeScores>, ApiError> {
    if !(1..=4).contains(&body.level) {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "code_review",
            "level is outside 1..=4",
        ));
    }
    let session = task_api_session(&state, &headers, task_id).await?;
    state
        .tasks
        .get(session.project.id, task_id, task_viewer(&session))
        .await?;
    let commit = state
        .code
        .resolve_commit(session.project.id, &body.revision)
        .await
        .map_err(code_error)?;
    let mut blobs = std::collections::BTreeSet::new();
    for file in body.files {
        if !fornax_domain::valid_path(&file.path) {
            return Err(ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "code_review",
                format!("invalid path: {}", file.path),
            ));
        }
        let Ok(current) = state
            .code
            .blob_sha(session.project.id, &commit, &file.path)
            .await
        else {
            continue;
        };
        if current != file.blob_sha {
            continue;
        }
        blobs.insert(current);
    }
    let blobs: Vec<String> = blobs.into_iter().collect();
    let awarded = state
        .file_scores
        .award(session.project.id, body.level, &blobs)
        .await?;
    Ok(Json(AwardedCodeScores {
        level: body.level,
        awarded,
    }))
}

pub async fn prune_code_scores(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(task_id): Path<Uuid>,
    Query(query): Query<CodeRevisionQuery>,
) -> Result<StatusCode, ApiError> {
    let session = task_api_session(&state, &headers, task_id).await?;
    let commit = state
        .code
        .resolve_commit(session.project.id, &query.revision)
        .await
        .map_err(code_error)?;
    let tree = state
        .code
        .tree(session.project.id, &commit, "", true)
        .await
        .map_err(code_error)?;
    if tree.truncated {
        return Ok(StatusCode::NO_CONTENT);
    }
    let current: Vec<String> = tree
        .entries
        .into_iter()
        .filter_map(|entry| entry.blob_sha)
        .collect();
    state
        .file_scores
        .prune(session.project.id, &current)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
