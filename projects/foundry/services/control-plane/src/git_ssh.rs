//! Per-agent SSH credentials for the Fornax-hosted Git repositories.
//!
//! Each agent account gets its own key pair. The private key is encrypted in
//! Postgres and returned only to that agent when its shell starts. sshd calls
//! `fornax-git-authorized-key`, which reads the active keys from Postgres, so
//! there is no generated `authorized_keys` file.

use base64::Engine as _;
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use ring::digest;
use ring::rand::{SecureRandom, SystemRandom};
use sqlx::{PgPool, Row};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::AsyncReadExt;
use tokio::sync::Mutex;
use uuid::Uuid;

const DEFAULT_HOST_KEY_FILES: &[&str] = &[
    "/etc/ssh/ssh_host_ed25519_key.pub",
    "/etc/ssh/ssh_host_ecdsa_key.pub",
    "/etc/ssh/ssh_host_rsa_key.pub",
];
const NONCE_LEN: usize = 12;

#[derive(Debug, Clone)]
pub struct GitSshCredential {
    pub url: String,
    pub public_key: String,
    pub private_key: String,
    pub known_hosts: String,
}

pub struct GitSsh {
    base: String,
    repos_root: PathBuf,
    pool: PgPool,
    master: [u8; 32],
    github: Option<Arc<crate::github_app::GitHubApp>>,
    lock: Mutex<()>,
}

impl GitSsh {
    pub fn new(
        foundry_dir: &Path,
        base: impl Into<String>,
        repos_root: PathBuf,
        pool: PgPool,
    ) -> Result<Self, String> {
        let master = load_master_key(foundry_dir)?;
        Ok(Self {
            base: base.into().trim_end_matches('/').to_string(),
            repos_root: absolute_path(repos_root),
            pool,
            master,
            github: None,
            lock: Mutex::new(()),
        })
    }

    /// Use the GitHub App credential broker for the initial HTTPS import.
    pub fn with_github(mut self, github: Option<Arc<crate::github_app::GitHubApp>>) -> Self {
        self.github = github;
        self
    }

    /// Return the key and repository URL for an agent's shell.
    ///
    /// The key belongs to the account, not to a task.
    pub async fn credential(
        &self,
        account_id: Uuid,
        project_id: Uuid,
    ) -> Result<GitSshCredential, String> {
        let _guard = self.lock.lock().await;
        crate::git_gateway::ensure_repo(&self.repos_root, project_id)
            .await
            .map_err(|error| format!("prepare Git repository: {error}"))?;

        let (public_key, private_key) = match self.load_key(account_id).await? {
            Some((public_key, private_key)) => (public_key, private_key),
            None => {
                let (public_key, private_key) = generate_keypair(account_id)?;
                let fingerprint = fingerprint(&public_key);
                let sealed = self.seal(private_key.as_bytes())?;
                sqlx::query(
                    "insert into agent_git_keys \
                     (account_id, public_key, private_key_ciphertext, fingerprint) \
                     values ($1, $2, $3, $4) \
                     on conflict (account_id) do update set \
                     public_key = excluded.public_key, \
                     private_key_ciphertext = excluded.private_key_ciphertext, \
                     fingerprint = excluded.fingerprint, \
                     created_at = now(), revoked_at = null",
                )
                .bind(account_id)
                .bind(&public_key)
                .bind(&sealed)
                .bind(&fingerprint)
                .execute(&self.pool)
                .await
                .map_err(|error| format!("store agent Git key: {error}"))?;
                (public_key, private_key)
            }
        };

        Ok(GitSshCredential {
            url: repository_url(&self.base, project_id),
            public_key,
            private_key,
            known_hosts: self.known_hosts()?,
        })
    }

    /// Remove the bare repository and import state of a deleted project.
    pub async fn remove_project(&self, project_id: Uuid) -> Result<(), String> {
        self.remove_project_repository(project_id)?;
        sqlx::query("delete from project_git_import where project_id = $1")
            .bind(project_id)
            .execute(&self.pool)
            .await
            .map_err(|error| format!("remove Git import state: {error}"))?;
        Ok(())
    }

    fn remove_project_repository(&self, project_id: Uuid) -> Result<(), String> {
        let repo = crate::git_gateway::repo_path(&self.repos_root, project_id);
        if !repo.starts_with(&self.repos_root) {
            return Err(format!(
                "refusing to remove Git repository outside {}: {}",
                self.repos_root.display(),
                repo.display()
            ));
        }
        match fs::remove_dir_all(&repo) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!("remove {}: {error}", repo.display())),
        }
    }

    /// The URL agents clone and push for this project.
    pub fn project_url(&self, project_id: Uuid) -> String {
        repository_url(&self.base, project_id)
    }

    async fn load_key(&self, account_id: Uuid) -> Result<Option<(String, String)>, String> {
        let row = sqlx::query(
            "select public_key, private_key_ciphertext from agent_git_keys \
             where account_id = $1 and revoked_at is null",
        )
        .bind(account_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|error| format!("load agent Git key: {error}"))?;
        let Some(row) = row else {
            return Ok(None);
        };
        let public_key: String = row
            .try_get("public_key")
            .map_err(|error| format!("read agent Git public key: {error}"))?;
        let sealed: Vec<u8> = row
            .try_get("private_key_ciphertext")
            .map_err(|error| format!("read agent Git private key: {error}"))?;
        Ok(Some((public_key, self.open(&sealed)?)))
    }

    fn known_hosts(&self) -> Result<String, String> {
        let (host, port) = parse_base(&self.base)?;
        let host = if port == 22 {
            host
        } else {
            format!("[{host}]:{port}")
        };
        let mut text = String::new();
        for path in DEFAULT_HOST_KEY_FILES {
            if let Ok(public) = fs::read_to_string(path) {
                text.push_str(&format!("{host} {}\n", public.trim()));
            }
        }
        if text.is_empty() {
            return Err(format!(
                "no host SSH public key found; looked in {}",
                DEFAULT_HOST_KEY_FILES.join(", ")
            ));
        }
        Ok(text)
    }

    fn seal(&self, plaintext: &[u8]) -> Result<Vec<u8>, String> {
        let mut nonce = [0u8; NONCE_LEN];
        SystemRandom::new()
            .fill(&mut nonce)
            .map_err(|_| "generate encryption nonce".to_string())?;
        let key = aead_key(&self.master)?;
        let mut ciphertext = plaintext.to_vec();
        key.seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce),
            Aad::empty(),
            &mut ciphertext,
        )
        .map_err(|_| "encrypt agent Git key".to_string())?;
        let mut out = Vec::with_capacity(NONCE_LEN + ciphertext.len());
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&ciphertext);
        Ok(out)
    }

    fn open(&self, sealed: &[u8]) -> Result<String, String> {
        if sealed.len() <= NONCE_LEN {
            return Err("invalid encrypted agent Git key".to_string());
        }
        let (nonce, ciphertext) = sealed.split_at(NONCE_LEN);
        let key = aead_key(&self.master)?;
        let mut plaintext = ciphertext.to_vec();
        let opened = key
            .open_in_place(
                Nonce::try_assume_unique_for_key(nonce)
                    .map_err(|_| "invalid encryption nonce".to_string())?,
                Aad::empty(),
                &mut plaintext,
            )
            .map_err(|_| "decrypt agent Git key".to_string())?;
        String::from_utf8(opened.to_vec()).map_err(|_| "agent Git key is not UTF-8".to_string())
    }
}

/// Progress of the initial import from the project's upstream repository.
#[derive(Debug, Clone)]
pub struct GitImportState {
    pub state: String,
    pub progress: u8,
    pub detail: String,
    pub error: String,
}

impl GitSsh {
    pub async fn import_state(&self, project_id: Uuid) -> Result<Option<GitImportState>, String> {
        let row = sqlx::query(
            "select state, progress, detail, error from project_git_import \
             where project_id = $1",
        )
        .bind(project_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|error| format!("load Git import state: {error}"))?;
        let Some(row) = row else {
            return Ok(None);
        };
        Ok(Some(GitImportState {
            state: row
                .try_get("state")
                .map_err(|error| format!("read Git import state: {error}"))?,
            progress: row.try_get::<i32, _>("progress").unwrap_or(0).clamp(0, 100) as u8,
            detail: row.try_get("detail").unwrap_or_default(),
            error: row.try_get("error").unwrap_or_default(),
        }))
    }

    /// Restart imports that were in flight when the control plane stopped.
    pub async fn resume_pending(self: &Arc<Self>) {
        let rows = sqlx::query(
            "select i.project_id, p.git_upstream, p.git_branch \
             from project_git_import i join projects p on p.id = i.project_id \
             where i.state in ('pending', 'fetching', 'failed')",
        )
        .fetch_all(&self.pool)
        .await;
        let rows = match rows {
            Ok(rows) => rows,
            Err(error) => {
                tracing::warn!(%error, "cannot list pending Git imports");
                return;
            }
        };
        for row in rows {
            let project_id: Uuid = match row.try_get("project_id") {
                Ok(id) => id,
                Err(_) => continue,
            };
            let upstream: String = row.try_get("git_upstream").unwrap_or_default();
            let branch: String = row.try_get("git_branch").unwrap_or_default();
            let this = Arc::clone(self);
            tokio::spawn(async move {
                this.start_import(project_id, upstream, branch).await;
            });
        }
    }

    pub(crate) async fn retry_import(self: &Arc<Self>, project_id: Uuid) -> Result<(), String> {
        let row = sqlx::query("select git_upstream, git_branch from projects where id = $1")
            .bind(project_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(|error| format!("load project Git settings: {error}"))?
            .ok_or_else(|| format!("project {project_id} does not exist"))?;
        let upstream: String = row.try_get("git_upstream").unwrap_or_default();
        let branch: String = row.try_get("git_branch").unwrap_or_default();
        self.write_import(project_id, "pending", 0, "等待重试", "")
            .await?;
        let this = Arc::clone(self);
        tokio::spawn(async move {
            this.start_import(project_id, upstream, branch).await;
        });
        Ok(())
    }

    /// Import `branch` from `upstream` into the project's hosted repository.
    async fn start_import(self: &Arc<Self>, project_id: Uuid, upstream: String, branch: String) {
        let upstream = upstream.trim().to_owned();
        if upstream.is_empty() {
            let _ = self
                .write_import(project_id, "ready", 100, "没有配置上游仓库", "")
                .await;
            return;
        }
        let repo = match crate::git_gateway::ensure_repo(&self.repos_root, project_id).await {
            Ok(repo) => repo,
            Err(error) => {
                let _ = self
                    .write_import(project_id, "failed", 0, "准备仓库失败", &error)
                    .await;
                return;
            }
        };
        if let Err(error) = self.configure_origin(&repo, &upstream).await {
            let _ = self
                .write_import(project_id, "failed", 0, "配置上游失败", &error)
                .await;
            return;
        }
        if !valid_branch(&branch) {
            let _ = self
                .write_import(
                    project_id,
                    "failed",
                    0,
                    "分支名无效",
                    &format!("invalid branch name: {branch}"),
                )
                .await;
            return;
        }
        if let Err(error) = self
            .write_import(project_id, "fetching", 0, "连接上游仓库", "")
            .await
        {
            tracing::warn!(project_id = %project_id, %error, "cannot record Git import state");
            return;
        }

        let refspec = format!("+refs/heads/{branch}:refs/heads/{branch}");
        let authorization = self.github_authorization(&upstream).await;
        let mut command = tokio::process::Command::new("git");
        command
            .arg("-C")
            .arg(&repo)
            .args([
                // A transfer that falls below 1 KiB/s for a minute is a dead
                // connection, not a slow one: abort instead of hanging forever.
                "-c",
                "http.lowSpeedLimit=1024",
                "-c",
                "http.lowSpeedTime=60",
                "fetch",
                "--progress",
                "--prune",
                "--no-tags",
                "origin",
                &refspec,
            ])
            .env("GIT_TERMINAL_PROMPT", "0")
            .env(
                "GIT_SSH_COMMAND",
                "ssh -oBatchMode=yes -oConnectTimeout=30 \
                 -oServerAliveInterval=30 -oServerAliveCountMax=4",
            )
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        if let Some(value) = authorization {
            // Keep the token in the child environment instead of the command
            // line so it never appears in process listings or error text.
            command
                .env("GIT_CONFIG_COUNT", "1")
                .env("GIT_CONFIG_KEY_0", "http.https://github.com/.extraheader")
                .env("GIT_CONFIG_VALUE_0", value);
        }
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(error) => {
                let _ = self
                    .write_import(
                        project_id,
                        "failed",
                        0,
                        "无法启动 git fetch",
                        &error.to_string(),
                    )
                    .await;
                return;
            }
        };
        let Some(mut stderr) = child.stderr.take() else {
            let _ = self
                .write_import(project_id, "failed", 0, "无法读取 git 输出", "")
                .await;
            return;
        };

        let mut chunk = [0u8; 4096];
        let mut pending: Vec<u8> = Vec::new();
        let mut tail = String::new();
        let mut last_progress: Option<u8> = Some(0);
        let mut last_detail = "连接上游仓库".to_string();
        let mut last_write = Instant::now() - Duration::from_secs(1);
        // A connection can stay ESTABLISHED while the peer stops sending. Git has no
        // read timeout of its own, so without this the import hangs forever at the
        // last reported percentage.
        const STALL_TIMEOUT: Duration = Duration::from_secs(5 * 60);
        loop {
            let read = match tokio::time::timeout(STALL_TIMEOUT, stderr.read(&mut chunk)).await {
                Ok(Ok(read)) => read,
                Ok(Err(error)) => {
                    let _ = self
                        .write_import(
                            project_id,
                            "failed",
                            0,
                            "读取 git 输出失败",
                            &error.to_string(),
                        )
                        .await;
                    return;
                }
                Err(_) => {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    let _ = self
                        .write_import(
                            project_id,
                            "failed",
                            last_progress.unwrap_or(0),
                            "上游仓库长时间没有响应",
                            &format!(
                                "git fetch produced no output for {}s",
                                STALL_TIMEOUT.as_secs()
                            ),
                        )
                        .await;
                    return;
                }
            };
            if read == 0 {
                break;
            }
            pending.extend_from_slice(&chunk[..read]);
            let mut start = 0;
            for index in 0..pending.len() {
                if pending[index] != b'\r' && pending[index] != b'\n' {
                    continue;
                }
                let segment = String::from_utf8_lossy(&pending[start..index]).into_owned();
                start = index + 1;
                let Some((progress, message)) = progress_update(&segment) else {
                    continue;
                };
                tail.push_str(&message);
                tail.push('\n');
                if tail.len() > 4096 {
                    let mut cut = tail.len() - 4096;
                    while !tail.is_char_boundary(cut) {
                        cut += 1;
                    }
                    tail.drain(..cut);
                }
                let detail_changed = message != last_detail;
                let progress_changed = progress != last_progress;
                if (progress_changed || detail_changed)
                    && last_write.elapsed() >= Duration::from_millis(300)
                {
                    let value = progress.or(last_progress).unwrap_or(0);
                    if let Err(error) = self
                        .write_import(project_id, "fetching", value, &message, "")
                        .await
                    {
                        tracing::warn!(project_id = %project_id, %error, "cannot record Git import progress");
                    }
                    last_progress = progress.or(last_progress);
                    last_detail = message;
                    last_write = Instant::now();
                }
            }
            pending.drain(..start);
        }

        let status = child.wait().await;
        let success = matches!(&status, Ok(status) if status.success());
        if !success {
            let code = match status {
                Ok(status) => status
                    .code()
                    .map(|code| code.to_string())
                    .unwrap_or_else(|| "signal".to_string()),
                Err(error) => error.to_string(),
            };
            let _ = self
                .write_import(
                    project_id,
                    "failed",
                    last_progress.unwrap_or(0),
                    "拉取失败",
                    &format!("git fetch exited with {code}\n{}", tail.trim()),
                )
                .await;
            return;
        }

        let branch_ref = format!("refs/heads/{branch}");
        let exists = tokio::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["rev-parse", "--verify", "--quiet", &branch_ref])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await
            .map(|status| status.success())
            .unwrap_or(false);
        if !exists {
            let _ = self
                .write_import(
                    project_id,
                    "failed",
                    100,
                    "上游没有指定分支",
                    &format!("upstream {upstream} has no branch {branch}"),
                )
                .await;
            return;
        }
        let _ = tokio::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["symbolic-ref", "HEAD", &branch_ref])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
        let _ = self
            .write_import(project_id, "ready", 100, "拉取完成", "")
            .await;
    }

    async fn configure_origin(&self, repo: &Path, upstream: &str) -> Result<(), String> {
        run_git_config(repo, "remote.origin.url", upstream).await?;
        run_git_config(
            repo,
            "remote.origin.fetch",
            "+refs/heads/*:refs/remotes/origin/*",
        )
        .await
    }

    /// GitHub App installation token as a Basic authorization header for the
    /// initial HTTPS import. Nothing is returned for non-GitHub upstreams.
    async fn github_authorization(&self, upstream: &str) -> Option<String> {
        let github = self.github.as_ref()?;
        let upstream = upstream.trim();
        if !(upstream.starts_with("https://github.com/")
            || upstream.starts_with("http://github.com/"))
        {
            return None;
        }
        match github.token_for_repo(upstream).await {
            Ok(credential) => {
                let value = base64::engine::general_purpose::STANDARD
                    .encode(format!("{}:{}", credential.username, credential.token));
                Some(format!("Authorization: Basic {value}"))
            }
            Err(error) => {
                tracing::warn!(
                    %error,
                    "GitHub App token unavailable; importing without credentials"
                );
                None
            }
        }
    }

    async fn write_import(
        &self,
        project_id: Uuid,
        state: &str,
        progress: u8,
        detail: &str,
        error: &str,
    ) -> Result<(), String> {
        sqlx::query(
            "insert into project_git_import \
             (project_id, state, progress, detail, error, updated_at) \
             values ($1, $2, $3, $4, $5, now()) \
             on conflict (project_id) do update set \
             state = excluded.state, progress = excluded.progress, \
             detail = excluded.detail, error = excluded.error, updated_at = now()",
        )
        .bind(project_id)
        .bind(state)
        .bind(i32::from(progress))
        .bind(detail)
        .bind(error)
        .execute(&self.pool)
        .await
        .map_err(|error| format!("store Git import state: {error}"))?;
        Ok(())
    }
}

/// Give an empty repository an initial empty commit on `branch` so downstream
/// clones can check the branch out.
async fn initialize_empty_repository(repo: &Path, branch: &str) -> Result<(), String> {
    let tree = run_git_stdout(repo, &["mktree"]).await?;
    let commit = tokio::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args([
            "-c",
            "user.name=Foundry",
            "-c",
            "user.email=foundry@localhost",
        ])
        .args([
            "commit-tree",
            tree.trim(),
            "-m",
            "Initialize project repository",
        ])
        .stdin(Stdio::null())
        .output()
        .await
        .map_err(|error| format!("run git commit-tree: {error}"))?;
    if !commit.status.success() {
        return Err(format!(
            "git commit-tree failed: {}",
            String::from_utf8_lossy(&commit.stderr).trim()
        ));
    }
    let commit = String::from_utf8_lossy(&commit.stdout).trim().to_string();
    let branch_ref = format!("refs/heads/{branch}");
    let output = tokio::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["update-ref", &branch_ref, &commit])
        .output()
        .await
        .map_err(|error| format!("run git update-ref: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "git update-ref failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let output = tokio::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["symbolic-ref", "HEAD", &branch_ref])
        .output()
        .await
        .map_err(|error| format!("run git symbolic-ref: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "git symbolic-ref failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(())
}

async fn run_git_stdout(repo: &Path, args: &[&str]) -> Result<String, String> {
    let output = tokio::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .await
        .map_err(|error| format!("run git {:?}: {error}", args))?;
    if !output.status.success() {
        return Err(format!(
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

async fn run_git_config(repo: &Path, key: &str, value: &str) -> Result<(), String> {
    let output = tokio::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["config", key, value])
        .output()
        .await
        .map_err(|error| format!("run git config: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "git config {key} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(())
}

fn valid_branch(branch: &str) -> bool {
    !branch.is_empty()
        && !branch.starts_with('-')
        && !branch.ends_with('/')
        && !branch.contains("..")
        && !branch.contains([' ', '\t', '\n', '\r', '~', '^', ':', '?', '*', '[', '\\'])
}

/// Parse one progress segment. `None` means the segment is empty.
fn progress_update(segment: &str) -> Option<(Option<u8>, String)> {
    let segment = segment.trim();
    if segment.is_empty() {
        return None;
    }
    let message = segment.chars().take(200).collect::<String>();
    let percent = segment.find('%').and_then(|index| {
        let digits = segment[..index]
            .chars()
            .rev()
            .take_while(char::is_ascii_digit)
            .collect::<String>()
            .chars()
            .rev()
            .collect::<String>();
        digits.parse::<u16>().ok()
    });
    let progress = if segment.contains("Receiving objects") {
        percent.map(|value| value.min(100) as u8)
    } else if segment.contains("Resolving deltas") {
        percent.map(|value| (90 + value.min(100) * 10 / 100) as u8)
    } else {
        None
    };
    Some((progress, message))
}

impl GitSsh {
    /// Create the hosted repository and start importing the upstream branch.
    pub async fn create_project_repository(
        self: &Arc<Self>,
        project_id: Uuid,
        upstream: &str,
        branch: &str,
    ) -> Result<String, String> {
        let repo = match crate::git_gateway::ensure_repo(&self.repos_root, project_id).await {
            Ok(repo) => repo,
            Err(error) => {
                let _ = self.remove_project(project_id).await;
                return Err(error);
            }
        };
        let upstream = upstream.trim();
        if !upstream.is_empty()
            && let Err(error) = self.configure_origin(&repo, upstream).await
        {
            let _ = self.remove_project(project_id).await;
            return Err(error);
        }
        let this = Arc::clone(self);
        if upstream.is_empty() {
            // An empty bare repository cannot be cloned with `--branch`, so
            // seed the configured branch with an empty commit.
            if !valid_branch(branch) {
                let _ = self.remove_project(project_id).await;
                return Err(format!("invalid branch name: {branch}"));
            }
            if let Err(error) = initialize_empty_repository(&repo, branch).await {
                let _ = self.remove_project(project_id).await;
                return Err(error);
            }
            self.write_import(project_id, "ready", 100, "没有配置上游仓库", "")
                .await?;
        } else {
            self.write_import(project_id, "fetching", 0, "连接上游仓库", "")
                .await?;
            let upstream = upstream.to_owned();
            let branch = branch.to_owned();
            tokio::spawn(async move {
                this.start_import(project_id, upstream, branch).await;
            });
        }
        Ok(self.project_url(project_id))
    }
}

/// Adapter object exposing [`GitSsh`] as the app and HTTP ports.
pub struct GitProjects {
    git: Arc<GitSsh>,
}

impl GitProjects {
    pub fn new(git: Arc<GitSsh>) -> Self {
        Self { git }
    }
}

#[async_trait::async_trait]
impl foundry_app::GitProvisioner for GitProjects {
    async fn create_repository(
        &self,
        project_id: Uuid,
        upstream: &str,
        branch: &str,
    ) -> Result<String, String> {
        self.git
            .create_project_repository(project_id, upstream, branch)
            .await
    }

    async fn remove_repository(&self, project_id: Uuid) -> Result<(), String> {
        self.git.remove_project(project_id).await
    }
}

#[async_trait::async_trait]
impl foundry_api_http::ProjectGitImport for GitProjects {
    async fn status(
        &self,
        project_id: Uuid,
    ) -> Result<Option<foundry_api_http::ProjectGitImportStatus>, String> {
        Ok(self.git.import_state(project_id).await?.map(|state| {
            foundry_api_http::ProjectGitImportStatus {
                state: state.state,
                progress: state.progress,
                detail: state.detail,
                error: state.error,
            }
        }))
    }

    async fn retry(&self, project_id: Uuid) -> Result<(), String> {
        self.git.retry_import(project_id).await
    }
}

fn aead_key(master: &[u8; 32]) -> Result<LessSafeKey, String> {
    let key = UnboundKey::new(&AES_256_GCM, master)
        .map_err(|_| "invalid AES-GCM master key".to_string())?;
    Ok(LessSafeKey::new(key))
}

fn load_master_key(foundry_dir: &Path) -> Result<[u8; 32], String> {
    let path = foundry_dir.join("arche-key-master");
    if !path.exists() {
        let legacy = foundry_dir.join("ds-key-master");
        if legacy.is_file() {
            let _ = fs::rename(&legacy, &path);
        }
    }
    if let Ok(bytes) = fs::read(&path) {
        return bytes
            .try_into()
            .map_err(|_| format!("{} must contain exactly 32 bytes", path.display()));
    }
    let mut key = [0u8; 32];
    SystemRandom::new()
        .fill(&mut key)
        .map_err(|_| "generate Git key master".to_string())?;
    write_atomic(&path, &key)?;
    set_mode(&path, 0o600)?;
    Ok(key)
}

fn generate_keypair(account_id: Uuid) -> Result<(String, String), String> {
    let dir = std::env::temp_dir().join(format!("fornax-key-{}", Uuid::now_v7()));
    ensure_private_dir(&dir)?;
    let key = dir.join("key");
    let result = (|| {
        run_ssh_keygen(&key, &format!("fornax-agent-{account_id}"))?;
        let public = fs::read_to_string(key.with_extension("pub"))
            .map_err(|error| format!("read generated public key: {error}"))?;
        let private = fs::read_to_string(&key)
            .map_err(|error| format!("read generated private key: {error}"))?;
        Ok((public, private))
    })();
    let _ = fs::remove_dir_all(&dir);
    result
}

fn fingerprint(public_key: &str) -> String {
    digest::digest(&digest::SHA256, public_key.trim().as_bytes())
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn run_ssh_keygen(path: &Path, comment: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        ensure_private_dir(parent)?;
    }
    let output = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-C", comment, "-f"])
        .arg(path)
        .output()
        .map_err(|error| format!("run ssh-keygen: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "ssh-keygen failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    set_mode(path, 0o600)?;
    set_mode(&path.with_extension("pub"), 0o644)?;
    Ok(())
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path.parent().ok_or_else(|| "missing parent".to_string())?;
    fs::create_dir_all(parent).map_err(|error| format!("create {}: {error}", parent.display()))?;
    let temp = parent.join(format!(".{}.tmp", Uuid::now_v7()));
    {
        let mut file = fs::File::create(&temp)
            .map_err(|error| format!("write {}: {error}", temp.display()))?;
        file.write_all(bytes)
            .map_err(|error| format!("write {}: {error}", temp.display()))?;
        file.sync_all()
            .map_err(|error| format!("sync {}: {error}", temp.display()))?;
    }
    fs::rename(&temp, path).map_err(|error| format!("rename {}: {error}", path.display()))?;
    Ok(())
}

fn absolute_path(path: PathBuf) -> PathBuf {
    if path.is_absolute() {
        return path;
    }
    std::env::current_dir()
        .map(|directory| directory.join(&path))
        .unwrap_or(path)
}

fn ensure_dir(path: &Path, mode: u32) -> Result<(), String> {
    fs::create_dir_all(path).map_err(|error| format!("create {}: {error}", path.display()))?;
    set_mode(path, mode)
}

fn ensure_private_dir(path: &Path) -> Result<(), String> {
    ensure_dir(path, 0o700)
}

fn set_mode(path: &Path, mode: u32) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
            .map_err(|error| format!("chmod {}: {error}", path.display()))?;
    }
    let _ = mode;
    Ok(())
}

fn repository_url(base: &str, project_id: Uuid) -> String {
    if base.starts_with("ssh://") {
        format!("{}/{project_id}.git", base.trim_end_matches('/'))
    } else {
        format!("{}:{project_id}.git", base.trim_end_matches(':'))
    }
}

fn parse_base(base: &str) -> Result<(String, u16), String> {
    if let Some(rest) = base.strip_prefix("ssh://") {
        let authority = rest.split('/').next().unwrap_or(rest);
        let host_port = authority
            .rsplit_once('@')
            .map(|(_, host)| host)
            .unwrap_or(authority);
        let (host, port) = match host_port.rsplit_once(':') {
            Some((host, port)) => (
                host.to_owned(),
                port.parse::<u16>()
                    .map_err(|error| format!("invalid SSH port: {error}"))?,
            ),
            None => (host_port.to_owned(), 22),
        };
        if host.is_empty() {
            return Err("Git SSH base has an empty host".to_string());
        }
        return Ok((host, port));
    }

    let host = base
        .rsplit_once('@')
        .map(|(_, host)| host)
        .filter(|host| !host.is_empty())
        .ok_or_else(|| format!("Git SSH base must be user@host or ssh://user@host: {base}"))?;
    Ok((host.to_owned(), 22))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ssh_base_with_a_custom_port() {
        assert_eq!(
            parse_base("ssh://fornax@127.0.0.1:2224").unwrap(),
            ("127.0.0.1".to_string(), 2224)
        );
    }

    #[tokio::test]
    async fn removes_a_project_repository() {
        let root = std::env::temp_dir().join(format!("fornax-git-test-{}", Uuid::now_v7()));
        let foundry = root.join("foundry");
        fs::create_dir_all(&foundry).unwrap();
        let repos = root.join("git");
        let project = Uuid::now_v7();
        let repo = crate::git_gateway::repo_path(&repos, project);
        fs::create_dir_all(&repo).unwrap();
        fs::write(repo.join("HEAD"), "ref: refs/heads/main\n").unwrap();

        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://localhost/fornax_test")
            .unwrap();
        let git = GitSsh::new(&foundry, "fornax@127.0.0.1", repos, pool).unwrap();

        git.remove_project_repository(project).unwrap();
        assert!(!repo.exists());
        git.remove_project_repository(project).unwrap();
        let _ = fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn seeds_an_empty_repository() {
        let dir = std::env::temp_dir().join(format!("fornax-git-empty-{}", Uuid::now_v7()));
        fs::create_dir_all(&dir).unwrap();
        let repo = dir.join("repo.git");
        let status = std::process::Command::new("git")
            .args(["init", "--bare", repo.to_string_lossy().as_ref()])
            .status()
            .unwrap();
        assert!(status.success());

        initialize_empty_repository(&repo, "main").await.unwrap();
        let commit = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["rev-parse", "--verify", "refs/heads/main"])
            .output()
            .unwrap();
        assert!(commit.status.success());
        let head = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["symbolic-ref", "HEAD"])
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&head.stdout).trim(),
            "refs/heads/main"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_fetch_progress() {
        let (progress, _) = progress_update("Receiving objects:  42% (42/100), 1.00 MiB").unwrap();
        assert_eq!(progress, Some(42));
        let (progress, _) = progress_update("Resolving deltas: 100% (5/5)").unwrap();
        assert_eq!(progress, Some(100));
        let (progress, _) = progress_update("remote: Counting objects").unwrap();
        assert_eq!(progress, None);
        assert!(progress_update("  ").is_none());
    }

    #[test]
    fn rejects_unsafe_branch_names() {
        assert!(valid_branch("main"));
        assert!(valid_branch("feature/foo-1"));
        assert!(!valid_branch(""));
        assert!(!valid_branch("-x"));
        assert!(!valid_branch("a..b"));
        assert!(!valid_branch("a b"));
        assert!(!valid_branch("a:b"));
        assert!(!valid_branch("a/"));
    }

    #[test]
    fn builds_scp_style_repository_urls() {
        assert_eq!(
            repository_url("fornax@127.0.0.1", Uuid::nil()),
            "fornax@127.0.0.1:00000000-0000-0000-0000-000000000000.git"
        );
        assert_eq!(
            repository_url("ssh://fornax@127.0.0.1", Uuid::nil()),
            "ssh://fornax@127.0.0.1/00000000-0000-0000-0000-000000000000.git"
        );
        assert_eq!(
            parse_base("fornax@127.0.0.1").unwrap(),
            ("127.0.0.1".to_string(), 22)
        );
    }
}
