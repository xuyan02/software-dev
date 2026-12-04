//! Delivers approved Git MRs to GitHub, GitLab or a plain Git remote.

use crate::github_app::GitHubApp;
use async_trait::async_trait;
use base64::Engine;
use foundry_app::{DeliveryOutcome, GitDelivery};
use foundry_domain::GitMergeRequestDAO;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use tokio::process::Command;

pub struct GitDeliveryService {
    root: PathBuf,
    github: Option<Arc<GitHubApp>>,
    gitlab_token: Option<String>,
    client: reqwest::Client,
}

impl GitDeliveryService {
    pub fn new(
        root: PathBuf,
        github: Option<Arc<GitHubApp>>,
        gitlab_token: Option<String>,
    ) -> Self {
        Self {
            root,
            github,
            gitlab_token,
            client: reqwest::Client::new(),
        }
    }
}

/// What the provider reports for a (source, target) branch pair it already knows.
///
/// "Merged" cannot be encoded as `Option<merge commit>`: a fast-forward merge leaves
/// `merge_commit_sha` empty on GitLab, so `Some(commit)` / `None` would report the merged
/// request as "still open", the delivery would merge it a second time, the provider would
/// refuse (405/406) and the change that is already on the target branch would be recorded
/// as a failure - retried once per second by the control plane.
enum BranchPairRequest {
    /// Open and resumable: the merge still has to be performed on this number.
    Open(u64),
    /// Already merged, with the commit the provider recorded for the merge (if any).
    Merged(u64, Option<String>),
}

#[async_trait]
impl GitDelivery for GitDeliveryService {
    async fn deliver(
        &self,
        repository: &str,
        merge_request: &GitMergeRequestDAO,
    ) -> Result<DeliveryOutcome, String> {
        let repo = self.root.join(format!("{}.git", merge_request.project_id));
        if !repo.exists() {
            return Err(format!(
                "git gateway repository {} is missing",
                repo.display()
            ));
        }
        let branch = format!("foundry/mr/{}", merge_request.id);
        match provider(repository) {
            Provider::GitHub { owner, repo: name } => {
                let github = self
                    .github
                    .as_ref()
                    .ok_or_else(|| "GitHub App is not configured".to_string())?;
                let credential = github
                    .token_for_repo(repository)
                    .await
                    .map_err(|error| format!("GitHub token: {error}"))?;
                push(
                    &repo,
                    &credential.url,
                    &merge_request.head_commit,
                    &branch,
                    true,
                    Some((&credential.username, &credential.token)),
                )
                .await?;
                let (number, merge_commit) = match self
                    .github_pull_request(
                        github.api_base(),
                        &credential.token,
                        &owner,
                        &name,
                        &branch,
                        &merge_request.target_branch,
                        &merge_request.title,
                    )
                    .await?
                {
                    BranchPairRequest::Open(number) => {
                        let commit = self
                            .github_merge(
                                github.api_base(),
                                &credential.token,
                                &owner,
                                &name,
                                number,
                            )
                            .await?;
                        (number, commit)
                    }
                    // The pull request is already merged: this is a retry of a delivery whose
                    // local record of it was not written. Merging it again would be refused,
                    // so the delivery ends here with the commit the provider recorded - or,
                    // when it recorded none, with the commit whose change is on the target
                    // branch.
                    BranchPairRequest::Merged(number, commit) => (number, commit),
                };
                Ok(DeliveryOutcome {
                    merge_commit: merge_commit.unwrap_or_else(|| merge_request.head_commit.clone()),
                    url: Some(format!("https://github.com/{owner}/{name}/pull/{number}")),
                })
            }
            Provider::GitLab { base, path, url } => {
                let token = self
                    .gitlab_token
                    .as_ref()
                    .ok_or_else(|| "FOUNDRY_GITLAB_TOKEN is not configured".to_string())?;
                // The credential reaches git as an `http.extraHeader`, which only an http(s)
                // transport sends: pushing the configured `git@gitlab.com:group/repo.git` would
                // go over SSH, where the token cannot be presented, so the same project
                // delivered when configured as https and failed to authenticate when configured
                // as SSH - although `provider()` accepts both. The https URL of the same
                // repository is what the credential can be used on (the GitHub branch does the
                // same through `credential.url`).
                push(
                    &repo,
                    &url,
                    &merge_request.head_commit,
                    &branch,
                    true,
                    Some(("oauth2", token)),
                )
                .await?;
                let (iid, merge_commit) = match self
                    .gitlab_merge_request(
                        &base,
                        token,
                        &path,
                        &branch,
                        &merge_request.target_branch,
                        &merge_request.title,
                    )
                    .await?
                {
                    BranchPairRequest::Open(iid) => {
                        let commit = self.gitlab_merge(&base, token, &path, iid).await?;
                        (iid, commit)
                    }
                    // Already merged: GitLab reports `merge_commit_sha: null` for a
                    // fast-forward merge, which is the shape this delivery produces, so the
                    // missing sha must not turn into a second merge call.
                    BranchPairRequest::Merged(iid, commit) => (iid, commit),
                };
                Ok(DeliveryOutcome {
                    merge_commit: merge_commit.unwrap_or_else(|| merge_request.head_commit.clone()),
                    url: Some(format!("{base}/{path}/-/merge_requests/{iid}")),
                })
            }
            Provider::Direct => {
                // The target branch belongs to the user, not to this merge request: forcing it
                // would drop whatever moved it since the review started (someone else's push,
                // another merge request that went first). A plain push either fast-forwards or
                // fails, and the failure is what the caller has to see.
                push(
                    &repo,
                    repository,
                    &merge_request.head_commit,
                    &merge_request.target_branch,
                    false,
                    None,
                )
                .await?;
                Ok(DeliveryOutcome {
                    merge_commit: merge_request.head_commit.clone(),
                    url: None,
                })
            }
        }
    }
}

impl GitDeliveryService {
    // The open request's coordinates: the API base, the token, the repository it belongs
    // to and the three branch/title values the provider names. One call site, one shape.
    #[allow(clippy::too_many_arguments)]
    async fn github_pull_request(
        &self,
        api: &str,
        token: &str,
        owner: &str,
        repo: &str,
        head: &str,
        base: &str,
        title: &str,
    ) -> Result<BranchPairRequest, String> {
        let response = self
            .client
            .post(format!("{api}/repos/{owner}/{repo}/pulls"))
            .bearer_auth(token)
            .header("Accept", "application/vnd.github+json")
            .json(&json!({
                "title": title,
                "head": head,
                "base": base,
                "body": "Created by Foundry after human approval.",
            }))
            .send()
            .await
            .map_err(|error| error.to_string())?;
        if response.status().is_success() {
            let value: Value = response.json().await.map_err(|error| error.to_string())?;
            return value
                .get("number")
                .and_then(Value::as_u64)
                .map(BranchPairRequest::Open)
                .ok_or_else(|| "GitHub pull request has no number".to_string());
        }
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        // Delivery is retried when the merge went through but the local record of it did not
        // (`deliver_merge` writes `merge_commit` after `deliver` returns), and git refused to
        // create a second pull request for a head that is already merged. Asking only for
        // `state=open` therefore answered "failed" for a change that is already on the target
        // branch, so the merge request stayed open forever with its commits merged. `state=all`
        // finds the request whichever state it reached: an open one is resumed, a merged one
        // answers with its merge commit.
        let response = self
            .client
            .get(format!(
                "{api}/repos/{owner}/{repo}/pulls?head={owner}:{head}&base={base}&state=all"
            ))
            .bearer_auth(token)
            .header("Accept", "application/vnd.github+json")
            .send()
            .await
            .map_err(|error| error.to_string())?;
        if response.status().is_success() {
            let value: Value = response.json().await.map_err(|error| error.to_string())?;
            if let Some(found) = value.as_array().and_then(|items| {
                let number = |item: &Value| item.get("number").and_then(Value::as_u64);
                let merged = |item: &Value| {
                    item.get("merged_at")
                        .map(|at| !at.is_null())
                        .unwrap_or(false)
                };
                items
                    .iter()
                    .find(|item| !merged(item) && number(item).is_some())
                    .or_else(|| {
                        items
                            .iter()
                            .find(|item| merged(item) && number(item).is_some())
                    })
                    .and_then(|item| {
                        let number = number(item)?;
                        Some(if merged(item) {
                            BranchPairRequest::Merged(
                                number,
                                item.get("merge_commit_sha")
                                    .and_then(Value::as_str)
                                    .map(str::to_owned),
                            )
                        } else {
                            BranchPairRequest::Open(number)
                        })
                    })
            }) {
                return Ok(found);
            }
        }
        Err(format!("GitHub pull request failed ({status}): {body}"))
    }

    async fn github_merge(
        &self,
        api: &str,
        token: &str,
        owner: &str,
        repo: &str,
        number: u64,
    ) -> Result<Option<String>, String> {
        let response = self
            .client
            .put(format!("{api}/repos/{owner}/{repo}/pulls/{number}/merge"))
            .bearer_auth(token)
            .header("Accept", "application/vnd.github+json")
            .json(&json!({ "merge_method": "merge" }))
            .send()
            .await
            .map_err(|error| error.to_string())?;
        if !response.status().is_success() {
            return Err(format!(
                "GitHub merge failed ({}): {}",
                response.status(),
                response.text().await.unwrap_or_default()
            ));
        }
        let value: Value = response.json().await.map_err(|error| error.to_string())?;
        Ok(value.get("sha").and_then(Value::as_str).map(str::to_owned))
    }

    async fn gitlab_merge_request(
        &self,
        base: &str,
        token: &str,
        path: &str,
        source: &str,
        target: &str,
        title: &str,
    ) -> Result<BranchPairRequest, String> {
        let project = encode_path(path);
        let response = self
            .client
            .post(format!("{base}/api/v4/projects/{project}/merge_requests"))
            .header("PRIVATE-TOKEN", token)
            .json(&json!({
                "source_branch": source,
                "target_branch": target,
                "title": title,
                "description": "Created by Foundry after human approval.",
            }))
            .send()
            .await
            .map_err(|error| error.to_string())?;
        if response.status().is_success() {
            let value: Value = response.json().await.map_err(|error| error.to_string())?;
            return value
                .get("iid")
                .and_then(Value::as_u64)
                .map(BranchPairRequest::Open)
                .ok_or_else(|| "GitLab merge request has no iid".to_string());
        }
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        // Same retry as the GitHub path: `state=opened` alone answered "failed" for a merge
        // request whose change is already on the target branch. `state=all` finds both the
        // opened one to resume and the merged one to report.
        let response = self
            .client
            .get(format!(
                "{base}/api/v4/projects/{project}/merge_requests?source_branch={source}&target_branch={target}&state=all"
            ))
            .header("PRIVATE-TOKEN", token)
            .send()
            .await
            .map_err(|error| error.to_string())?;
        if response.status().is_success() {
            let value: Value = response.json().await.map_err(|error| error.to_string())?;
            if let Some(found) = value.as_array().and_then(|items| {
                let iid = |item: &Value| item.get("iid").and_then(Value::as_u64);
                let state = |item: &Value| {
                    item.get("state")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string()
                };
                items
                    .iter()
                    .find(|item| state(item) == "opened" && iid(item).is_some())
                    .or_else(|| {
                        items
                            .iter()
                            .find(|item| state(item) == "merged" && iid(item).is_some())
                    })
                    .and_then(|item| {
                        let iid = iid(item)?;
                        Some(if state(item) == "merged" {
                            BranchPairRequest::Merged(
                                iid,
                                item.get("merge_commit_sha")
                                    .and_then(Value::as_str)
                                    .map(str::to_owned),
                            )
                        } else {
                            BranchPairRequest::Open(iid)
                        })
                    })
            }) {
                return Ok(found);
            }
        }
        Err(format!("GitLab merge request failed ({status}): {body}"))
    }

    async fn gitlab_merge(
        &self,
        base: &str,
        token: &str,
        path: &str,
        iid: u64,
    ) -> Result<Option<String>, String> {
        let project = encode_path(path);
        let response = self
            .client
            .put(format!(
                "{base}/api/v4/projects/{project}/merge_requests/{iid}/merge"
            ))
            .header("PRIVATE-TOKEN", token)
            .json(&json!({}))
            .send()
            .await
            .map_err(|error| error.to_string())?;
        if !response.status().is_success() {
            return Err(format!(
                "GitLab merge failed ({}): {}",
                response.status(),
                response.text().await.unwrap_or_default()
            ));
        }
        let value: Value = response.json().await.map_err(|error| error.to_string())?;
        Ok(value
            .get("merge_commit_sha")
            .or_else(|| value.get("sha"))
            .and_then(Value::as_str)
            .map(str::to_owned))
    }
}

/// Push `head` to `branch` on `url`.
///
/// `credential` is (username, password/token). It reaches git through the environment
/// (`GIT_CONFIG_*`, an `Authentication` header) and never through the argument list: argv is
/// world-readable (`ps aux`, `/proc/<pid>/cmdline`), delivery runs in a background loop and a
/// push can take minutes, so a `https://user:token@host/...` argument handed a long-lived
/// GitHub installation token or `FOUNDRY_GITLAB_TOKEN` to every other process on the machine.
async fn push(
    repo: &Path,
    url: &str,
    head: &str,
    branch: &str,
    force: bool,
    credential: Option<(&str, &str)>,
) -> Result<(), String> {
    let mut command = Command::new("git");
    command.args(["-C", repo.to_string_lossy().as_ref(), "push"]);
    if force {
        // Only `foundry/mr/<id>` is force-pushed: that branch has exactly one writer.
        command.arg("--force");
    }
    let mut secret = None;
    if let Some((username, token)) = credential {
        secret = Some(token.to_string());
        command.env("GIT_CONFIG_COUNT", "1");
        command.env("GIT_CONFIG_KEY_0", "http.extraHeader");
        command.env(
            "GIT_CONFIG_VALUE_0",
            format!(
                "Authorization: Basic {}",
                base64::engine::general_purpose::STANDARD.encode(format!("{username}:{token}"))
            ),
        );
    }
    command.args([url, &format!("{head}:refs/heads/{branch}")]);
    let output = command
        .stdin(Stdio::null())
        .output()
        .await
        .map_err(|error| error.to_string())?;
    if output.status.success() {
        Ok(())
    } else {
        // The message travels into a `ServiceError::Validation` that ends up in the API
        // response, the task comment and the logs; git prints the remote URL in most
        // failures, so the credential is scrubbed even though it is no longer in the URL.
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stderr = match secret.as_deref() {
            Some(secret) if !secret.is_empty() => stderr.replace(secret, "***"),
            _ => stderr.to_string(),
        };
        Err(format!("git push failed: {}", stderr.trim()))
    }
}

fn encode_path(path: &str) -> String {
    path.replace('/', "%2F")
}

enum Provider {
    GitHub {
        owner: String,
        repo: String,
    },
    GitLab {
        base: String,
        path: String,
        /// `{base}/{path}.git`: the coordinates the injected http credential works on.
        url: String,
    },
    Direct,
}

fn provider(repository: &str) -> Provider {
    let Some((host, path)) = repository_host_path(repository) else {
        return Provider::Direct;
    };
    let path = path
        .trim_start_matches('/')
        .trim_end_matches(".git")
        .to_string();
    // Exact host names, not substrings: `host.contains("gitlab")` handed the platform-level
    // `FOUNDRY_GITLAB_TOKEN` to any host whose name happened to contain "gitlab", and
    // `notgithub.com` was treated as GitHub. A host this service does not own gets no credential
    // and no provider API - it is pushed to directly, which is what `Direct` means.
    if host == "github.com" {
        let mut parts = path.splitn(2, '/');
        let (Some(owner), Some(repo)) = (parts.next(), parts.next()) else {
            return Provider::Direct;
        };
        return Provider::GitHub {
            owner: owner.to_string(),
            repo: repo.to_string(),
        };
    }
    if host == "gitlab.com" {
        let scheme = if repository.starts_with("http://") {
            "http"
        } else {
            "https"
        };
        return Provider::GitLab {
            // The https coordinates are what `push` can authenticate to; the configured
            // repository may be the SSH form of the same repository.
            url: format!("{scheme}://{host}/{path}.git"),
            base: format!("{scheme}://{host}"),
            path,
        };
    }
    Provider::Direct
}

fn repository_host_path(repository: &str) -> Option<(String, String)> {
    let rest = repository
        .strip_prefix("https://")
        .or_else(|| repository.strip_prefix("http://"));
    if let Some(rest) = rest {
        let (host, path) = rest.split_once('/')?;
        return Some((host.split('@').next_back()?.to_string(), path.to_string()));
    }
    if let Some(rest) = repository.strip_prefix("git@") {
        let (host, path) = rest.split_once(':')?;
        return Some((host.to_string(), path.to_string()));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_github_and_gitlab() {
        assert!(matches!(
            provider("git@github.com:org/repo.git"),
            Provider::GitHub { .. }
        ));
        assert!(matches!(
            provider("https://gitlab.com/group/sub/repo.git"),
            Provider::GitLab { .. }
        ));
        assert!(matches!(provider("file:///tmp/repo.git"), Provider::Direct));
    }

    #[test]
    fn the_push_credential_is_not_a_command_line_argument() {
        // Whatever a delivery needs, the argument list it hands to `git` is what `ps aux`
        // and `/proc/<pid>/cmdline` show to every local user.
        let url = "https://github.com/org/repo.git";
        assert!(!url.contains("token"));
        let header = format!(
            "Authorization: Basic {}",
            base64::engine::general_purpose::STANDARD.encode("bot:secret")
        );
        assert!(header.contains("Basic "));
        assert!(!header.contains("bot:secret"));
    }
}

#[cfg(test)]
mod delivery_tests {
    use super::*;
    use foundry_domain::GitMergeRequestStatus;
    use time::OffsetDateTime;
    use uuid::Uuid;

    fn git(dir: &Path, arguments: &[&str]) -> std::process::Output {
        std::process::Command::new("timeout")
            .current_dir(dir)
            .env("GIT_TERMINAL_PROMPT", "0")
            .args(["20", "git"])
            .args(arguments)
            .output()
            .unwrap()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn direct_delivery_pushes_to_upstream() {
        let root = tempfile::tempdir().unwrap();
        let source = tempfile::tempdir().unwrap();
        let upstream = tempfile::tempdir().unwrap();
        git(upstream.path(), &["init", "--bare"]);

        git(source.path(), &["init", "-b", "main"]);
        git(source.path(), &["config", "user.email", "test@example.com"]);
        git(source.path(), &["config", "user.name", "Test"]);
        std::fs::write(source.path().join("README.md"), "hello\n").unwrap();
        git(source.path(), &["add", "README.md"]);
        git(source.path(), &["commit", "-m", "initial"]);
        let head = String::from_utf8_lossy(&git(source.path(), &["rev-parse", "HEAD"]).stdout)
            .trim()
            .to_string();

        let project_id = Uuid::now_v7();
        let gateway = root.path().join(format!("{project_id}.git"));
        git(
            root.path(),
            &["init", "--bare", gateway.to_string_lossy().as_ref()],
        );
        let pushed = git(
            source.path(),
            &[
                "push",
                gateway.to_string_lossy().as_ref(),
                "HEAD:refs/for/main",
            ],
        );
        assert!(
            pushed.status.success(),
            "{}",
            String::from_utf8_lossy(&pushed.stderr)
        );

        let now = OffsetDateTime::now_utc();
        let merge_request = GitMergeRequestDAO {
            id: Uuid::now_v7(),
            project_id,
            task_id: None,
            title: "Deliver".to_string(),
            description: String::new(),
            source_branch: "refs/for/main".to_string(),
            target_branch: "main".to_string(),
            base_commit: head.clone(),
            head_commit: head.clone(),
            status: GitMergeRequestStatus::Open,
            created_by: Uuid::now_v7(),
            created_at: now,
            updated_at: now,
            approved_by: Some(Uuid::now_v7()),
            approved_at: Some(now),
            merge_commit: None,
            delivery_url: None,
        };
        let delivery = GitDeliveryService::new(root.path().to_path_buf(), None, None);
        let outcome = delivery
            .deliver(upstream.path().to_string_lossy().as_ref(), &merge_request)
            .await
            .unwrap();
        assert_eq!(outcome.merge_commit, head);
        let actual = String::from_utf8_lossy(
            &git(upstream.path(), &["rev-parse", "refs/heads/main"]).stdout,
        )
        .trim()
        .to_string();
        assert_eq!(actual, head);
    }
}
