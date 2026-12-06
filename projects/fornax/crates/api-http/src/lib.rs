//! The HTTP surface: the JSON API, the console pages and the router that wires them.
//!
//! # What is public
//!
//! The public contract is what this crate root re-exports plus the five modules it declares
//! (`arche`, `auth`, `code`, `dto`, `error`); every other item is an implementation detail.
//!
//! - [`ArcheAccess`], [`CodeAccess`], [`ApiError`]
//! - [`AppState`], [`EditorAssets`], [`ProjectGitImport`], [`ProjectGitImportStatus`],
//!   [`ProjectPurger`], [`SetupState`]
//!
//! `routes` is private and its handlers are reached through [`router`].
pub mod arche;
pub mod auth;
pub mod code;
pub mod dto;
pub mod error;
// `dead_code` stays on for `routes`: a handler that is implemented but never registered - or a
// helper whose last caller went away - is exactly what the router cannot check and a blanket
// `#[allow(dead_code)]` would hide.
mod routes;

pub use arche::ArcheAccess;
pub use code::CodeAccess;
pub use error::ApiError;
pub use routes::{
    AppState, EditorAssets, ProjectGitImport, ProjectGitImportStatus, ProjectPurger, SetupState,
};

use axum::Router;
use axum::routing::{get, patch, post, put};
use std::sync::Arc;
use tower_http::services::{ServeDir, ServeFile};
use tower_http::trace::TraceLayer;

pub fn router(state: AppState) -> Router {
    let setup_state = state.clone();
    let guard_state = state.clone();
    let editor_index = state.editor.dir.join("index.html");
    let editor = Router::new()
        .nest_service(
            "/workflows/editor",
            ServeDir::new(&state.editor.dir).fallback(ServeFile::new(editor_index)),
        )
        .layer(axum::middleware::from_fn_with_state(
            Arc::clone(&state.editor),
            routes::editor_guard,
        ));
    Router::new()
        .route("/health", get(routes::health))
        .route("/assets/mermaid.min.js", get(routes::mermaid_script))
        .route(
            "/setup",
            get(routes::setup_page).post(routes::setup_login_submit),
        )
        .route("/setup/admin", post(routes::setup_admin_submit))
        .route("/login", get(routes::login_page).post(routes::login_submit))
        .route("/logout", post(routes::logout_submit))
        .route("/", get(routes::index))
        .route(
            "/issues",
            get(routes::issue_index).post(routes::create_issue_form),
        )
        .route("/issues/new", get(routes::new_issue_form))
        .route("/issues/{id}", get(routes::issue_page))
        .route("/issues/{id}/state", get(routes::issue_state))
        .route("/issues/{id}/comments", post(routes::comment_issue_form))
        .route(
            "/issues/{id}/severity",
            post(routes::set_issue_severity_form),
        )
        .route(
            "/issues/{id}/transitions",
            post(routes::transition_issue_form),
        )
        .route("/tasks", get(routes::tasks_index))
        .route("/tasks/state", get(routes::tasks_state))
        .route("/tasks/{id}", get(routes::task_page))
        .route("/tasks/{id}/state", get(routes::task_state))
        .route(
            "/tasks/{id}/operations",
            post(routes::send_task_operation_form),
        )
        .route("/tasks/{id}/retry", post(routes::retry_task_form))
        .route("/tasks/{id}/abandon", post(routes::abandon_task_form))
        .route(
            "/projects",
            get(routes::projects_index).post(routes::create_project_form),
        )
        .route("/projects/select", post(routes::select_project_form))
        .route("/projects/{id}", get(routes::project_page))
        .route(
            "/projects/{id}/git-import",
            get(routes::project_git_import_status),
        )
        .route(
            "/projects/{id}/git-import/retry",
            post(routes::retry_project_git_import),
        )
        .route(
            "/projects/{id}/arche",
            get(routes::arche_page),
        )
        .route(
            "/projects/{id}/arche/images/{hash}",
            get(routes::arche_image),
        )
        .route(
            "/projects/{id}/arche/tree",
            get(routes::arche_tree),
        )
        .route(
            "/projects/{id}/arche/elements/{hash}",
            get(routes::arche_element),
        )
        .route(
            "/projects/{id}/arche/elements/{hash}/section",
            get(routes::arche_element_section),
        )
        .route(
            "/projects/{id}/arche/elements/{hash}/source",
            get(routes::arche_element_source),
        )
        .route(
            "/projects/{id}/merge-requests",
            get(routes::merge_requests_page).post(routes::create_merge_request_form),
        )
        .route(
            "/projects/{id}/merge-requests/{merge_request_id}",
            get(routes::merge_request_page),
        )
        .route(
            "/projects/{id}/merge-requests/{merge_request_id}/changes",
            get(routes::merge_request_changes),
        )
        .route(
            "/projects/{id}/merge-requests/{merge_request_id}/approve",
            post(routes::approve_merge_request_form),
        )
        .route(
            "/projects/{id}/merge-requests/{merge_request_id}/comments",
            post(routes::merge_request_comment_form),
        )
        .route(
            "/projects/{id}/merge-requests/{merge_request_id}/operations",
            post(routes::merge_request_operation_form),
        )
        .route(
            "/projects/{id}/git-merge-requests",
            get(routes::git_merge_requests_page).post(routes::create_git_merge_request_form),
        )
        .route(
            "/projects/{id}/git-merge-requests/{merge_request_id}",
            get(routes::git_merge_request_page),
        )
        .route(
            "/projects/{id}/git-merge-requests/{merge_request_id}/approve",
            post(routes::approve_git_merge_request_form),
        )
        .route(
            "/projects/{id}/git-merge-requests/{merge_request_id}/merge",
            post(routes::merge_git_merge_request_form),
        )
        .route(
            "/projects/{id}/git-merge-requests/{merge_request_id}/comments",
            post(routes::create_git_merge_request_comment),
        )
        .route(
            "/projects/{id}/git-merge-requests/{merge_request_id}/threads",
            post(routes::create_git_review_line),
        )
        .route(
            "/projects/{id}/git-merge-requests/{merge_request_id}/threads/{thread_id}/comments",
            post(routes::reply_git_review_thread_form),
        )
        .route(
            "/projects/{id}/git-merge-requests/{merge_request_id}/threads/{thread_id}/resolve",
            post(routes::resolve_git_review_thread_form),
        )
        .route(
            "/projects/{id}/inspections",
            post(routes::create_inspection_form),
        )
        .route("/projects/{id}/triggers", post(routes::create_trigger_form))
        .route(
            "/projects/{id}/triggers/{trigger_id}/run",
            post(routes::run_trigger_form),
        )
        .route(
            "/projects/{id}/triggers/{trigger_id}/toggle",
            post(routes::toggle_trigger_form),
        )
        .route(
            "/projects/{id}/triggers/{trigger_id}/delete",
            post(routes::delete_trigger_form),
        )
        .route("/projects/{id}/edit", post(routes::update_project_form))
        .route(
            "/projects/{id}/quality",
            post(routes::set_project_quality_form),
        )
        .route("/projects/{id}/delete", post(routes::delete_project_form))
        .route("/projects/{id}/members", post(routes::add_member_form))
        .route(
            "/projects/{id}/members/{account_id}/role",
            post(routes::set_member_role_form),
        )
        .route(
            "/projects/{id}/members/{account_id}/remove",
            post(routes::remove_member_form),
        )
        .route(
            "/accounts",
            get(routes::accounts_index).post(routes::create_account_form),
        )
        .route(
            "/accounts/{id}",
            get(routes::account_page).post(routes::update_account_form),
        )
        .route("/agents", get(routes::agents_index))
        .route("/agents/{id}/logs", get(routes::agent_logs_page))
        .route("/agents/{id}/logs/state", get(routes::agent_log_state))
        .route("/agents/{id}/logs/content", get(routes::agent_log_content))
        .route("/agents/{id}/start", post(routes::start_agent_form))
        .route("/agents/{id}/stop", post(routes::stop_agent_form))
        .route("/agents/{id}/restart", post(routes::restart_agent_form))
        .route(
            "/workflows",
            get(routes::workflows_index).post(routes::create_workflow_form),
        )
        .route("/workflows/{id}/rename", post(routes::rename_workflow_form))
        .route(
            "/workflows/{id}/publish",
            post(routes::publish_workflow_form),
        )
        .route("/api/v1/auth/login", post(routes::api_login))
        .route("/api/v1/auth/logout", post(routes::api_logout))
        .route("/api/v1/auth/me", get(routes::api_me))
        .route(
            "/api/v1/accounts",
            get(routes::list_accounts).post(routes::create_account),
        )
        .route(
            "/api/v1/accounts/{id}",
            get(routes::get_account).patch(routes::update_account),
        )
        .route(
            "/api/v1/projects",
            get(routes::list_projects).post(routes::create_project),
        )
        .route(
            "/api/v1/projects/{id}",
            get(routes::get_project)
                .patch(routes::update_project)
                .delete(routes::delete_project),
        )
        .route(
            "/api/v1/projects/{id}/git-import",
            get(routes::get_project_git_import),
        )
        .route(
            "/api/v1/projects/{id}/quality",
            get(routes::get_project_quality).post(routes::raise_project_quality),
        )
        .route(
            "/api/v1/projects/{id}/members",
            post(routes::add_project_member),
        )
        .route(
            "/api/v1/projects/{id}/members/{account_id}",
            patch(routes::set_project_member_role).delete(routes::remove_project_member),
        )
        .route(
            "/api/v1/projects/{id}/identities/{identity}",
            put(routes::set_project_member_identity),
        )
        .route(
            "/api/v1/workflows",
            get(routes::list_workflows).post(routes::create_workflow),
        )
        .route(
            "/api/v1/workflows/{id}",
            get(routes::get_workflow).patch(routes::rename_workflow),
        )
        .route(
            "/api/v1/workflows/{id}/versions",
            get(routes::list_workflow_versions),
        )
        .route(
            "/api/v1/workflows/{id}/versions/{version}",
            get(routes::get_workflow_version),
        )
        .route(
            "/api/v1/workflows/{id}/draft",
            get(routes::get_workflow_draft)
                .post(routes::open_workflow_draft)
                .put(routes::save_workflow_draft),
        )
        .route(
            "/api/v1/workflows/{id}/validate",
            post(routes::validate_workflow),
        )
        .route(
            "/api/v1/workflows/{id}/publish",
            post(routes::publish_workflow),
        )
        .route(
            "/api/v1/workflows/{id}/layout",
            get(routes::get_workflow_layout).put(routes::save_workflow_layout),
        )
        .route(
            "/api/v1/projects/{project}/merge-requests",
            get(routes::list_merge_requests).post(routes::create_merge_request),
        )
        .route(
            "/api/v1/projects/{project}/merge-requests/{merge_request_id}",
            get(routes::get_merge_request),
        )
        .route(
            "/api/v1/projects/{project}/merge-requests/{merge_request_id}/approve",
            post(routes::approve_merge_request),
        )
        .route(
            "/api/v1/projects/{project}/merge-requests/{merge_request_id}/merge",
            post(routes::merge_merge_request),
        )
        .route(
            "/api/v1/projects/{project}/git-merge-requests",
            get(routes::list_git_merge_requests).post(routes::create_git_merge_request),
        )
        .route(
            "/api/v1/projects/{project}/git-merge-requests/{merge_request_id}",
            get(routes::get_git_merge_request),
        )
        .route(
            "/api/v1/projects/{project}/git-merge-requests/{merge_request_id}/revisions",
            get(routes::list_git_merge_request_revisions),
        )
        .route(
            "/api/v1/projects/{project}/git-merge-requests/{merge_request_id}/head",
            post(routes::update_git_merge_request_head),
        )
        .route(
            "/api/v1/projects/{project}/git-merge-requests/{merge_request_id}/checks",
            post(routes::create_git_merge_request_check),
        )
        .route(
            "/api/v1/projects/{project}/git-merge-requests/{merge_request_id}/diff",
            get(routes::get_git_merge_request_diff).post(routes::set_git_merge_request_diff),
        )
        .route(
            "/api/v1/projects/{project}/git-merge-requests/{merge_request_id}/approve",
            post(routes::approve_git_merge_request),
        )
        .route(
            "/api/v1/projects/{project}/git-merge-requests/{merge_request_id}/merge",
            post(routes::merge_git_merge_request),
        )
        .route(
            "/api/v1/projects/{project}/git-merge-requests/{merge_request_id}/threads",
            get(routes::list_git_review_threads).post(routes::create_git_review_thread),
        )
        .route(
            "/api/v1/projects/{project}/git-merge-requests/{merge_request_id}/threads/{thread_id}/comments",
            post(routes::reply_git_review_thread),
        )
        .route(
            "/api/v1/projects/{project}/git-merge-requests/{merge_request_id}/threads/{thread_id}/resolve",
            post(routes::resolve_git_review_thread),
        )
        .route(
            "/api/v1/projects/{project}/arche/branches/delete",
            post(routes::delete_arche_branch),
        )
        .route(
            "/api/v1/projects/{project}/inspections",
            post(routes::create_inspection),
        )
        .route(
            "/api/v1/projects/{project}/triggers",
            get(routes::list_triggers).post(routes::create_trigger),
        )
        .route(
            "/api/v1/projects/{project}/triggers/{trigger_id}",
            patch(routes::update_trigger).delete(routes::delete_trigger),
        )
        .route(
            "/api/v1/projects/{project}/triggers/{trigger_id}/run",
            post(routes::run_trigger),
        )
        .route(
            "/api/v1/projects/{project}/triggers/{trigger_id}/runs",
            get(routes::list_trigger_runs),
        )
        .route(
            "/api/v1/issues",
            get(routes::list_issues).post(routes::create_issue),
        )
        .route(
            "/api/v1/issues/triage-batch",
            get(routes::issue_triage_batch),
        )
        .route("/api/v1/issues/{id}", get(routes::get_issue))
        .route("/api/v1/issues/{id}/comments", post(routes::comment_issue))
        .route("/api/v1/issues/{id}/triage", post(routes::triage_issue))
        .route(
            "/api/v1/issues/{id}/transitions",
            post(routes::transition_issue),
        )
        .route(
            "/api/v1/agent-dispatch/agents",
            get(routes::dispatch_agents),
        )
        .route(
            "/api/v1/agent-dispatch/agents/{id}",
            get(routes::dispatch_agent_definition),
        )
        .route(
            "/api/v1/agent-dispatch/workflows/{id}",
            get(routes::dispatch_workflow_definition),
        )
        .route("/api/v1/tasks/{id}/code/tree", get(routes::code_tree))
        .route("/api/v1/tasks/{id}/code/file", get(routes::code_file))
        .route("/api/v1/tasks/{id}/code/diff", get(routes::code_diff))
        .route("/api/v1/tasks/{id}/code/comments", get(routes::list_code_comments).post(routes::create_code_comment))
        .route(
            "/api/v1/projects/{id}/code/comments",
            get(routes::list_project_code_comments),
        )
        .route("/api/v1/tasks/{id}/code/comments/{comment_id}/replies", post(routes::reply_code_comment))
        .route("/api/v1/tasks/{id}/code/comments/{comment_id}/resolve", post(routes::resolve_code_comment))
        .route("/api/v1/tasks/{id}/code/comments/{comment_id}/close", post(routes::close_code_comment))
        .route("/api/v1/tasks/{id}/code/comments/{comment_id}/reopen", post(routes::reopen_code_comment))
        .route("/api/v1/tasks/{id}/code/files", get(routes::code_files))
        .route("/api/v1/tasks/{id}/code/scores", post(routes::award_code_scores))
        .route("/api/v1/tasks/{id}/code/scores/prune", post(routes::prune_code_scores))
        .route(
            "/api/v1/agent-dispatch/tasks",
            get(routes::dispatch_ready_tasks),
        )
        .route(
            "/api/v1/agent-dispatch/assign",
            post(routes::dispatch_assign),
        )
        .route("/api/v1/tasks", get(routes::list_tasks))
        .route("/api/v1/tasks/{id}", get(routes::get_task))
        .route(
            "/api/v1/tasks/{id}/operations",
            post(routes::send_task_operation),
        )
        .route("/api/v1/tasks/{id}/start", post(routes::start_task))
        .route("/api/v1/tasks/{id}/retry", post(routes::retry_task))
        .route("/api/v1/tasks/{id}/abandon", post(routes::abandon_task))
        .route(
            "/api/v1/tasks/{id}/children",
            post(routes::spawn_task_children),
        )
        .route(
            "/api/v1/tasks/{id}/follow-up",
            post(routes::create_follow_up_task),
        )
        .route("/api/v1/tasks/{id}/actors", post(routes::bind_task_actor))
        .route(
            "/api/v1/tasks/{id}/merge-requests",
            post(routes::create_merge_request_for_task),
        )
        .route(
            "/api/v1/tasks/{id}/merge-request",
            get(routes::get_merge_request_for_task),
        )
        .route(
            "/api/v1/tasks/{id}/allowed-operations",
            get(routes::task_allowed_operations),
        )
        .route(
            "/api/v1/tasks/{id}/comments",
            get(routes::list_task_comments).post(routes::add_task_comment),
        )
        .route("/api/v1/tasks/{id}/history", get(routes::task_history))
        .route(
            "/api/v1/tasks/{id}/relations",
            get(routes::task_relations),
        )
        .route(
            "/api/v1/tasks/{id}/bind",
            post(routes::bind_task_relations),
        )
        .route(
            "/api/v1/tasks/{id}/unbind",
            post(routes::unbind_task_relations),
        )
        .route("/mcp", post(routes::mcp))
        .merge(editor)
        // The merged editor router carries its own fallback; state the console
        // fallback explicitly so an unknown API path is a 404 even when the
        // editor has not been built.
        .fallback(|| async { axum::http::StatusCode::NOT_FOUND })
        .layer(axum::middleware::from_fn_with_state(
            setup_state,
            routes::setup_guard,
        ))
        .layer(axum::middleware::from_fn_with_state(
            guard_state,
            routes::project_ready_guard,
        ))
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}
