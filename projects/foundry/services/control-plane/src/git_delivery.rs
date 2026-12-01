//! Delivers approved Git MRs to GitHub, GitLab or a plain Git remote.

use crate::github_app::GitHubApp;
use async_trait::async_trait;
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
        // No upstream: the hosted repository is the only copy, so move the
        // target branch directly.
        if repository.trim().is_empty() {
            update_target_branch(
                &repo,
                &merge_request.target_branch,
                &merge_request.head_commit,
            )
            .await?;
            return Ok(DeliveryOutcome {
                merge_commit: merge_request.head_commit.clone(),
                url: None,
            });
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
                let push_url =
                    inject_credential(&credential.url, &credential.username, &credential.token);
                push(&repo, &push_url, &merge_request.head_commit, &branch).await?;
                let number = self
                    .github_pull_request(
                        github.api_base(),
                        &credential.token,
                        &owner,
                        &name,
                        &branch,
                        &merge_request.target_branch,
                        &merge_request.title,
                    )
                    .await?;
                let merge_commit = self
                    .github_merge(github.api_base(), &credential.token, &owner, &name, number)
                    .await?;
                Ok(DeliveryOutcome {
                    merge_commit: merge_commit.unwrap_or_else(|| merge_request.head_commit.clone()),
                    url: Some(format!("https://github.com/{owner}/{name}/pull/{number}")),
                })
            }
            Provider::GitLab { base, path } => {
                let token = self
                    .gitlab_token
                    .as_ref()
                    .ok_or_else(|| "FOUNDRY_GITLAB_TOKEN is not configured".to_string())?;
                let push_url = inject_credential(repository, "oauth2", token);
                push(&repo, &push_url, &merge_request.head_commit, &branch).await?;
                let iid = self
                    .gitlab_merge_request(
                        &base,
                        token,
                        &path,
                        &branch,
                        &merge_request.target_branch,
                        &merge_request.title,
                    )
                    .await?;
                let merge_commit = self.gitlab_merge(&base, token, &path, iid).await?;
                Ok(DeliveryOutcome {
                    merge_commit: merge_commit.unwrap_or_else(|| merge_request.head_commit.clone()),
                    url: Some(format!("{base}/{path}/-/merge_requests/{iid}")),
                })
            }
            Provider::Direct => {
                push(
                    &repo,
                    repository,
                    &merge_request.head_commit,
                    &merge_request.target_branch,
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
    async fn github_pull_request(
        &self,
        api: &str,
        token: &str,
        owner: &str,
        repo: &str,
        head: &str,
        base: &str,
        title: &str,
    ) -> Result<u64, String> {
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
                .ok_or_else(|| "GitHub pull request has no number".to_string());
        }
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        let response = self
            .client
            .get(format!(
                "{api}/repos/{owner}/{repo}/pulls?head={owner}:{head}&base={base}&state=open"
            ))
            .bearer_auth(token)
            .header("Accept", "application/vnd.github+json")
            .send()
            .await
            .map_err(|error| error.to_string())?;
        if response.status().is_success() {
            let value: Value = response.json().await.map_err(|error| error.to_string())?;
            if let Some(number) = value
                .as_array()
                .and_then(|items| items.first())
                .and_then(|item| item.get("number"))
                .and_then(Value::as_u64)
            {
                return Ok(number);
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
    ) -> Result<u64, String> {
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
                .ok_or_else(|| "GitLab merge request has no iid".to_string());
        }
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        let response = self
            .client
            .get(format!(
                "{base}/api/v4/projects/{project}/merge_requests?source_branch={source}&target_branch={target}&state=opened"
            ))
            .header("PRIVATE-TOKEN", token)
            .send()
            .await
            .map_err(|error| error.to_string())?;
        if response.status().is_success() {
            let value: Value = response.json().await.map_err(|error| error.to_string())?;
            if let Some(iid) = value
                .as_array()
                .and_then(|items| items.first())
                .and_then(|item| item.get("iid"))
                .and_then(Value::as_u64)
            {
                return Ok(iid);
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

async fn update_target_branch(repo: &Path, branch: &str, head: &str) -> Result<(), String> {
    let output = Command::new("git")
        .args([
            "-C",
            repo.to_string_lossy().as_ref(),
            "update-ref",
            &format!("refs/heads/{branch}"),
            head,
        ])
        .stdin(Stdio::null())
        .output()
        .await
        .map_err(|error| error.to_string())?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "git update-ref failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

async fn push(repo: &Path, url: &str, head: &str, branch: &str) -> Result<(), String> {
    let output = Command::new("git")
        .args([
            "-C",
            repo.to_string_lossy().as_ref(),
            "push",
            "--force",
            url,
            &format!("{head}:refs/heads/{branch}"),
        ])
        .stdin(Stdio::null())
        .output()
        .await
        .map_err(|error| error.to_string())?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "git push failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

fn inject_credential(url: &str, username: &str, token: &str) -> String {
    if let Some(rest) = url.strip_prefix("https://") {
        return format!("https://{username}:{token}@{rest}");
    }
    if let Some(rest) = url.strip_prefix("http://") {
        return format!("http://{username}:{token}@{rest}");
    }
    url.to_string()
}

fn encode_path(path: &str) -> String {
    path.replace('/', "%2F")
}

enum Provider {
    GitHub { owner: String, repo: String },
    GitLab { base: String, path: String },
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
    if host.contains("github.com") {
        let mut parts = path.splitn(2, '/');
        let (Some(owner), Some(repo)) = (parts.next(), parts.next()) else {
            return Provider::Direct;
        };
        return Provider::GitHub {
            owner: owner.to_string(),
            repo: repo.to_string(),
        };
    }
    if host.contains("gitlab") {
        let scheme = if repository.starts_with("http://") {
            "http"
        } else {
            "https"
        };
        return Provider::GitLab {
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
    fn injects_credentials_into_https() {
        assert_eq!(
            inject_credential("https://github.com/org/repo.git", "bot", "secret"),
            "https://bot:secret@github.com/org/repo.git"
        );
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

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn delivery_without_upstream_updates_the_hosted_branch() {
        let root = tempfile::tempdir().unwrap();
        let source = tempfile::tempdir().unwrap();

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
        };
        let delivery = GitDeliveryService::new(root.path().to_path_buf(), None, None);
        let outcome = delivery.deliver("", &merge_request).await.unwrap();
        assert_eq!(outcome.merge_commit, head);
        assert!(outcome.url.is_none());
        let actual =
            String::from_utf8_lossy(&git(&gateway, &["rev-parse", "refs/heads/main"]).stdout)
                .trim()
                .to_string();
        assert_eq!(actual, head);
    }
}
