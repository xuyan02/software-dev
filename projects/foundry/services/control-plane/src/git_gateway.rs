//! Smart-HTTP Git gateway for source repositories.
//!
//! Clients push to Foundry, not directly to GitHub/GitLab:
//!
//! ```text
//! git push origin HEAD:refs/for/main
//! ```
//!
//! The gateway serves a bare repository through `git http-backend`, accepts the
//! `refs/for/*` push, and creates a Foundry Git MR from the post-receive hook's
//! spool. The target branch is never moved by this push.

use axum::{
    Router,
    body::{Body, to_bytes},
    extract::{Path, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::any,
};
use base64::Engine;
use foundry_app::{
    AuthUseCases, CreateGitMergeRequest, GitMergeRequestService, ProjectDetail, ProjectUseCases,
    ServiceError,
};
use foundry_domain::{Actor, ProjectRole};
use std::path::{Path as FsPath, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use uuid::Uuid;

const MAX_BODY: usize = 256 * 1024 * 1024;

/// Narrow project access needed by the gateway. Production uses
/// `ProjectUseCases`; tests can implement only this method.
#[async_trait::async_trait]
pub trait GitProjectAccess: Send + Sync {
    async fn project_detail(
        &self,
        actor: Actor,
        project_id: Uuid,
    ) -> Result<ProjectDetail, ServiceError>;
}

#[async_trait::async_trait]
impl<T: ProjectUseCases + ?Sized> GitProjectAccess for T {
    async fn project_detail(
        &self,
        actor: Actor,
        project_id: Uuid,
    ) -> Result<ProjectDetail, ServiceError> {
        self.detail(actor, project_id).await
    }
}

#[derive(Clone)]
pub struct GitGatewayState {
    root: PathBuf,
    auth: Arc<dyn AuthUseCases>,
    projects: Arc<dyn GitProjectAccess>,
    merge_requests: Arc<GitMergeRequestService>,
}

impl GitGatewayState {
    pub fn new(
        root: PathBuf,
        auth: Arc<dyn AuthUseCases>,
        projects: Arc<dyn GitProjectAccess>,
        merge_requests: Arc<GitMergeRequestService>,
    ) -> Self {
        Self {
            root,
            auth,
            projects,
            merge_requests,
        }
    }
}

pub fn router(state: GitGatewayState) -> Router {
    Router::new()
        .route("/git/{project}/{*path}", any(handle))
        .with_state(state)
}

async fn handle(
    State(state): State<GitGatewayState>,
    Path((project, path)): Path<(String, String)>,
    request: Request,
) -> Response {
    let (parts, body) = request.into_parts();
    let Some(project_id) = project.strip_suffix(".git") else {
        return gateway_error(StatusCode::NOT_FOUND, "repository path must end with .git");
    };
    let Ok(project_id) = project_id.parse::<Uuid>() else {
        return gateway_error(StatusCode::BAD_REQUEST, "invalid project id");
    };
    let Some(token) = auth_token(&parts.headers) else {
        return unauthorized();
    };
    let account = match state.auth.authenticate(&token).await {
        Ok(Some(account)) => account,
        Ok(None) => return unauthorized(),
        Err(error) => return gateway_error(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string()),
    };
    let project = match state
        .projects
        .project_detail(account.actor(), project_id)
        .await
    {
        Ok(project) => project,
        Err(_) => return gateway_error(StatusCode::FORBIDDEN, "project access denied"),
    };
    // A push writes to the project repository and, through the pre-receive hook, opens a
    // merge request as this account; it therefore needs the role the HTTP write endpoints
    // require (`can_contribute_to_project`: `Member` and up). `project_detail` only answers
    // "is this project visible to the account", so a `Viewer` used to be able to push
    // `refs/for/<branch>` and author an MR while the console refused that same account every
    // other write. Reads (`upload-pack`) keep the visibility check only.
    if path.contains("git-receive-pack")
        && !(account.is_admin()
            || project
                .project
                .role_of(account.id)
                .is_some_and(ProjectRole::can_contribute))
    {
        return gateway_error(
            StatusCode::FORBIDDEN,
            "project role does not allow contributions",
        );
    }
    let repo = match ensure_repo(&state.root, project_id).await {
        Ok(repo) => repo,
        Err(message) => return gateway_error(StatusCode::INTERNAL_SERVER_ERROR, &message),
    };
    let body = match to_bytes(body, MAX_BODY).await {
        Ok(body) => body,
        Err(_) => return gateway_error(StatusCode::PAYLOAD_TOO_LARGE, "push body too large"),
    };
    let spool = state
        .root
        .join("tmp")
        .join(format!("{}.spool", Uuid::now_v7()));
    if let Some(parent) = spool.parent() {
        let _ = tokio::fs::create_dir_all(parent).await;
    }
    let path_info = format!(
        "/{}.git/{}",
        project.project.id,
        path.trim_start_matches('/')
    );
    let method = parts.method.as_str().to_owned();
    let query = parts.uri.query().unwrap_or_default().to_owned();
    let content_type = parts
        .headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let git_protocol = parts
        .headers
        .get("git-protocol")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let task_id = parts
        .headers
        .get("x-foundry-task")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<Uuid>().ok());
    let title = parts
        .headers
        .get("x-foundry-title")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);

    let mut child = match Command::new("git")
        .arg("http-backend")
        .env("GIT_PROJECT_ROOT", &state.root)
        .env("GIT_HTTP_EXPORT_ALL", "1")
        .env("PATH_INFO", &path_info)
        .env("REQUEST_METHOD", &method)
        .env("QUERY_STRING", &query)
        .env("CONTENT_TYPE", &content_type)
        .env("CONTENT_LENGTH", body.len().to_string())
        .env("REMOTE_USER", &account.handle)
        .env("HTTP_GIT_PROTOCOL", &git_protocol)
        .env("FOUNDRY_GIT_SPOOL", &spool)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(error) => {
            return gateway_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                &format!("cannot start git http-backend: {error}"),
            );
        }
    };
    // The body is written from a separate task while stdout/stderr are drained. Writing all of
    // it before reading anything deadlocked on a large push: `git http-backend` starts writing
    // its sideband progress and hook output while the request body is still arriving, both
    // pipes hold 64 KiB, and each side then waited for the other for ever.
    let mut stdin = child.stdin.take();
    let writer = tokio::spawn(async move {
        if let Some(mut stdin) = stdin.take() {
            let _ = stdin.write_all(&body).await;
            // Dropping `stdin` closes the child's stdin, which is what tells it the request is
            // complete.
        }
    });
    let output = child.wait_with_output().await;
    let _ = writer.await;
    let output = match output {
        Ok(output) => output,
        Err(error) => {
            return gateway_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                &format!("git http-backend failed: {error}"),
            );
        }
    };

    if output.status.success()
        && let Ok(changes) = tokio::fs::read_to_string(&spool).await
    {
        for line in changes.lines() {
            let mut fields = line.split_whitespace();
            let (Some(_old), Some(new), Some(reference)) =
                (fields.next(), fields.next(), fields.next())
            else {
                continue;
            };
            let Some(target) = reference.strip_prefix("refs/for/") else {
                continue;
            };
            // A failed fetch used to be dropped, and `target_head` then fell back to the
            // pushed commit: the merge request was created with `base_commit == head_commit`
            // and an empty diff, so "the baseline could not be read" looked exactly like
            // "this push changes nothing" to the reviewer.
            if let Err(error) = fetch_target(&repo, &project.project.git_repository, target).await {
                let _ = delete_ref(&repo, reference).await;
                let _ = tokio::fs::remove_file(&spool).await;
                return gateway_error(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    &format!("cannot fetch target branch {target}: {error}"),
                );
            }
            let base = match target_head(&repo, target).await {
                Some(head) => head,
                None => {
                    let _ = delete_ref(&repo, reference).await;
                    let _ = tokio::fs::remove_file(&spool).await;
                    return gateway_error(
                        StatusCode::UNPROCESSABLE_ENTITY,
                        &format!("target branch {target} does not exist in the source repository"),
                    );
                }
            };
            let title = title
                .clone()
                .unwrap_or_else(|| format!("Push {}", reference));
            let merge_request = match state
                .merge_requests
                .create(
                    project_id,
                    account.id,
                    CreateGitMergeRequest {
                        task_id,
                        title,
                        description: format!("Git push created a merge request from {reference}."),
                        source_branch: reference.to_owned(),
                        target_branch: target.to_owned(),
                        base_commit: base.clone(),
                        head_commit: new.to_owned(),
                    },
                )
                .await
            {
                Ok(merge_request) => merge_request,
                Err(error) => {
                    let _ = delete_ref(&repo, reference).await;
                    let _ = tokio::fs::remove_file(&spool).await;
                    return gateway_error(
                        StatusCode::UNPROCESSABLE_ENTITY,
                        &format!("cannot create merge request: {error}"),
                    );
                }
            };
            if let Ok(patch) = diff(&repo, &base, new).await
                && !patch.trim().is_empty()
            {
                let _ = state
                    .merge_requests
                    .set_diff(project_id, merge_request.id, base, new.to_owned(), patch)
                    .await;
            }
        }
    }
    let _ = tokio::fs::remove_file(&spool).await;

    if !output.status.success() {
        return gateway_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!(
                "git http-backend failed: {}",
                String::from_utf8_lossy(&output.stderr)
            ),
        );
    }
    cgi_response(&output.stdout)
}

async fn ensure_repo(root: &FsPath, project_id: Uuid) -> Result<PathBuf, String> {
    let repo = root.join(format!("{project_id}.git"));
    if !repo.join("HEAD").exists() {
        tokio::fs::create_dir_all(root)
            .await
            .map_err(|error| error.to_string())?;
        // `ensure_repo` runs on every request, so two concurrent first requests could both
        // see the directory missing; the loser's `git init` error used to surface as a 500.
        // A repository that exists after the attempt is the intended state either way.
        if let Err(error) = run_git(&["init", "--bare", repo.to_string_lossy().as_ref()]).await
            && !repo.join("HEAD").exists()
        {
            return Err(error);
        }
    }
    run_git(&[
        "-C",
        repo.to_string_lossy().as_ref(),
        "config",
        "http.receivepack",
        "true",
    ])
    .await?;
    write_hook(
        &repo,
        "pre-receive",
        "#!/bin/sh\nwhile read old new ref; do\n  case \"$ref\" in\n    refs/for/*) ;;\n    *) echo \"only refs/for/* pushes are allowed\" >&2; exit 1 ;;\n  esac\ndone\n",
    )
    .await?;
    write_hook(
        &repo,
        "post-receive",
        "#!/bin/sh\nif [ -n \"$FOUNDRY_GIT_SPOOL\" ]; then cat >> \"$FOUNDRY_GIT_SPOOL\"; fi\n",
    )
    .await?;
    Ok(repo)
}

async fn write_hook(repo: &FsPath, name: &str, script: &str) -> Result<(), String> {
    let hook = repo.join("hooks").join(name);
    // `ensure_repo` runs for every request, so this used to rewrite both hooks on every fetch
    // and push. Truncating a script git is executing fails with ETXTBSY (the caller then got a
    // 500), and between truncate and write the hook was briefly a partial script. An unchanged
    // hook is not touched at all, and a changed one is replaced atomically.
    if let Ok(existing) = tokio::fs::read_to_string(&hook).await
        && existing == script
    {
        return Ok(());
    }
    let directory = repo.join("hooks");
    tokio::fs::create_dir_all(&directory)
        .await
        .map_err(|error| error.to_string())?;
    let staged = directory.join(format!(".{name}.{}.tmp", Uuid::now_v7()));
    tokio::fs::write(&staged, script)
        .await
        .map_err(|error| error.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = tokio::fs::metadata(&staged)
            .await
            .map_err(|error| error.to_string())?
            .permissions();
        permissions.set_mode(0o755);
        tokio::fs::set_permissions(&staged, permissions)
            .await
            .map_err(|error| error.to_string())?;
    }
    tokio::fs::rename(&staged, &hook)
        .await
        .map_err(|error| error.to_string())?;
    Ok(())
}

async fn fetch_target(repo: &FsPath, upstream: &str, target: &str) -> Result<(), String> {
    if upstream.trim().is_empty() {
        return Ok(());
    }
    run_git(&[
        "-C",
        repo.to_string_lossy().as_ref(),
        "fetch",
        "--no-tags",
        upstream,
        &format!("+refs/heads/{target}:refs/heads/{target}"),
    ])
    .await
}

async fn diff(repo: &FsPath, base: &str, head: &str) -> Result<String, String> {
    let output = Command::new("git")
        .args([
            "-C",
            repo.to_string_lossy().as_ref(),
            "diff",
            base,
            head,
            "--",
        ])
        .output()
        .await
        .map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_owned());
    }
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

async fn target_head(repo: &FsPath, target: &str) -> Option<String> {
    let output = Command::new("git")
        .args([
            "-C",
            repo.to_string_lossy().as_ref(),
            "rev-parse",
            &format!("refs/heads/{target}"),
        ])
        .output()
        .await
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        .filter(|hash| !hash.is_empty())
}

async fn delete_ref(repo: &FsPath, reference: &str) -> Result<(), String> {
    run_git(&[
        "-C",
        repo.to_string_lossy().as_ref(),
        "update-ref",
        "-d",
        reference,
    ])
    .await
}

async fn run_git(arguments: &[&str]) -> Result<(), String> {
    let output = Command::new("git")
        .args(arguments)
        .output()
        .await
        .map_err(|error| error.to_string())?;
    if output.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
    }
}

fn auth_token(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    if let Some(token) = value.strip_prefix("Bearer ") {
        return Some(token.trim().to_owned());
    }
    let encoded = value.strip_prefix("Basic ")?;
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(encoded.trim())
        .ok()?;
    let text = String::from_utf8(decoded).ok()?;
    text.split_once(':')
        .map(|(_, token)| token.trim().to_owned())
        .filter(|token| !token.is_empty())
}

fn cgi_response(output: &[u8]) -> Response {
    let (headers, body) = split_cgi(output);
    let mut status = StatusCode::OK;
    let mut response = Response::new(Body::from(body.to_vec()));
    for line in headers.lines() {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let name = name.trim();
        let value = value.trim();
        if name.eq_ignore_ascii_case("status") {
            if let Some(code) = value.split_whitespace().next()
                && let Ok(code) = code.parse::<u16>()
                && let Ok(parsed) = StatusCode::from_u16(code)
            {
                status = parsed;
            }
            continue;
        }
        if let (Ok(name), Ok(value)) = (
            name.parse::<header::HeaderName>(),
            HeaderValue::from_str(value),
        ) {
            response.headers_mut().insert(name, value);
        }
    }
    *response.status_mut() = status;
    response
}

fn split_cgi(output: &[u8]) -> (String, &[u8]) {
    if let Some(index) = output.windows(4).position(|window| window == b"\r\n\r\n") {
        return (
            String::from_utf8_lossy(&output[..index]).to_string(),
            &output[index + 4..],
        );
    }
    if let Some(index) = output.windows(2).position(|window| window == b"\n\n") {
        return (
            String::from_utf8_lossy(&output[..index]).to_string(),
            &output[index + 2..],
        );
    }
    (String::new(), output)
}

fn unauthorized() -> Response {
    let mut response = gateway_error(StatusCode::UNAUTHORIZED, "authentication required");
    response.headers_mut().insert(
        header::WWW_AUTHENTICATE,
        HeaderValue::from_static("Basic realm=\"Foundry Git\""),
    );
    response
}

fn gateway_error(status: StatusCode, message: &str) -> Response {
    (status, message.to_owned()).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use foundry_adapter_memory::InMemoryStore;
    use foundry_app::{GitMergeRequestRepository, LoginResult, ProjectDetail};
    use foundry_domain::{Account, AccountKind, AccountRole, Project};
    use time::OffsetDateTime;

    struct TestAuth {
        account: Account,
    }

    #[async_trait::async_trait]
    impl AuthUseCases for TestAuth {
        async fn login(&self, _handle: &str, _password: &str) -> Result<LoginResult, ServiceError> {
            Ok(LoginResult {
                token: "token".to_string(),
                expires_at: OffsetDateTime::now_utc(),
                account: self.account.clone(),
            })
        }

        async fn authenticate(&self, token: &str) -> Result<Option<Account>, ServiceError> {
            Ok((token == "token").then(|| self.account.clone()))
        }

        async fn logout(&self, _token: &str) -> Result<(), ServiceError> {
            Ok(())
        }
    }

    struct TestProjects {
        project: Project,
    }

    #[async_trait::async_trait]
    impl GitProjectAccess for TestProjects {
        async fn project_detail(
            &self,
            _actor: Actor,
            project_id: Uuid,
        ) -> Result<ProjectDetail, ServiceError> {
            if project_id != self.project.id {
                return Err(ServiceError::not_found("project", project_id));
            }
            Ok(ProjectDetail {
                project: self.project.clone(),
                members: Vec::new(),
            })
        }
    }

    fn git(dir: &FsPath, arguments: &[&str]) -> std::process::Output {
        std::process::Command::new("timeout")
            .current_dir(dir)
            .env("GIT_TERMINAL_PROMPT", "0")
            .args(["20", "git"])
            .args(arguments)
            .output()
            .unwrap()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn push_refs_for_creates_merge_request() {
        let root = tempfile::tempdir().unwrap();
        let client = tempfile::tempdir().unwrap();
        let account = Account::new(
            "reviewer".to_string(),
            "Reviewer".to_string(),
            AccountKind::Human,
            AccountRole::Member,
            None,
            Some("hash".to_string()),
        )
        .unwrap();
        let upstream = tempfile::tempdir().unwrap();
        git(upstream.path(), &["init", "-b", "main"]);
        git(
            upstream.path(),
            &["config", "user.email", "test@example.com"],
        );
        git(upstream.path(), &["config", "user.name", "Test"]);
        std::fs::write(upstream.path().join("README.md"), "hello\n").unwrap();
        git(upstream.path(), &["add", "README.md"]);
        git(upstream.path(), &["commit", "-m", "initial"]);
        let project = Project::new(
            "Project",
            None,
            upstream.path().to_string_lossy(),
            account.id,
        )
        .unwrap();
        let store = Arc::new(InMemoryStore::new());
        let merge_requests = Arc::new(GitMergeRequestService::new(
            Arc::clone(&store) as Arc<dyn GitMergeRequestRepository>
        ));
        let state = GitGatewayState::new(
            root.path().to_path_buf(),
            Arc::new(TestAuth {
                account: account.clone(),
            }),
            Arc::new(TestProjects {
                project: project.clone(),
            }),
            Arc::clone(&merge_requests),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, router(state)).await.unwrap();
        });

        git(client.path(), &["init", "-b", "main"]);
        git(client.path(), &["config", "user.email", "test@example.com"]);
        git(client.path(), &["config", "user.name", "Test"]);
        std::fs::write(client.path().join("README.md"), "hello\n").unwrap();
        git(client.path(), &["add", "README.md"]);
        git(client.path(), &["commit", "-m", "initial"]);
        std::fs::write(client.path().join("README.md"), "hello world\n").unwrap();
        git(client.path(), &["add", "README.md"]);
        git(client.path(), &["commit", "-m", "change"]);
        let head = String::from_utf8_lossy(&git(client.path(), &["rev-parse", "HEAD"]).stdout)
            .trim()
            .to_string();

        let task_id = Uuid::now_v7();
        let remote = format!("http://{addr}/git/{}.git", project.id);
        git(client.path(), &["remote", "add", "foundry", &remote]);
        let output = git(
            client.path(),
            &[
                "-c",
                "http.extraHeader=Authorization: Bearer token",
                "-c",
                &format!("http.extraHeader=X-Foundry-Task: {task_id}"),
                "push",
                "foundry",
                "HEAD:refs/for/main",
            ],
        );
        assert!(
            output.status.success(),
            "push failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );

        let requests = merge_requests.list(project.id).await.unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].task_id, Some(task_id));
        assert_eq!(requests[0].source_branch, "refs/for/main");
        assert_eq!(requests[0].target_branch, "main");
        assert_eq!(requests[0].head_commit, head);
        let detail = merge_requests
            .detail(project.id, requests[0].id)
            .await
            .unwrap();
        assert!(
            detail
                .diff
                .as_ref()
                .is_some_and(|diff| diff.patch.contains("+hello world")),
            "gateway should compute the diff"
        );

        let direct = git(
            client.path(),
            &[
                "-c",
                "http.extraHeader=Authorization: Bearer token",
                "push",
                "foundry",
                "HEAD:refs/heads/main",
            ],
        );
        assert!(
            !direct.status.success(),
            "direct target push must be rejected"
        );
        assert_eq!(merge_requests.list(project.id).await.unwrap().len(), 1);
        server.abort();
    }
}

#[cfg(test)]
mod diff_tests {
    use super::*;

    fn git(dir: &FsPath, arguments: &[&str]) -> std::process::Output {
        std::process::Command::new("timeout")
            .current_dir(dir)
            .env("GIT_TERMINAL_PROMPT", "0")
            .args(["20", "git"])
            .args(arguments)
            .output()
            .unwrap()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn computes_diff_between_pushed_commits() {
        let repo = tempfile::tempdir().unwrap();
        git(repo.path(), &["init", "-b", "main"]);
        git(repo.path(), &["config", "user.email", "test@example.com"]);
        git(repo.path(), &["config", "user.name", "Test"]);
        std::fs::write(repo.path().join("README.md"), "hello\n").unwrap();
        git(repo.path(), &["add", "README.md"]);
        git(repo.path(), &["commit", "-m", "initial"]);
        let base = String::from_utf8_lossy(&git(repo.path(), &["rev-parse", "HEAD"]).stdout)
            .trim()
            .to_string();
        std::fs::write(repo.path().join("README.md"), "hello world\n").unwrap();
        git(repo.path(), &["add", "README.md"]);
        git(repo.path(), &["commit", "-m", "change"]);
        let head = String::from_utf8_lossy(&git(repo.path(), &["rev-parse", "HEAD"]).stdout)
            .trim()
            .to_string();

        let patch = diff(repo.path(), &base, &head).await.unwrap();
        assert!(patch.contains("+hello world"), "{patch}");
    }
}
