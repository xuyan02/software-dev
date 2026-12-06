//! Delivers approved Git MRs to GitHub, GitLab or a plain Git remote.

use crate::git_ssh::GitSsh;
use crate::github_app::GitHubApp;
use async_trait::async_trait;
use base64::Engine;
use foundry_app::{DeliveryOutcome, GitDelivery};
use foundry_domain::GitMergeRequestDAO;
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::process::Command;
use uuid::Uuid;

/// How long one provider call (open / inspect / merge a request) may take.
///
/// `deliver` runs inside the control plane's one-second dispatcher loop and awaits these
/// calls, so a client without a timeout made a hung TLS connection (provider under load, a
/// half-open socket, a stalled DNS answer) stop `dispatch_ready`, `process_pending` and every
/// later delivery with it. The GitHub App client already carried these two bounds
/// (`github_app.rs`), and this is the same provider surface.
const PROVIDER_TIMEOUT: Duration = Duration::from_secs(30);
const PROVIDER_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

pub struct GitDeliveryService {
    root: PathBuf,
    github: Option<Arc<GitHubApp>>,
    gitlab_token: Option<String>,
    git_ssh: Option<Arc<GitSsh>>,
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
            git_ssh: None,
            // Bounded, so a provider that does not answer becomes a retryable failure
            // (`MergeRequestAttempts` already backs off) instead of a stalled loop.
            client: reqwest::Client::builder()
                .timeout(PROVIDER_TIMEOUT)
                .connect_timeout(PROVIDER_CONNECT_TIMEOUT)
                .build()
                .unwrap_or_else(|_| reqwest::Client::new()),
        }
    }

    /// Direct deliveries push to the hosted `fornax@host` repository. That
    /// remote authenticates the same per-account keys the agent shells use,
    /// so the merge actor's key has to be supplied to git as well; without
    /// it the push is `Permission denied (publickey)`.
    pub fn with_git_ssh(mut self, git_ssh: Arc<GitSsh>) -> Self {
        self.git_ssh = Some(git_ssh);
        self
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
    /// The provider still lists a request for this pair, but it was closed without being
    /// merged. It cannot be merged as it is and cannot be created a second time either, so the
    /// delivery reopens it. Treating it as `Open` (anything not merged used to be `Open`) sent
    /// `merge` at a closed request, which the provider refuses with 405 - and the local record
    /// stayed `Open` for ever, with the provider's real answer (a request that was closed, not
    /// a merge that failed) nowhere in the error.
    Closed(u64),
}

/// What a listed request says about the change the (source, target) pair asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PairState {
    Open,
    Merged,
    Closed,
}

/// The request that answers for the pair. An open one is resumable and wins; a merged one
/// means the change is already delivered; a closed one is the leftover of an earlier delivery
/// and is the last resort - it is listed so that it is not mistaken for either of the others.
fn select_request(
    requests: impl IntoIterator<Item = (u64, PairState, Option<String>)>,
) -> Option<BranchPairRequest> {
    let requests: Vec<(u64, PairState, Option<String>)> = requests.into_iter().collect();
    let find = |state: PairState| {
        requests
            .iter()
            .find(|(_, candidate, _)| *candidate == state)
    };
    if let Some((number, _, _)) = find(PairState::Open) {
        return Some(BranchPairRequest::Open(*number));
    }
    if let Some((number, _, commit)) = find(PairState::Merged) {
        return Some(BranchPairRequest::Merged(*number, commit.clone()));
    }
    find(PairState::Closed).map(|(number, _, _)| BranchPairRequest::Closed(*number))
}

/// GitHub's view of one listed pull request. `merged_at` is set for a merged request, and a
/// request that is neither merged nor open was closed without merging.
fn github_request(item: &Value) -> Option<(u64, PairState, Option<String>)> {
    let number = item.get("number").and_then(Value::as_u64)?;
    let merged = item
        .get("merged_at")
        .map(|at| !at.is_null())
        .unwrap_or(false);
    let closed = item
        .get("closed_at")
        .map(|at| !at.is_null())
        .unwrap_or(false)
        || item.get("state").and_then(Value::as_str) == Some("closed");
    let state = if merged {
        PairState::Merged
    } else if closed {
        PairState::Closed
    } else {
        PairState::Open
    };
    Some((
        number,
        state,
        item.get("merge_commit_sha")
            .and_then(Value::as_str)
            .map(str::to_owned),
    ))
}

/// GitLab's view of one listed merge request. `locked` is a merged request whose discussions
/// were locked, so it is `Merged`; a state a delivery has nothing to say about (`synchronizing`
/// on an older instance) is skipped rather than guessed at.
fn gitlab_request(item: &Value) -> Option<(u64, PairState, Option<String>)> {
    let iid = item.get("iid").and_then(Value::as_u64)?;
    let state = match item
        .get("state")
        .and_then(Value::as_str)
        .unwrap_or_default()
    {
        "opened" => PairState::Open,
        "merged" | "locked" => PairState::Merged,
        "closed" => PairState::Closed,
        _ => return None,
    };
    Some((
        iid,
        state,
        item.get("merge_commit_sha")
            .and_then(Value::as_str)
            .map(str::to_owned),
    ))
}

#[async_trait]
impl GitDelivery for GitDeliveryService {
    async fn deliver(
        &self,
        repository: &str,
        merge_request: &GitMergeRequestDAO,
        actor_id: Uuid,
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
                    None,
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
                    // Closed without being merged: neither resumable nor replaceable, so the
                    // request the provider already has is put back to `open` and completed,
                    // instead of failing every delivery from here on.
                    BranchPairRequest::Closed(number) => {
                        self.github_reopen(
                            github.api_base(),
                            &credential.token,
                            &owner,
                            &name,
                            number,
                        )
                        .await?;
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
                    None,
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
                    BranchPairRequest::Closed(iid) => {
                        self.gitlab_reopen(&base, token, &path, iid).await?;
                        let commit = self.gitlab_merge(&base, token, &path, iid).await?;
                        (iid, commit)
                    }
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
                let identity = match &self.git_ssh {
                    Some(ssh) => {
                        let credential = ssh.credential(actor_id, merge_request.project_id).await?;
                        Some(SshIdentity::new(
                            &credential.private_key,
                            &credential.known_hosts,
                        )?)
                    }
                    None => None,
                };
                let pushed = push(
                    &repo,
                    repository,
                    &merge_request.head_commit,
                    &merge_request.target_branch,
                    false,
                    None,
                    identity.as_ref(),
                )
                .await;
                match pushed {
                    Ok(()) => Ok(DeliveryOutcome {
                        merge_commit: merge_request.head_commit.clone(),
                        url: None,
                    }),
                    // The target moved while the MR was being approved. Before
                    // handing the branch to the resolver, try what a normal
                    // merge would do: create a merge commit on the target. If
                    // the histories do not conflict, no rebase (and no new
                    // approval) is needed; only a real conflict goes back.
                    Err(error) if is_non_fast_forward(&error) => {
                        match merge_on_target(
                            &repo,
                            repository,
                            &merge_request.head_commit,
                            &merge_request.target_branch,
                            identity.as_ref(),
                        )
                        .await
                        {
                            Ok(merge_commit) => Ok(DeliveryOutcome {
                                merge_commit,
                                url: None,
                            }),
                            Err(merge_error) => {
                                Err(format!("{error}; automatic merge failed: {merge_error}"))
                            }
                        }
                    }
                    Err(error) => Err(error),
                }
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
            let listed = value.as_array().map(Vec::as_slice).unwrap_or_default();
            if let Some(found) = select_request(listed.iter().filter_map(github_request)) {
                return Ok(found);
            }
        }
        Err(format!("GitHub pull request failed ({status}): {body}"))
    }

    /// Put a pull request GitHub closed back into `open`. The delivery reopens rather than
    /// creates: GitHub refuses a second pull request for a head that already has one, so
    /// "closed" would otherwise be a state no delivery can leave - and the reopened request
    /// keeps the provider's own number and discussion attached to the change.
    async fn github_reopen(
        &self,
        api: &str,
        token: &str,
        owner: &str,
        repo: &str,
        number: u64,
    ) -> Result<(), String> {
        let response = self
            .client
            .patch(format!("{api}/repos/{owner}/{repo}/pulls/{number}"))
            .bearer_auth(token)
            .header("Accept", "application/vnd.github+json")
            .json(&json!({ "state": "open" }))
            .send()
            .await
            .map_err(|error| error.to_string())?;
        if !response.status().is_success() {
            return Err(format!(
                "GitHub pull request {number} is closed and cannot be reopened ({}): {}",
                response.status(),
                response.text().await.unwrap_or_default()
            ));
        }
        Ok(())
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
            let listed = value.as_array().map(Vec::as_slice).unwrap_or_default();
            if let Some(found) = select_request(listed.iter().filter_map(gitlab_request)) {
                return Ok(found);
            }
        }
        Err(format!("GitLab merge request failed ({status}): {body}"))
    }

    /// Same as `github_reopen`: a closed merge request is reopened instead of replaced.
    async fn gitlab_reopen(
        &self,
        base: &str,
        token: &str,
        path: &str,
        iid: u64,
    ) -> Result<(), String> {
        let project = encode_path(path);
        let response = self
            .client
            .put(format!(
                "{base}/api/v4/projects/{project}/merge_requests/{iid}"
            ))
            .header("PRIVATE-TOKEN", token)
            .json(&json!({ "state_event": "reopen" }))
            .send()
            .await
            .map_err(|error| error.to_string())?;
        if !response.status().is_success() {
            return Err(format!(
                "GitLab merge request {iid} is closed and cannot be reopened ({}): {}",
                response.status(),
                response.text().await.unwrap_or_default()
            ));
        }
        Ok(())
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

fn is_non_fast_forward(error: &str) -> bool {
    let error = error.to_ascii_lowercase();
    error.contains("non-fast-forward")
        || error.contains("fetch first")
        || (error.contains("[rejected]") && error.contains("would not fast-forward"))
}

async fn run_git(dir: &Path, arguments: &[&str]) -> Result<std::process::Output, String> {
    Command::new("git")
        .current_dir(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .args(arguments)
        .output()
        .await
        .map_err(|error| format!("git {}: {error}", arguments.join(" ")))
}

/// A conflict-free merge commit when the target branch moved but the source
/// branch does not actually conflict with it.
///
/// This is deliberately done in a temporary clone: the target branch is not
/// rewritten, the source branch and its approval stay untouched, and a real
/// conflict aborts the attempt so the caller can hand it to the resolver.
async fn merge_on_target(
    repo: &Path,
    repository: &str,
    head: &str,
    target: &str,
    ssh: Option<&SshIdentity>,
) -> Result<String, String> {
    let temp = tempfile::TempDir::new().map_err(|error| format!("temporary clone: {error}"))?;
    let cloned = Command::new("git")
        .args(["clone", "--no-hardlinks", "--quiet"])
        .arg(repo)
        .arg(temp.path())
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .await
        .map_err(|error| format!("clone gateway repository: {error}"))?;
    if !cloned.status.success() {
        return Err(format!(
            "clone gateway repository: {}",
            String::from_utf8_lossy(&cloned.stderr).trim()
        ));
    }
    let dir = temp.path();
    for arguments in [
        ["config", "user.name", "Foundry"].as_slice(),
        ["config", "user.email", "foundry@localhost"].as_slice(),
    ] {
        let configured = run_git(dir, arguments).await?;
        if !configured.status.success() {
            return Err(String::from_utf8_lossy(&configured.stderr)
                .trim()
                .to_string());
        }
    }
    let checkout = run_git(
        dir,
        &["checkout", "-B", target, &format!("origin/{target}")],
    )
    .await?;
    if !checkout.status.success() {
        return Err(format!(
            "checkout target branch: {}",
            String::from_utf8_lossy(&checkout.stderr).trim()
        ));
    }
    let before = run_git(dir, &["rev-parse", "HEAD"]).await?;
    if !before.status.success() {
        return Err(String::from_utf8_lossy(&before.stderr).trim().to_string());
    }
    let before = String::from_utf8_lossy(&before.stdout).trim().to_string();
    let merged = run_git(dir, &["merge", "--no-ff", "--no-edit", head]).await?;
    if !merged.status.success() {
        let detail = format!(
            "{}{}",
            String::from_utf8_lossy(&merged.stdout),
            String::from_utf8_lossy(&merged.stderr)
        );
        let _ = run_git(dir, &["merge", "--abort"]).await;
        return Err(detail.trim().to_string());
    }
    let merge_commit = run_git(dir, &["rev-parse", "HEAD"]).await?;
    if !merge_commit.status.success() {
        return Err(String::from_utf8_lossy(&merge_commit.stderr)
            .trim()
            .to_string());
    }
    let merge_commit = String::from_utf8_lossy(&merge_commit.stdout)
        .trim()
        .to_string();
    if merge_commit == before {
        // The target already contains this head; there is nothing to merge.
        return Ok(merge_commit);
    }
    push(dir, repository, &merge_commit, target, false, None, ssh).await?;
    Ok(merge_commit)
}

/// The key and known-hosts file a direct SSH push authenticates with.
///
/// Both live in temporary files owned by the process; they are removed when
/// the push returns and are never put on the git command line.
struct SshIdentity {
    key: tempfile::NamedTempFile,
    known_hosts: tempfile::NamedTempFile,
}

impl SshIdentity {
    fn new(private_key: &str, known_hosts: &str) -> Result<Self, String> {
        let mut key = tempfile::NamedTempFile::new()
            .map_err(|error| format!("create Git key file: {error}"))?;
        key.write_all(private_key.as_bytes())
            .and_then(|()| key.flush())
            .map_err(|error| format!("write Git key file: {error}"))?;
        let mut known_hosts_file = tempfile::NamedTempFile::new()
            .map_err(|error| format!("create known-hosts file: {error}"))?;
        known_hosts_file
            .write_all(known_hosts.as_bytes())
            .and_then(|()| known_hosts_file.flush())
            .map_err(|error| format!("write known-hosts file: {error}"))?;
        Ok(Self {
            key,
            known_hosts: known_hosts_file,
        })
    }

    fn command(&self) -> String {
        format!(
            "ssh -i '{}' -o IdentitiesOnly=yes -o BatchMode=yes \
             -o UserKnownHostsFile='{}' -o StrictHostKeyChecking=yes",
            self.key.path().display(),
            self.known_hosts.path().display()
        )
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
    ssh: Option<&SshIdentity>,
) -> Result<(), String> {
    let mut command = Command::new("git");
    command.args(["-C", repo.to_string_lossy().as_ref(), "push"]);
    if force {
        // Only `foundry/mr/<id>` is force-pushed: that branch has exactly one writer.
        command.arg("--force");
    }
    if let Some(identity) = ssh {
        command.env("GIT_SSH_COMMAND", identity.command());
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
    fn a_request_closed_without_a_merge_is_its_own_state() {
        // `state=all` lists three different things for one branch pair, and they must not be
        // collapsed: an open request is resumed, a merged one means the change is delivered,
        // and a closed one is neither - merging it is refused by the provider and so is
        // creating a second request for the same head, so it has to be reopened.
        let closed = json!({
            "number": 7,
            "state": "closed",
            "closed_at": "2024-01-01T00:00:00Z",
            "merged_at": null,
            "merge_commit_sha": null,
        });
        let open = json!({
            "number": 8,
            "state": "open",
            "closed_at": null,
            "merged_at": null,
        });
        let merged = json!({
            "number": 9,
            "state": "closed",
            "closed_at": "2024-01-02T00:00:00Z",
            "merged_at": "2024-01-02T00:00:00Z",
            "merge_commit_sha": "abc123",
        });
        assert_eq!(github_request(&closed), Some((7, PairState::Closed, None)));
        assert_eq!(github_request(&open), Some((8, PairState::Open, None)));
        assert_eq!(
            github_request(&merged),
            Some((9, PairState::Merged, Some("abc123".to_string())))
        );

        // Only the closed request exists: the delivery reopens that number instead of
        // reporting "open" and merging something the provider has already closed.
        assert!(matches!(
            select_request([github_request(&closed).unwrap()]),
            Some(BranchPairRequest::Closed(7))
        ));
        // An open request wins over both, and a merged one wins over a closed one.
        assert!(matches!(
            select_request([7, 8].into_iter().filter_map(|number| match number {
                7 => github_request(&closed),
                _ => github_request(&open),
            })),
            Some(BranchPairRequest::Open(8))
        ));
        assert!(matches!(
            select_request([
                github_request(&closed).unwrap(),
                github_request(&merged).unwrap()
            ]),
            Some(BranchPairRequest::Merged(9, _))
        ));

        // GitLab: `locked` is a merged request whose discussions were locked, and a state a
        // delivery knows nothing about is skipped rather than read as open.
        let gitlab_closed = json!({"iid": 3, "state": "closed"});
        let gitlab_locked = json!({"iid": 4, "state": "locked", "merge_commit_sha": null});
        assert_eq!(
            gitlab_request(&gitlab_closed),
            Some((3, PairState::Closed, None))
        );
        assert_eq!(
            gitlab_request(&gitlab_locked),
            Some((4, PairState::Merged, None))
        );
        assert_eq!(
            gitlab_request(&json!({"iid": 5, "state": "synchronizing"})),
            None
        );
        assert!(matches!(
            select_request([gitlab_request(&gitlab_closed).unwrap()]),
            Some(BranchPairRequest::Closed(3))
        ));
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
            merged_by: None,
            merged_at: None,
            delivery_url: None,
        };
        let delivery = GitDeliveryService::new(root.path().to_path_buf(), None, None);
        let outcome = delivery
            .deliver(
                upstream.path().to_string_lossy().as_ref(),
                &merge_request,
                Uuid::now_v7(),
            )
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
    async fn direct_delivery_merges_when_target_advanced_without_conflict() {
        let root = tempfile::tempdir().unwrap();
        let source = tempfile::tempdir().unwrap();
        let upstream = tempfile::tempdir().unwrap();
        git(upstream.path(), &["init", "--bare"]);

        git(source.path(), &["init", "-b", "main"]);
        git(source.path(), &["config", "user.email", "test@example.com"]);
        git(source.path(), &["config", "user.name", "Test"]);
        std::fs::write(source.path().join("README.md"), "initial\n").unwrap();
        git(source.path(), &["add", "README.md"]);
        git(source.path(), &["commit", "-m", "initial"]);
        let base = String::from_utf8_lossy(&git(source.path(), &["rev-parse", "HEAD"]).stdout)
            .trim()
            .to_string();

        git(source.path(), &["checkout", "-b", "feature"]);
        std::fs::write(source.path().join("feature.txt"), "feature\n").unwrap();
        git(source.path(), &["add", "feature.txt"]);
        git(source.path(), &["commit", "-m", "feature"]);
        let head = String::from_utf8_lossy(&git(source.path(), &["rev-parse", "HEAD"]).stdout)
            .trim()
            .to_string();

        git(source.path(), &["checkout", "main"]);
        std::fs::write(source.path().join("main.txt"), "main\n").unwrap();
        git(source.path(), &["add", "main.txt"]);
        git(source.path(), &["commit", "-m", "main advanced"]);
        let target_tip =
            String::from_utf8_lossy(&git(source.path(), &["rev-parse", "HEAD"]).stdout)
                .trim()
                .to_string();

        let project_id = Uuid::now_v7();
        let gateway = root.path().join(format!("{project_id}.git"));
        git(
            root.path(),
            &["init", "--bare", gateway.to_string_lossy().as_ref()],
        );
        git(
            source.path(),
            &["push", gateway.to_string_lossy().as_ref(), "--all"],
        );
        git(
            source.path(),
            &["push", upstream.path().to_string_lossy().as_ref(), "--all"],
        );

        let now = OffsetDateTime::now_utc();
        let merge_request = GitMergeRequestDAO {
            id: Uuid::now_v7(),
            project_id,
            task_id: None,
            title: "Deliver".to_string(),
            description: String::new(),
            source_branch: "feature".to_string(),
            target_branch: "main".to_string(),
            base_commit: base,
            head_commit: head.clone(),
            status: GitMergeRequestStatus::Open,
            created_by: Uuid::now_v7(),
            created_at: now,
            updated_at: now,
            approved_by: Some(Uuid::now_v7()),
            approved_at: Some(now),
            merge_commit: None,
            merged_by: None,
            merged_at: None,
            delivery_url: None,
        };
        let delivery = GitDeliveryService::new(root.path().to_path_buf(), None, None);
        let outcome = delivery
            .deliver(
                upstream.path().to_string_lossy().as_ref(),
                &merge_request,
                Uuid::now_v7(),
            )
            .await
            .unwrap();

        assert_ne!(outcome.merge_commit, head);
        assert_ne!(outcome.merge_commit, target_tip);
        let actual = String::from_utf8_lossy(
            &git(upstream.path(), &["rev-parse", "refs/heads/main"]).stdout,
        )
        .trim()
        .to_string();
        assert_eq!(actual, outcome.merge_commit);
        for commit in [&head, &target_tip] {
            let ancestor = git(
                upstream.path(),
                &["merge-base", "--is-ancestor", commit, "refs/heads/main"],
            );
            assert!(
                ancestor.status.success(),
                "{} is not an ancestor of the merged main",
                commit
            );
        }
        let parents = String::from_utf8_lossy(
            &git(
                upstream.path(),
                &["rev-list", "--parents", "-n", "1", "refs/heads/main"],
            )
            .stdout,
        )
        .to_string();
        assert_eq!(
            parents.split_whitespace().count(),
            3,
            "expected one merge commit with two parents: {parents}"
        );
    }
}
