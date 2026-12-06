//! Read-only access to a local Arche design repository for the console.
//!
//! Fornax owns the repository root. Each project is one Arche repository
//! under that root. The console reads committed snapshots, objects, document
//! fields and comments directly from the repository; a bare clone of the
//! project's Git repository supplies source snippets. No source code is
//! executed.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use fornax_app::{ArcheGateway, ArcheGatewayError};
use fornax_domain::{MergeRequestDiff, Project};
use fornax_web::{ArcheDetail, ArcheLine, ArcheOverview, ArcheSource};
use sha2::{Digest, Sha256};

mod repo;

/// Lines of context kept above and below the element's own range.
const SOURCE_CONTEXT: u32 = 18;
/// Most lines one source response may contain.
///
/// The window is cut here after the blob is read; `SOURCE_MAX_BYTES` is the independent read
/// bound (a response never needs more than this many lines, so a blob far larger than that
/// window is refused before it is read).
const SOURCE_MAX_LINES: u32 = 600;
/// Largest blob the source viewer reads. The response is cut to
/// `SOURCE_MAX_LINES`, so anything much larger than that window is refused
/// before it is read rather than after (see `read_blob`).
const SOURCE_MAX_BYTES: u64 = 2 * 1024 * 1024;

/// Characters kept when a commit id is abbreviated for display or a cache key.
const SHORT_HASH_LEN: usize = 12;

/// Repository collection root plus the source-clone cache.
#[derive(Clone)]
pub struct ArcheAccess {
    root: PathBuf,
    cache_root: Option<PathBuf>,
    /// One lock per source-cache key (`<project>-<url hash>`).
    ///
    /// The clone and every fetch are network calls, so a single process-wide lock put every
    /// project's source view behind whichever one was slowest - one unreachable remote stalled
    /// the console for all of them, for as long as git's own timeout. The state being
    /// protected is one cache directory, so the lock is per directory: two requests for the
    /// same clone still serialize (they would otherwise both write `.git`), and different
    /// projects proceed in parallel.
    git_locks: Arc<Mutex<HashMap<String, Arc<Mutex<()>>>>>,
}

impl ArcheAccess {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        let cache_root = fornax_shared::default_config_path()
            .and_then(|path| path.parent().map(|dir| dir.join("source-cache")));
        Self {
            root: root.into(),
            cache_root,
            git_locks: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// The lock for one cache key. The outer map is only held long enough to clone the `Arc`,
    /// so taking a per-key lock never blocks on another key's clone.
    fn cache_lock(&self, key: &str) -> Arc<Mutex<()>> {
        let mut locks = self
            .git_locks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Arc::clone(
            locks
                .entry(key.to_string())
                .or_insert_with(|| Arc::new(Mutex::new(()))),
        )
    }

    pub async fn branches(&self, project: &Project) -> Result<Vec<String>, String> {
        let access = self.clone();
        let project = project.clone();
        blocking(move || access.branches_blocking(&project)).await
    }

    pub async fn overview(&self, project: &Project, branch: &str) -> Result<ArcheOverview, String> {
        let access = self.clone();
        let project = project.clone();
        let branch = branch.to_owned();
        blocking(move || access.overview_blocking(&project, &branch)).await
    }

    pub async fn element(
        &self,
        project: &Project,
        hash: &str,
        branch: &str,
    ) -> Result<ArcheDetail, String> {
        let access = self.clone();
        let project = project.clone();
        let hash = hash.to_owned();
        let branch = branch.to_owned();
        blocking(move || access.element_blocking(&project, &hash, &branch)).await
    }

    pub async fn section(
        &self,
        project: &Project,
        hash: &str,
        branch: &str,
        qname: &str,
    ) -> Result<String, String> {
        let access = self.clone();
        let project = project.clone();
        let hash = hash.to_owned();
        let branch = branch.to_owned();
        let qname = qname.to_owned();
        blocking(move || access.section_blocking(&project, &hash, &branch, &qname)).await
    }

    pub async fn source(
        &self,
        project: &Project,
        hash: &str,
        branch: &str,
    ) -> Result<ArcheSource, String> {
        let access = self.clone();
        let project = project.clone();
        let hash = hash.to_owned();
        let branch = branch.to_owned();
        blocking(move || access.source_blocking(&project, &hash, &branch)).await
    }

    pub async fn image(&self, project: &Project, hash: &str) -> Result<(String, Vec<u8>), String> {
        let access = self.clone();
        let project = project.clone();
        let hash = hash.to_owned();
        blocking(move || access.image_blocking(&project, &hash)).await
    }

    fn repo_path(&self, project: &Project) -> Result<PathBuf, String> {
        let name =
            repo_name(&project.arche_url).ok_or_else(|| "项目还没有分配 Arche 仓库".to_string())?;
        let path = self.root.join(&name);
        if !path.is_dir() {
            return Err(format!("Arche 仓库不存在: {name}"));
        }
        if !path.join(".arche").is_dir() {
            return Err(format!("不是 Arche 仓库: {name}"));
        }
        Ok(path)
    }

    fn overview_blocking(&self, project: &Project, branch: &str) -> Result<ArcheOverview, String> {
        let path = self.repo_path(project)?;
        repo::overview(&path, branch)
    }

    fn element_blocking(
        &self,
        project: &Project,
        hash: &str,
        branch: &str,
    ) -> Result<ArcheDetail, String> {
        let path = self.repo_path(project)?;
        let mut detail = repo::detail(&path, hash, branch)?;
        if let Some(design) = detail.design.as_mut() {
            *design = rewrite_arche_images(design, &project.id.to_string());
        }
        Ok(detail)
    }

    fn section_blocking(
        &self,
        project: &Project,
        hash: &str,
        branch: &str,
        qname: &str,
    ) -> Result<String, String> {
        let path = self.repo_path(project)?;
        let markdown = repo::section(&path, hash, branch, qname)?;
        Ok(rewrite_arche_images(&markdown, &project.id.to_string()))
    }

    fn image_blocking(&self, project: &Project, hash: &str) -> Result<(String, Vec<u8>), String> {
        let path = self.repo_path(project)?;
        repo::image(&path, hash)
    }

    fn source_blocking(
        &self,
        project: &Project,
        hash: &str,
        branch: &str,
    ) -> Result<ArcheSource, String> {
        let path = self.repo_path(project)?;
        repo::source(self, &path, project, hash, branch)
    }

    fn ensure_source(&self, project: &Project, commit: &str) -> Result<PathBuf, String> {
        if project.git_repository.trim().is_empty() {
            return Err("项目没有配置 Git 仓库".to_string());
        }
        let cache_root = self
            .cache_root
            .as_ref()
            .ok_or_else(|| "无法确定源码缓存目录".to_string())?;
        fs::create_dir_all(cache_root).map_err(|error| error.to_string())?;
        let key = format!(
            "{}-{}",
            project.id,
            short_hash(project.git_repository.trim())
        );
        let dir = cache_root.join(&key);
        // The common case - the clone exists and already holds this commit - answers without
        // taking a lock at all.
        if dir.join("HEAD").is_file() && has_commit(&dir, commit) {
            return Ok(dir);
        }
        let lock = self.cache_lock(&key);
        let _guard = lock.lock().map_err(|error| error.to_string())?;
        // Another request may have finished the same clone while this one waited.
        if dir.join("HEAD").is_file() && has_commit(&dir, commit) {
            return Ok(dir);
        }

        // A project that changed its `git_repository` gets a different cache
        // key. Drop the clones of the previous URLs: they belong to this
        // project and no request can ever resolve to them again. Only the clone path does
        // this: the cleanup belongs to "a new directory is about to appear", not to every
        // source request, so a cache hit never scans the cache root.
        if let Ok(entries) = fs::read_dir(cache_root) {
            let prefix = format!("{}-", project.id);
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                if name.starts_with(&prefix) && entry.path() != dir {
                    let _ = fs::remove_dir_all(entry.path());
                }
            }
        }

        if !dir.join("HEAD").is_file() {
            if dir.exists() {
                fs::remove_dir_all(&dir)
                    .map_err(|error| format!("清理不完整的源码缓存 {}: {error}", dir.display()))?;
            }
            let output = git(
                None,
                &[
                    "clone",
                    "--bare",
                    "--quiet",
                    "--",
                    project.git_repository.trim(),
                    &dir.to_string_lossy(),
                ],
            )?;
            if !output.status.success() {
                let _ = fs::remove_dir_all(&dir);
                return Err(git_error("无法克隆源码仓库", &output));
            }
        }

        if has_commit(&dir, commit) {
            return Ok(dir);
        }
        let output = git(Some(&dir), &["fetch", "--quiet", "origin"])?;
        if !output.status.success() {
            return Err(git_error("无法从源码仓库拉取缺失的 commit", &output));
        }
        if !has_commit(&dir, commit) {
            return Err(format!(
                "源码仓库中没有 commit {}；可能还没有推送该提交",
                short_commit(commit)
            ));
        }
        Ok(dir)
    }

    fn branches_blocking(&self, project: &Project) -> Result<Vec<String>, String> {
        repo::branches(&self.repo_path(project)?)
    }

    fn branch_head_blocking(
        &self,
        project: &Project,
        branch: &str,
    ) -> Result<Option<String>, String> {
        repo::branch_head(&self.repo_path(project)?, branch)
    }

    fn is_ancestor_blocking(
        &self,
        project: &Project,
        ancestor: &str,
        descendant: &str,
    ) -> Result<bool, String> {
        repo::is_ancestor(&self.repo_path(project)?, ancestor, descendant)
    }

    fn diff_blocking(
        &self,
        project: &Project,
        from_commit: &str,
        to_commit: &str,
    ) -> Result<MergeRequestDiff, String> {
        repo::diff(&self.repo_path(project)?, from_commit, to_commit)
    }

    fn comment_count_blocking(
        &self,
        project: &Project,
        branch: &str,
        commit: &str,
    ) -> Result<usize, String> {
        repo::comment_count(&self.repo_path(project)?, branch, commit)
    }

    fn content_digest_blocking(&self, project: &Project, commit: &str) -> Result<String, String> {
        repo::content_digest(&self.repo_path(project)?, commit)
    }

    fn fast_forward_blocking(
        &self,
        project: &Project,
        target_branch: &str,
        expected_target: &str,
        source_commit: &str,
    ) -> Result<(), String> {
        repo::fast_forward(
            &self.repo_path(project)?,
            target_branch,
            expected_target,
            source_commit,
        )
    }

    fn delete_branch_blocking(&self, project: &Project, branch: &str) -> Result<(), String> {
        if branch.is_empty()
            || branch.starts_with('/')
            || branch.ends_with('/')
            || branch
                .split('/')
                .any(|part| part.is_empty() || part == "." || part == "..")
        {
            return Err(format!("invalid branch: {branch}"));
        }
        repo::delete_branch(&self.repo_path(project)?, branch)
    }
}

/// Run one blocking read off the async executor and keep only the error text.
///
/// Every read entry point is the same shape - clone the access, move the arguments into the
/// blocking task, hand the result back - and only the call target differs. Written out per
/// entry point, that shape existed about twenty times, so changing it (a timeout, a tracing
/// span) meant editing all of them, and the `ArcheGateway` implementation below kept its own
/// copy with a different error mapping. `code.rs` already has this helper.
async fn blocking<T, F>(work: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| error.to_string())?
}

#[async_trait::async_trait]
impl ArcheGateway for ArcheAccess {
    async fn branches(&self, project: &Project) -> Result<Vec<String>, ArcheGatewayError> {
        let access = self.clone();
        let project = project.clone();
        blocking(move || access.branches_blocking(&project))
            .await
            .map_err(ArcheGatewayError::Backend)
    }

    async fn branch_head(
        &self,
        project: &Project,
        branch: &str,
    ) -> Result<Option<String>, ArcheGatewayError> {
        let access = self.clone();
        let project = project.clone();
        let branch = branch.to_owned();
        blocking(move || access.branch_head_blocking(&project, &branch))
            .await
            .map_err(ArcheGatewayError::Backend)
    }

    async fn content_digest(
        &self,
        project: &Project,
        commit: &str,
    ) -> Result<String, ArcheGatewayError> {
        let access = self.clone();
        let project = project.clone();
        let commit = commit.to_owned();
        blocking(move || access.content_digest_blocking(&project, &commit))
            .await
            .map_err(ArcheGatewayError::Backend)
    }

    async fn is_ancestor(
        &self,
        project: &Project,
        ancestor: &str,
        descendant: &str,
    ) -> Result<bool, ArcheGatewayError> {
        let access = self.clone();
        let project = project.clone();
        let ancestor = ancestor.to_owned();
        let descendant = descendant.to_owned();
        blocking(move || access.is_ancestor_blocking(&project, &ancestor, &descendant))
            .await
            .map_err(ArcheGatewayError::Backend)
    }

    async fn diff(
        &self,
        project: &Project,
        from_commit: &str,
        to_commit: &str,
    ) -> Result<MergeRequestDiff, ArcheGatewayError> {
        let access = self.clone();
        let project = project.clone();
        let from_commit = from_commit.to_owned();
        let to_commit = to_commit.to_owned();
        blocking(move || access.diff_blocking(&project, &from_commit, &to_commit))
            .await
            .map_err(ArcheGatewayError::Backend)
    }

    async fn comment_count(
        &self,
        project: &Project,
        branch: &str,
        commit: &str,
    ) -> Result<usize, ArcheGatewayError> {
        let access = self.clone();
        let project = project.clone();
        let branch = branch.to_owned();
        let commit = commit.to_owned();
        blocking(move || access.comment_count_blocking(&project, &branch, &commit))
            .await
            .map_err(ArcheGatewayError::Backend)
    }

    async fn fast_forward(
        &self,
        project: &Project,
        target_branch: &str,
        expected_target: &str,
        source_commit: &str,
    ) -> Result<(), ArcheGatewayError> {
        let access = self.clone();
        let project = project.clone();
        let target_branch = target_branch.to_owned();
        let expected_target = expected_target.to_owned();
        let source_commit = source_commit.to_owned();
        let result = blocking(move || {
            access.fast_forward_blocking(&project, &target_branch, &expected_target, &source_commit)
        })
        .await;
        match result {
            Ok(()) => Ok(()),
            Err(message) if message.contains("已经前进") || message.contains("快进") => {
                Err(ArcheGatewayError::Conflict(message))
            }
            Err(message) => Err(ArcheGatewayError::Backend(message)),
        }
    }

    async fn delete_branch(
        &self,
        project: &Project,
        branch: &str,
    ) -> Result<(), ArcheGatewayError> {
        let access = self.clone();
        let project = project.clone();
        let branch = branch.to_owned();
        blocking(move || access.delete_branch_blocking(&project, &branch))
            .await
            .map_err(ArcheGatewayError::Backend)
    }
}

fn language_for_path(path: &str) -> String {
    let extension = path
        .rsplit('/')
        .next()
        .and_then(|name| name.rsplit_once('.'))
        .map(|(_, extension)| extension)
        .unwrap_or_default();
    match extension {
        "rs" => "rust",
        "c" => "c",
        "cc" | "cpp" | "cxx" | "hpp" | "hh" | "hxx" => "cpp",
        "h" => "c",
        "py" => "python",
        "ts" => "typescript",
        "tsx" => "tsx",
        "js" => "javascript",
        "jsx" => "jsx",
        "go" => "go",
        "java" => "java",
        "kt" | "kts" => "kotlin",
        "rb" => "ruby",
        "cs" => "csharp",
        "php" => "php",
        "swift" => "swift",
        "scala" => "scala",
        "m" | "mm" => "objc",
        _ => "",
    }
    .to_owned()
}

/// Turn content-addressed `arche://<hash>` references into console image URLs.
fn rewrite_arche_images(markdown: &str, project_id: &str) -> String {
    markdown.replace("arche://", &format!("/projects/{project_id}/arche/images/"))
}

fn repo_name(url: &str) -> Option<String> {
    let url = url.trim();
    if url.is_empty() {
        return None;
    }
    let path = if let Some(index) = url.find("://") {
        let rest = &url[index + 3..];
        rest.split_once('/').map(|(_, path)| path)?
    } else {
        url.trim_end_matches('/')
    };
    if path.split('/').any(|part| part == ".." || part == ".") {
        return None;
    }
    let last = path.trim_end_matches('/').rsplit('/').next()?;
    let name = percent_decode(last);
    valid_repo_name(&name).then_some(name)
}

fn valid_repo_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && !name.contains("..")
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).unwrap_or("");
            if let Ok(byte) = u8::from_str_radix(hex, 16) {
                out.push(byte);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Cache-key hash of a source repository URL, abbreviated to `SHORT_HASH_LEN`.
fn short_hash(value: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(value.as_bytes());
    to_hex_hash(&hasher.finalize())[..SHORT_HASH_LEN].to_string()
}

fn to_hex_hash(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn git(cwd: Option<&Path>, args: &[&str]) -> Result<std::process::Output, String> {
    let mut command = Command::new("git");
    if let Some(cwd) = cwd {
        command.arg("-C").arg(cwd);
    }
    // Bound how long a transfer may stall. Without this, a remote that accepts the connection
    // and then trickles (or stops) keeps `clone`/`fetch` alive for as long as the kernel keeps
    // the socket open, which is minutes - and this runs inside `spawn_blocking`, holding the
    // cache lock for that project.
    command.args([
        "-c",
        "http.lowSpeedLimit=1000",
        "-c",
        "http.lowSpeedTime=30",
    ]);
    command
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "false")
        // The remote address comes from `projects.git_repository`, which the
        // project owner sets. `git clone` also understands `ext::` (runs the
        // rest of the URL as a shell command) and local paths (reads any
        // repository on this host); the address is validated when it is stored,
        // and this keeps git from honouring a transport that slipped through or
        // was stored before that check existed.
        .env("GIT_ALLOW_PROTOCOL", "https:ssh")
        .env("GIT_PROTOCOL_FROM_USER", "0");
    if std::env::var_os("GIT_SSH_COMMAND").is_none() {
        command.env(
            "GIT_SSH_COMMAND",
            "ssh -oBatchMode=yes -oConnectTimeout=10 -oServerAliveInterval=15 -oServerAliveCountMax=4",
        );
    }
    command
        .output()
        .map_err(|error| format!("无法运行 git: {error}"))
}

fn git_error(message: &str, output: &std::process::Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let detail = stderr.trim();
    if detail.is_empty() {
        message.to_string()
    } else {
        format!("{message}: {detail}")
    }
}

fn has_commit(dir: &Path, commit: &str) -> bool {
    let spec = format!("{commit}^{{commit}}");
    git(Some(dir), &["cat-file", "-e", &spec])
        .map(|output| output.status.success())
        .unwrap_or(false)
}

fn read_blob(dir: &Path, commit: &str, path: &str) -> Result<String, String> {
    let spec = format!("{commit}:{path}");
    // The bound belongs on the reading side, not on the response: `git cat-file blob`
    // hands the whole object over, and `source_lines` then indexes every line before the
    // 600-line window is cut out of it. A large generated file (or a vendored bundle) that
    // an element points at therefore allocated its full size in the control plane, which
    // serves every project from this process: a few of those in parallel was enough to
    // abort the whole host. Read the size first and refuse what the window cannot use.
    let size = git(Some(dir), &["cat-file", "-s", &spec])?;
    if !size.status.success() {
        return Err(git_error(&format!("无法读取 {path} 的源码大小"), &size));
    }
    let size: u64 = String::from_utf8_lossy(&size.stdout)
        .trim()
        .parse()
        .map_err(|_| format!("无法解析 {path} 的源码大小"))?;
    if size > SOURCE_MAX_BYTES {
        return Err(format!(
            "{path} 有 {size} 字节，超过源码查看上限 {SOURCE_MAX_BYTES} 字节"
        ));
    }
    let output = git(Some(dir), &["cat-file", "blob", &spec])?;
    if !output.status.success() {
        return Err(git_error(&format!("无法读取 {} 的源码", path), &output));
    }
    if output.stdout.contains(&0) {
        return Err("该文件是二进制，无法显示源码".to_string());
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn source_lines(
    text: &str,
    commit: &str,
    path: &str,
    start_line: u32,
    end_line: u32,
) -> Result<ArcheSource, String> {
    let lines: Vec<&str> = text.lines().collect();
    let total = lines.len() as u32;
    if total == 0 {
        return Err("源码文件为空".to_string());
    }
    let (highlight_start, highlight_end) = if end_line == 0 {
        (0, 0)
    } else {
        (
            start_line.max(1).min(total),
            end_line.max(start_line).min(total),
        )
    };
    let first = if highlight_start == 0 {
        1
    } else {
        highlight_start.saturating_sub(SOURCE_CONTEXT).max(1)
    };
    let mut last = if highlight_end == 0 {
        total
    } else {
        highlight_end.saturating_add(SOURCE_CONTEXT).min(total)
    };
    if last < first {
        last = first;
    }
    if last - first + 1 > SOURCE_MAX_LINES {
        last = first + SOURCE_MAX_LINES - 1;
    }

    let mut out = Vec::with_capacity((last - first + 1) as usize);
    for number in first..=last {
        let text = lines[(number - 1) as usize];
        out.push(ArcheLine {
            number,
            text: text.to_owned(),
            in_element: highlight_start != 0
                && number >= highlight_start
                && number <= highlight_end,
        });
    }
    Ok(ArcheSource {
        commit: commit.to_owned(),
        path: path.to_owned(),
        start_line: highlight_start,
        end_line: highlight_end,
        first_line: first,
        last_line: last,
        total_lines: total,
        lines: out,
    })
}

/// A commit id abbreviated to `SHORT_HASH_LEN` characters, for error text.
fn short_commit(commit: &str) -> &str {
    &commit[..commit.len().min(SHORT_HASH_LEN)]
}
