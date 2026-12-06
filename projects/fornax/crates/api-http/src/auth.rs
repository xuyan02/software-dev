//! Authentication, session cookies and project context for the HTTP surface.

use crate::{ApiError, AppState};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use fornax_app::ServiceError;
use fornax_domain::{Account, Actor, Project, ProjectRole};
use fornax_web::ConsoleContext;
use time::OffsetDateTime;

pub const SESSION_COOKIE: &str = "fornax_session";
pub const PROJECT_COOKIE: &str = "fornax_project";
/// Short-lived ticket issued after the first-run initial login. It only
/// authorizes the administrator creation step of `/setup`.
pub const SETUP_COOKIE: &str = "fornax_setup";
pub const SETUP_TICKET_TTL_SECONDS: i64 = 600;

pub struct ApiSession {
    pub account: Account,
    pub project: Project,
    pub role: Option<ProjectRole>,
}

pub struct WebSession {
    pub account: Account,
    pub project: Project,
    pub role: Option<ProjectRole>,
    pub projects: Vec<Project>,
    pub context: ConsoleContext,
}

pub struct WebAccountSession {
    pub account: Account,
    pub projects: Vec<Project>,
    pub context: ConsoleContext,
}

/// Whether `account` may contribute to `project`: an administrator, or a role that can.
pub(crate) fn can_contribute(account: &Account, project: &Project) -> bool {
    account.is_admin()
        || project
            .role_of(account.id)
            .is_some_and(ProjectRole::can_contribute)
}

/// Whether `account` may dispose of work in `project` (close it, reject it, merge it).
pub(crate) fn can_dispose(account: &Account, project: &Project) -> bool {
    account.is_admin()
        || project
            .role_of(account.id)
            .is_some_and(ProjectRole::can_dispose)
}

/// Whether `account` may change the member roles of `project`.
pub(crate) fn can_manage_members(account: &Account, project: &Project) -> bool {
    account.is_admin()
        || project
            .role_of(account.id)
            .is_some_and(ProjectRole::can_manage_members)
}

/// The permission questions asked about the account/project pair a session carries.
///
/// `ApiSession` and `WebSession` store the same pair and answered these with four identical
/// methods each, and every method only forwarded to one of three identically shaped free
/// functions. A new permission meant editing five places, and a change made in one copy could
/// drift from the other, so the JSON API and the console could disagree about the same
/// account. The accessors are implemented per type (their storage differs), and every
/// judgement is one of the three functions above; `routes.rs`'s account/project helpers
/// (`can_contribute_to_project`, `can_manage_project`, `account_can_manage`) delegate to the
/// same ones, so a session and a form handler answer a permission question identically.
pub(crate) trait SessionPermissions {
    fn account(&self) -> &Account;
    fn project(&self) -> &Project;

    fn actor(&self) -> Actor {
        self.account().actor()
    }

    fn can_contribute(&self) -> bool {
        can_contribute(self.account(), self.project())
    }

    fn can_dispose(&self) -> bool {
        can_dispose(self.account(), self.project())
    }

    fn can_manage_members(&self) -> bool {
        can_manage_members(self.account(), self.project())
    }
}

impl SessionPermissions for ApiSession {
    fn account(&self) -> &Account {
        &self.account
    }

    fn project(&self) -> &Project {
        &self.project
    }
}

impl SessionPermissions for WebSession {
    fn account(&self) -> &Account {
        &self.account
    }

    fn project(&self) -> &Project {
        &self.project
    }
}

pub fn token_from_headers(headers: &HeaderMap) -> Option<String> {
    if let Some(value) = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
    {
        let value = value.trim();
        if let Some(token) = value.strip_prefix("Bearer ") {
            return Some(token.trim().to_string());
        }
    }
    cookie_value(headers, SESSION_COOKIE)
}

pub fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    let cookies = headers.get(header::COOKIE)?.to_str().ok()?;
    for cookie in cookies.split(';') {
        let Some((key, value)) = cookie.trim().split_once('=') else {
            continue;
        };
        if key == name {
            return Some(value.to_string());
        }
    }
    None
}

pub async fn authenticated(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<Option<Account>, ServiceError> {
    let Some(token) = token_from_headers(headers) else {
        return Ok(None);
    };
    state.auth.authenticate(&token).await
}

pub async fn api_account(state: &AppState, headers: &HeaderMap) -> Result<Account, ApiError> {
    authenticated(state, headers)
        .await?
        .ok_or_else(|| ApiError::new(StatusCode::UNAUTHORIZED, "unauthorized", "login required"))
}

pub async fn api_session(state: &AppState, headers: &HeaderMap) -> Result<ApiSession, ApiError> {
    let account = api_account(state, headers).await?;
    let projects = state.projects.list_visible(account.actor()).await?;
    let project = match project_header(headers) {
        Some(preferred) => find_project(&projects, &preferred).ok_or_else(|| {
            ApiError::new(
                StatusCode::NOT_FOUND,
                "project_not_found",
                "project does not exist or is not visible to this account",
            )
        })?,
        None => select_project(&projects, cookie_value(headers, PROJECT_COOKIE).as_deref())
            .ok_or_else(|| {
                ApiError::new(
                    StatusCode::BAD_REQUEST,
                    "project_required",
                    "no visible project; create one first",
                )
            })?,
    };
    let role = project.role_of(account.id);
    Ok(ApiSession {
        account,
        project,
        role,
    })
}

pub async fn web_session(state: &AppState, headers: &HeaderMap) -> Result<WebSession, Response> {
    let Some(account) = authenticated(state, headers)
        .await
        .map_err(|error| web_internal(error.to_string()))?
    else {
        return Err(Redirect::to("/login").into_response());
    };
    let projects = state
        .projects
        .list_visible(account.actor())
        .await
        .map_err(|error| web_internal(error.to_string()))?;
    let preferred = project_preference(headers);
    let Some(project) = select_project(&projects, preferred.as_deref()) else {
        return Err(Redirect::to("/projects").into_response());
    };
    let context = ConsoleContext::new(&account, &projects, Some(&project));
    let role = project.role_of(account.id);
    Ok(WebSession {
        account,
        project,
        role,
        projects,
        context,
    })
}

pub async fn web_account_session(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<WebAccountSession, Response> {
    let Some(account) = authenticated(state, headers)
        .await
        .map_err(|error| web_internal(error.to_string()))?
    else {
        return Err(Redirect::to("/login").into_response());
    };
    let projects = state
        .projects
        .list_visible(account.actor())
        .await
        .map_err(|error| web_internal(error.to_string()))?;
    let current = select_project(&projects, project_preference(headers).as_deref());
    let context = ConsoleContext::new(&account, &projects, current.as_ref());
    Ok(WebAccountSession {
        account,
        projects,
        context,
    })
}

fn project_header(headers: &HeaderMap) -> Option<String> {
    headers
        .get("x-fornax-project")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn project_preference(headers: &HeaderMap) -> Option<String> {
    project_header(headers).or_else(|| cookie_value(headers, PROJECT_COOKIE))
}

fn find_project(projects: &[Project], preferred: &str) -> Option<Project> {
    projects
        .iter()
        .find(|project| project.id.to_string() == preferred)
        .cloned()
}

fn select_project(projects: &[Project], preferred: Option<&str>) -> Option<Project> {
    if let Some(preferred) = preferred
        && let Some(project) = find_project(projects, preferred)
    {
        return Some(project);
    }
    projects
        .iter()
        .find(|project| !project.is_archived())
        .or_else(|| projects.first())
        .cloned()
}

/// The attributes every console cookie carries, for a cookie scoped to `path`.
///
/// `HttpOnly` keeps script from reading the token and `SameSite=Lax` keeps it off cross-site
/// requests; neither keeps it off a plaintext one. `Secure` is what does, and it is opt-in
/// because the shipped deployments serve the console over HTTP (`127.0.0.1:8080` in the quick
/// start, `8080:8080` in `deploy/compose`) - see `Config::secure_cookies`.
///
/// Clearing a cookie has to repeat the attributes it was set with, and the setup ticket
/// narrows the path to `/setup`. Generating the string from the path keeps every writer (and
/// its clear) on one template instead of repeating the literal.
fn cookie_attributes(path: &str, secure: bool) -> String {
    let mut attributes = format!("; Path={path}; HttpOnly; SameSite=Lax");
    if secure {
        attributes.push_str("; Secure");
    }
    attributes
}

pub fn session_cookie(token: &str, expires_at: OffsetDateTime, secure: bool) -> String {
    let max_age = (expires_at - OffsetDateTime::now_utc())
        .whole_seconds()
        .max(0);
    format!(
        "{SESSION_COOKIE}={token}{}; Max-Age={max_age}",
        cookie_attributes("/", secure)
    )
}

/// Clearing has to repeat the attributes the cookie was set with: a browser only removes a
/// cookie when name, path (and, for a `Secure` cookie, scheme) match.
pub fn clear_session_cookie(secure: bool) -> String {
    format!(
        "{SESSION_COOKIE}={}; Max-Age=0",
        cookie_attributes("/", secure)
    )
}

pub fn setup_cookie(token: &str, secure: bool) -> String {
    format!(
        "{SETUP_COOKIE}={token}{}; Max-Age={SETUP_TICKET_TTL_SECONDS}",
        cookie_attributes("/setup", secure)
    )
}

pub fn clear_setup_cookie(secure: bool) -> String {
    format!(
        "{SETUP_COOKIE}={}; Max-Age=0",
        cookie_attributes("/setup", secure)
    )
}

pub fn project_cookie(project_id: &str, secure: bool) -> String {
    format!(
        "{PROJECT_COOKIE}={project_id}{}; Max-Age=31536000",
        cookie_attributes("/", secure)
    )
}

pub fn clear_project_cookie(secure: bool) -> String {
    format!(
        "{PROJECT_COOKIE}={}; Max-Age=0",
        cookie_attributes("/", secure)
    )
}

/// Open-redirect guard for the `?next=` login parameter: only a same-site absolute path passes.
///
/// Anything else becomes `/`, because `next` arrives from the query string and ends up in a
/// `Location` header. A path must start with a single `/`: `//host` is a protocol-relative URL
/// to another host, browsers normalise a backslash to `/` (so a path such as `'/\evil.example'`
/// also leaves the site), and control characters could truncate or split the header. Callers
/// must run the parameter through here instead of using it directly.
pub fn safe_next(next: &str) -> String {
    let next = next.trim();
    if next.starts_with('/')
        && !next.starts_with("//")
        && !next.contains('\\')
        && !next.chars().any(char::is_control)
    {
        next.to_string()
    } else {
        "/".to_string()
    }
}

pub fn web_forbidden(message: &str) -> Response {
    (StatusCode::FORBIDDEN, message.to_string()).into_response()
}

/// A failure the browser cannot act on.
///
/// The text is logged rather than rendered: most call sites pass
/// `ServiceError`/`RepoError`/io text, which carries the storage backend's own message
/// (`sqlx` errors name tables, constraints and sometimes SQL) or a host path. The page gets a
/// fixed summary and the console entry keeps the detail.
pub fn web_internal(message: String) -> Response {
    tracing::error!(%message, "internal error");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        "服务器内部错误，请稍后重试。",
    )
        .into_response()
}

/// A 500 whose text is written by this crate rather than by a failing subsystem - for
/// deployment state the operator has to see, such as an unconfigured first-run setup.
pub fn web_internal_notice(message: &str) -> Response {
    (StatusCode::INTERNAL_SERVER_ERROR, message.to_string()).into_response()
}

pub fn web_error(error: ServiceError) -> Response {
    match error {
        ServiceError::NotFound { .. } | ServiceError::NotFoundNamed { .. } => (
            StatusCode::NOT_FOUND,
            "没有找到该对象，或它不属于当前项目。",
        )
            .into_response(),
        ServiceError::Forbidden(message) | ServiceError::Unauthorized(message) => {
            (StatusCode::FORBIDDEN, message).into_response()
        }
        ServiceError::Validation(message) | ServiceError::InvalidTransition(message) => {
            (StatusCode::UNPROCESSABLE_ENTITY, message).into_response()
        }
        other @ (ServiceError::Conflict { .. } | ServiceError::MergeConflict(_)) => {
            (StatusCode::CONFLICT, other.to_string()).into_response()
        }
        other => web_internal(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plain_cookie_carries_the_attributes_that_do_not_need_tls() {
        let cookie = session_cookie("token", OffsetDateTime::now_utc(), false);
        assert!(cookie.starts_with("fornax_session=token; Path=/; HttpOnly; SameSite=Lax"));
        assert!(!cookie.contains("Secure"));
        assert!(!clear_session_cookie(false).contains("Secure"));
        assert!(!project_cookie("id", false).contains("Secure"));
        assert!(!setup_cookie("ticket", false).contains("Secure"));
    }

    #[test]
    fn a_secure_cookie_and_its_clear_carry_the_same_attributes() {
        let expires_at = OffsetDateTime::now_utc() + time::Duration::hours(1);
        let cookie = session_cookie("token", expires_at, true);
        assert!(cookie.contains("; Secure"));
        assert!(cookie.contains("; Path=/; HttpOnly; SameSite=Lax"));
        // A browser only removes a cookie whose attributes match the ones it was set with.
        assert!(clear_session_cookie(true).contains("; Secure"));
        assert!(project_cookie("id", true).contains("; Secure"));
        assert!(clear_project_cookie(true).contains("; Secure"));
        // The setup ticket keeps its narrowed path either way.
        assert!(
            setup_cookie("ticket", true).contains("; Path=/setup; HttpOnly; SameSite=Lax; Secure")
        );
        assert!(clear_setup_cookie(true).contains("; Path=/setup; HttpOnly; SameSite=Lax; Secure"));
    }
}
