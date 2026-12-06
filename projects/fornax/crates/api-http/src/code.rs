//! Read-only access to a project's hosted Git repository.
//!
//! Reviewers use this through the `code` tool instead of cloning the
//! repository, so shells that never modify code do not spend disk on a
//! checkout. Only paths and file contents are exposed; writing is never
//! possible here.

use fornax_domain::valid_path;
use serde::Serialize;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, RwLock};
use uuid::Uuid;

const MAX_FILE_BYTES: usize = 1024 * 1024;
const DEFAULT_LINES: u32 = 400;
const MAX_LINES: u32 = 2000;
const MAX_TREE_ENTRIES: usize = 5000;
/// Commits whose exact text path set is kept.
///
/// Eviction drops the whole table rather than one entry: the cache exists so the repeated
/// batches of one review round share a set, and the reviews in flight are few compared with
/// this bound, so the simple clear costs at most one extra scan after a long-lived process has
/// served many commits.
const TEXT_CACHE_LEN: usize = 32;

type TextPathCache = Arc<RwLock<HashMap<(Uuid, String), Arc<BTreeSet<String>>>>>;

#[derive(Clone)]
pub struct CodeAccess {
    root: PathBuf,
    /// Exact text path sets keyed by `(project, commit)`. Reviewers ask for a
    /// new batch on every round; recomputing the set each time would reread
    /// every file in the repository.
    text_cache: TextPathCache,
}

#[derive(Debug, Clone, Serialize)]
pub struct CodeTreeEntry {
    /// Path relative to the repository root.
    pub path: String,
    pub name: String,
    /// `file`, `dir` or `link`.
    pub kind: String,
    /// Git blob SHA for files and links.
    pub blob_sha: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CodeTree {
    pub commit: String,
    pub path: String,
    pub entries: Vec<CodeTreeEntry>,
    /// The recursive listing exceeded `MAX_TREE_ENTRIES`.
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct CodeLine {
    pub number: u32,
    pub text: String,
}

/// The work branch shared by reviewers and the developer of one task.
#[derive(Debug, Clone, Serialize)]
pub struct TaskBranch {
    pub branch: String,
    pub base_commit: String,
    pub head_commit: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct CodeFile {
    pub commit: String,
    pub path: String,
    pub start_line: u32,
    pub end_line: u32,
    pub total_lines: u32,
    /// The file continues after `end_line` (`start_line`/`end_line` are the returned range,
    /// not the whole file).
    pub truncated: bool,
    pub lines: Vec<CodeLine>,
}

impl CodeAccess {
    /// Read the hosted bare repositories under `root` (`<root>/<project>.git`).
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            text_cache: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Turn a branch, tag or commit name into the commit id it names.
    pub async fn resolve_commit(
        &self,
        project_id: Uuid,
        reference: &str,
    ) -> Result<String, String> {
        let root = self.root.clone();
        let reference = reference.trim().to_string();
        blocking(move || resolve_commit_at(&root, project_id, &reference)).await
    }

    /// List one directory, or the whole subtree below `path` when `recursive`.
    ///
    /// `path` is repository-relative and leading/trailing slashes are ignored. A recursive
    /// listing is cut at `MAX_TREE_ENTRIES` entries and reports `truncated` when it was.
    pub async fn tree(
        &self,
        project_id: Uuid,
        reference: &str,
        path: &str,
        recursive: bool,
    ) -> Result<CodeTree, String> {
        let root = self.root.clone();
        let reference = reference.trim().to_string();
        let path = path.trim_matches('/').to_string();
        blocking(move || tree_at(&root, project_id, &reference, &path, recursive)).await
    }

    /// Whether a path at a revision is a `dir`, `file` or `link`.
    pub async fn kind(
        &self,
        project_id: Uuid,
        reference: &str,
        path: &str,
    ) -> Result<String, String> {
        let root = self.root.clone();
        let reference = reference.trim().to_string();
        let path = path.trim_matches('/').to_string();
        blocking(move || kind_at(&root, project_id, &reference, &path)).await
    }

    /// Resolve the Git blob SHA of one file at a revision.
    pub async fn blob_sha(
        &self,
        project_id: Uuid,
        reference: &str,
        path: &str,
    ) -> Result<String, String> {
        let root = self.root.clone();
        let reference = reference.trim().to_string();
        let path = path.trim().to_string();
        blocking(move || blob_sha_at(&root, project_id, &reference, &path)).await
    }

    /// Repository paths whose blob is text at a revision.
    ///
    /// Uses Git's binary heuristic to avoid reading large blobs, then applies
    /// the same UTF-8/control-character rules as `file`. The result is cached
    /// per commit because a reviewer asks for many batches at one head.
    pub async fn text_paths(
        &self,
        project_id: Uuid,
        reference: &str,
    ) -> Result<BTreeSet<String>, String> {
        let root = self.root.clone();
        let reference = reference.trim().to_string();
        let commit = {
            let root = root.clone();
            blocking(move || resolve_commit_at(&root, project_id, &reference)).await?
        };
        let key = (project_id, commit.clone());
        if let Some(cached) = self
            .text_cache
            .read()
            .expect("lock poisoned")
            .get(&key)
            .cloned()
        {
            return Ok((*cached).clone());
        }
        let paths = {
            let root = root.clone();
            let commit = commit.clone();
            blocking(move || text_paths_at_commit(&root, project_id, &commit)).await?
        };
        let cached = Arc::new(paths.clone());
        let mut cache = self.text_cache.write().expect("lock poisoned");
        if cache.len() >= TEXT_CACHE_LEN {
            cache.clear();
        }
        cache.insert(key, cached);
        Ok(paths)
    }

    /// Create (or reuse) the task's work branch at the target branch head.
    ///
    /// This only moves a Git ref in the hosted bare repository; no clone and no
    /// checkout are involved. An existing branch is never reset.
    pub async fn ensure_branch(
        &self,
        project_id: Uuid,
        branch: &str,
        target_branch: &str,
    ) -> Result<TaskBranch, String> {
        let root = self.root.clone();
        let branch = branch.trim().to_string();
        let target_branch = target_branch.trim().to_string();
        blocking(move || ensure_branch_at(&root, project_id, &branch, &target_branch)).await
    }

    /// Unified diff between any two commits of a project.
    pub async fn diff_commits(
        &self,
        project_id: Uuid,
        from: &str,
        to: &str,
    ) -> Result<String, String> {
        let root = self.root.clone();
        let from = from.trim().to_string();
        let to = to.trim().to_string();
        blocking(move || diff_commits_at(&root, project_id, &from, &to)).await
    }

    /// Follow a path/line from `old_commit` to `new_commit`. Returns `None`
    /// when the line (or file) was deleted or replaced.
    pub async fn map_line(
        &self,
        project_id: Uuid,
        old_commit: &str,
        new_commit: &str,
        path: &str,
        line: u32,
    ) -> Result<Option<(String, u32)>, String> {
        let root = self.root.clone();
        let old_commit = old_commit.trim().to_string();
        let new_commit = new_commit.trim().to_string();
        let path = path.to_string();
        blocking(move || map_line_at(&root, project_id, &old_commit, &new_commit, &path, line))
            .await
    }

    /// One page of a text file, counted in lines.
    ///
    /// `offset` is the first line to return and starts at 1 (missing means 1); `limit` is a
    /// number of lines, defaulting to `DEFAULT_LINES` and clamped to `MAX_LINES`. The result
    /// reports the returned range and whether lines follow it.
    pub async fn file(
        &self,
        project_id: Uuid,
        reference: &str,
        path: &str,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> Result<CodeFile, String> {
        let root = self.root.clone();
        let reference = reference.trim().to_string();
        let path = path.trim().to_string();
        blocking(move || file_at(&root, project_id, &reference, &path, offset, limit)).await
    }
}

async fn blocking<T, F>(work: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| error.to_string())?
}

fn repo_path(root: &Path, project_id: Uuid) -> PathBuf {
    root.join(format!("{project_id}.git"))
}

fn resolve_commit_at(root: &Path, project_id: Uuid, reference: &str) -> Result<String, String> {
    let repo = repo_path(root, project_id);
    if !repo.is_dir() {
        return Err(format!(
            "project repository {} does not exist",
            repo.display()
        ));
    }
    if !valid_ref(reference) {
        return Err(format!("invalid Git reference: {reference}"));
    }
    let output = git(
        &repo,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{reference}^{{commit}}"),
        ],
    )?;
    if !output.status.success() {
        return Err(format!("unknown Git reference: {reference}"));
    }
    let commit = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if commit.is_empty() {
        return Err(format!("unknown Git reference: {reference}"));
    }
    Ok(commit)
}

fn ensure_branch_at(
    root: &Path,
    project_id: Uuid,
    branch: &str,
    target_branch: &str,
) -> Result<TaskBranch, String> {
    let repo = repo_path(root, project_id);
    if !repo.is_dir() {
        return Err(format!(
            "project repository {} does not exist",
            repo.display()
        ));
    }
    if !valid_ref(target_branch) {
        return Err(format!("invalid target branch: {target_branch}"));
    }
    if !valid_ref(branch) {
        return Err(format!("invalid branch: {branch}"));
    }
    let base = resolve_commit_at(root, project_id, target_branch)?;
    let branch = branch.to_string();
    let branch_ref = format!("refs/heads/{branch}");
    let existing = git(&repo, &["rev-parse", "--verify", "--quiet", &branch_ref])?;
    let head = if existing.status.success() {
        String::from_utf8_lossy(&existing.stdout).trim().to_string()
    } else {
        let output = git(&repo, &["update-ref", &branch_ref, &base])?;
        if !output.status.success() {
            return Err(format!(
                "cannot create branch {branch}: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        base.clone()
    };
    Ok(TaskBranch {
        branch,
        base_commit: base,
        head_commit: head,
    })
}

fn diff_commits_at(root: &Path, project_id: Uuid, from: &str, to: &str) -> Result<String, String> {
    let repo = repo_path(root, project_id);
    if !repo.is_dir() {
        return Err(format!(
            "project repository {} does not exist",
            repo.display()
        ));
    }
    let from = resolve_commit_at(root, project_id, from)?;
    let to = resolve_commit_at(root, project_id, to)?;
    let output = git(
        &repo,
        &["diff", "--find-renames", "--no-color", &from, &to, "--"],
    )?;
    if !output.status.success() {
        return Err(format!(
            "git diff failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn map_line_at(
    root: &Path,
    project_id: Uuid,
    old_commit: &str,
    new_commit: &str,
    path: &str,
    line: u32,
) -> Result<Option<(String, u32)>, String> {
    if !valid_path(path) || line == 0 {
        return Err(format!("invalid anchor: {path}:{line}"));
    }
    let repo = repo_path(root, project_id);
    if !repo.is_dir() {
        return Err(format!(
            "project repository {} does not exist",
            repo.display()
        ));
    }
    let old_commit = resolve_commit_at(root, project_id, old_commit)?;
    let new_commit = resolve_commit_at(root, project_id, new_commit)?;
    if old_commit == new_commit {
        return Ok(Some((path.to_string(), line)));
    }
    let output = git(
        &repo,
        &[
            "diff",
            "--find-renames",
            "-U0",
            "--no-color",
            &old_commit,
            &new_commit,
            "--",
            path,
        ],
    )?;
    if !output.status.success() {
        return Err(format!(
            "git diff failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let patch = String::from_utf8_lossy(&output.stdout);
    let target = i64::from(line);
    let mut delta = 0i64;
    let mut new_path = path.to_string();
    let mut saw_file = false;
    for text in patch.lines() {
        if let Some(value) = text.strip_prefix("+++ b/") {
            new_path = value.to_string();
            saw_file = true;
            continue;
        }
        if text.starts_with("+++ /dev/null") {
            return Ok(None);
        }
        let Some(header) = text.strip_prefix("@@ ") else {
            continue;
        };
        let mut parts = header.split_whitespace();
        let old = parts.next().and_then(|value| value.strip_prefix('-'));
        let new = parts.next().and_then(|value| value.strip_prefix('+'));
        let Some((old_start, old_count)) = old.and_then(parse_hunk_range) else {
            continue;
        };
        let Some((_new_start, new_count)) = new.and_then(parse_hunk_range) else {
            continue;
        };
        if target < old_start {
            return Ok(Some((new_path, checked_line(target + delta)?)));
        }
        if old_count == 0 {
            // Insertion after `old_start`: that line itself is unchanged.
            if target <= old_start {
                return Ok(Some((new_path, checked_line(target + delta)?)));
            }
            delta += new_count;
            continue;
        }
        let old_end = old_start + old_count - 1;
        if target <= old_end {
            return Ok(None);
        }
        delta += new_count - old_count;
    }
    if !saw_file {
        // No textual change: the same line survives when the file still exists.
        let spec = format!("{new_commit}:{path}");
        let exists = git(&repo, &["cat-file", "-e", &spec])?;
        return Ok(exists.status.success().then(|| (path.to_string(), line)));
    }
    Ok(Some((new_path, checked_line(target + delta)?)))
}

fn parse_hunk_range(value: &str) -> Option<(i64, i64)> {
    let (start, count) = value.split_once(',').unwrap_or((value, "1"));
    Some((start.parse().ok()?, count.parse().ok()?))
}

fn checked_line(line: i64) -> Result<u32, String> {
    if line < 1 || line > i64::from(u32::MAX) {
        return Err(format!("mapped line {line} is outside the file"));
    }
    Ok(line as u32)
}

fn kind_at(root: &Path, project_id: Uuid, reference: &str, path: &str) -> Result<String, String> {
    if path.is_empty() {
        return Ok("dir".to_string());
    }
    if !valid_path(path) {
        return Err(format!("invalid path: {path}"));
    }
    let commit = resolve_commit_at(root, project_id, reference)?;
    let repo = repo_path(root, project_id);
    let spec = format!("{commit}:{path}");
    let output = git(&repo, &["cat-file", "-t", &spec])?;
    if !output.status.success() {
        return Err(format!("path does not exist: {path}"));
    }
    let kind = String::from_utf8_lossy(&output.stdout).trim().to_string();
    Ok(match kind.as_str() {
        "tree" => "dir",
        "blob" => "file",
        _ => "link",
    }
    .to_string())
}

fn text_paths_at_commit(
    root: &Path,
    project_id: Uuid,
    commit: &str,
) -> Result<BTreeSet<String>, String> {
    let repo = repo_path(root, project_id);
    let output = git(&repo, &["grep", "-I", "-l", "-e", "", commit])?;
    if !output.status.success() && output.status.code() != Some(1) {
        return Err(format!(
            "git grep failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let prefix = format!("{commit}:");
    let mut paths: Vec<String> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.strip_prefix(&prefix))
        .filter(|path| !path.contains('\n') && !path.contains('\r'))
        .map(str::to_string)
        .collect();
    paths.sort();
    paths.dedup();
    if paths.is_empty() {
        return Ok(BTreeSet::new());
    }

    // `git grep -I` only rejects NUL bytes. Read the matching blobs through one
    // batch process and apply the exact UTF-8/control rules from `file`.
    let mut child = Command::new("git")
        .arg("-C")
        .arg(&repo)
        .args(["cat-file", "--batch"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "false")
        .env("GIT_SSH_COMMAND", "ssh -oBatchMode=yes")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("run git cat-file: {error}"))?;
    // The child writes a whole blob per request. Writing every path before
    // reading any output deadlocks as soon as the first pipe fills: the child
    // blocks on stdout and stops reading stdin. Feed stdin from a writer thread
    // while `wait_with_output` drains stdout.
    let input: String = paths
        .iter()
        .map(|path| format!("{commit}:{path}\n"))
        .collect();
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| "git cat-file has no stdin".to_string())?;
    let writer = std::thread::spawn(move || {
        use std::io::Write as _;
        let _ = stdin.write_all(input.as_bytes());
    });
    let output = child
        .wait_with_output()
        .map_err(|error| format!("wait for git cat-file: {error}"))?;
    let _ = writer.join();
    if !output.status.success() {
        return Err(format!(
            "git cat-file failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let data = &output.stdout;
    let mut cursor = 0usize;
    let mut text = BTreeSet::new();
    for path in paths {
        let Some(header_end) = data[cursor..]
            .iter()
            .position(|byte| *byte == b'\n')
            .map(|index| cursor + index)
        else {
            return Err("truncated git cat-file header".to_string());
        };
        let header = String::from_utf8_lossy(&data[cursor..header_end]);
        cursor = header_end + 1;
        let mut fields = header.split(' ');
        let _oid = fields.next();
        let kind = fields.next().unwrap_or_default();
        if kind == "missing" {
            continue;
        }
        let size = fields
            .next()
            .and_then(|value| value.parse::<usize>().ok())
            .ok_or_else(|| format!("invalid git cat-file header: {header}"))?;
        let end = cursor
            .checked_add(size)
            .ok_or_else(|| "git cat-file size overflow".to_string())?;
        if end > data.len() {
            return Err("truncated git cat-file content".to_string());
        }
        let content = &data[cursor..end];
        cursor = end;
        if cursor < data.len() && data[cursor] == b'\n' {
            cursor += 1;
        }
        if kind == "blob" && size <= MAX_FILE_BYTES && is_text(content) {
            text.insert(path);
        }
    }
    Ok(text)
}

fn blob_sha_at(
    root: &Path,
    project_id: Uuid,
    reference: &str,
    path: &str,
) -> Result<String, String> {
    if !valid_path(path) {
        return Err(format!("invalid path: {path}"));
    }
    let commit = resolve_commit_at(root, project_id, reference)?;
    let repo = repo_path(root, project_id);
    let spec = format!("{commit}:{path}");
    let kind = git(&repo, &["cat-file", "-t", &spec])?;
    if !kind.status.success() {
        return Err(format!("path does not exist: {path}"));
    }
    if String::from_utf8_lossy(&kind.stdout).trim() != "blob" {
        return Err(format!("not a file: {path}"));
    }
    let output = git(&repo, &["rev-parse", "--verify", &spec])?;
    if !output.status.success() {
        return Err(format!(
            "cannot resolve blob for {path}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn tree_at(
    root: &Path,
    project_id: Uuid,
    reference: &str,
    path: &str,
    recursive: bool,
) -> Result<CodeTree, String> {
    let commit = resolve_commit_at(root, project_id, reference)?;
    if !path.is_empty() && !valid_path(path) {
        return Err(format!("invalid path: {path}"));
    }
    let repo = repo_path(root, project_id);
    let spec = if path.is_empty() {
        commit.clone()
    } else {
        format!("{commit}:{path}")
    };
    let kind = git(&repo, &["cat-file", "-t", &spec])?;
    if !kind.status.success() {
        return Err(format!("path does not exist: {path}"));
    }
    let kind_name = String::from_utf8_lossy(&kind.stdout).trim().to_string();
    let is_root_commit = path.is_empty() && kind_name == "commit";
    if kind_name != "tree" && !is_root_commit {
        return Err(format!("not a directory: {path}"));
    }
    let output = if recursive {
        git(&repo, &["ls-tree", "-r", "-z", &commit])?
    } else {
        git(&repo, &["ls-tree", "-z", &spec])?
    };
    if !output.status.success() {
        return Err(format!(
            "cannot list {path}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let prefix = if path.is_empty() {
        String::new()
    } else {
        format!("{path}/")
    };
    let mut entries = Vec::new();
    for entry in output.stdout.split(|byte| *byte == 0) {
        if entry.is_empty() {
            continue;
        }
        let text = String::from_utf8_lossy(entry);
        let Some((meta, name)) = text.split_once('\t') else {
            continue;
        };
        let mut fields = meta.split(' ');
        let _mode = fields.next();
        let object_kind = fields.next().unwrap_or_default();
        let blob_sha = fields.next().map(str::to_string);
        let kind = match object_kind {
            "tree" => "dir",
            "blob" => "file",
            _ => "link",
        };
        let entry_path = if recursive {
            // Recursive listings are root-relative.
            name.to_string()
        } else if path.is_empty() {
            name.to_string()
        } else {
            format!("{path}/{name}")
        };
        if recursive && !prefix.is_empty() && !entry_path.starts_with(&prefix) {
            continue;
        }
        let name = if recursive {
            entry_path
                .rsplit('/')
                .next()
                .unwrap_or(&entry_path)
                .to_string()
        } else {
            name.to_string()
        };
        entries.push(CodeTreeEntry {
            path: entry_path,
            name,
            kind: kind.to_string(),
            blob_sha: if kind == "dir" { None } else { blob_sha },
        });
    }
    let truncated = entries.len() > MAX_TREE_ENTRIES;
    entries.truncate(MAX_TREE_ENTRIES);
    if recursive {
        entries.sort_by(|left, right| left.path.to_lowercase().cmp(&right.path.to_lowercase()));
    } else {
        entries.sort_by(|left, right| {
            left.kind
                .cmp(&right.kind)
                .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
        });
    }
    Ok(CodeTree {
        commit,
        path: path.to_string(),
        entries,
        truncated,
    })
}

fn file_at(
    root: &Path,
    project_id: Uuid,
    reference: &str,
    path: &str,
    offset: Option<u32>,
    limit: Option<u32>,
) -> Result<CodeFile, String> {
    if !valid_path(path) {
        return Err(format!("invalid path: {path}"));
    }
    let commit = resolve_commit_at(root, project_id, reference)?;
    let repo = repo_path(root, project_id);
    let spec = format!("{commit}:{path}");
    let kind = git(&repo, &["cat-file", "-t", &spec])?;
    if !kind.status.success() {
        return Err(format!("path does not exist: {path}"));
    }
    if String::from_utf8_lossy(&kind.stdout).trim() != "blob" {
        return Err(format!("not a file: {path}"));
    }
    let size = git(&repo, &["cat-file", "-s", &spec])?;
    let size: usize = String::from_utf8_lossy(&size.stdout)
        .trim()
        .parse()
        .unwrap_or(0);
    if size > MAX_FILE_BYTES {
        return Err(format!("file is too large to display ({size} bytes)"));
    }
    let output = git(&repo, &["cat-file", "blob", &spec])?;
    if !output.status.success() {
        return Err(format!(
            "cannot read {path}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    if !is_text(&output.stdout) {
        return Err(format!("unsupported data format: {path}"));
    }
    let text = std::str::from_utf8(&output.stdout)
        .map_err(|_| format!("unsupported data format: {path}"))?;
    let total = text.lines().count().max(1) as u32;
    let start = offset.unwrap_or(1).max(1).min(total);
    let limit = limit.unwrap_or(DEFAULT_LINES).clamp(1, MAX_LINES);
    let end = start.saturating_add(limit - 1).min(total);
    let lines = text
        .lines()
        .enumerate()
        .skip(start as usize - 1)
        .take((end - start + 1) as usize)
        .map(|(index, text)| CodeLine {
            number: index as u32 + 1,
            text: text.to_string(),
        })
        .collect();
    Ok(CodeFile {
        commit,
        path: path.to_string(),
        start_line: start,
        end_line: end,
        total_lines: total,
        truncated: end < total,
        lines,
    })
}

/// The exact text contract used by `file` and by review candidate selection.
fn is_text(bytes: &[u8]) -> bool {
    if bytes.contains(&0) {
        return false;
    }
    let Ok(text) = std::str::from_utf8(bytes) else {
        return false;
    };
    !text
        .chars()
        .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\r' | '\t'))
}

fn git(repo: &Path, arguments: &[&str]) -> Result<std::process::Output, String> {
    Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(arguments)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "false")
        .env("GIT_SSH_COMMAND", "ssh -oBatchMode=yes")
        .output()
        .map_err(|error| format!("run git: {error}"))
}

/// Branch/tag/commit names accepted on the read path.
pub fn valid_ref(reference: &str) -> bool {
    !reference.is_empty()
        && reference.len() <= 256
        && !reference.starts_with('-')
        && !reference.contains("..")
        && !reference.contains(['^', '~', ':', '?', '*', '[', '\\', ' '])
        && !reference.chars().any(char::is_control)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unsafe_refs_and_accepts_branches() {
        assert!(valid_ref("main"));
        assert!(valid_ref("feature/x-1"));
        assert!(valid_ref("0123456789abcdef"));
        assert!(!valid_ref(""));
        assert!(!valid_ref("-x"));
        assert!(!valid_ref("a..b"));
        assert!(!valid_ref("a b"));
        assert!(!valid_ref("a:b"));
    }

    #[tokio::test]
    async fn maps_lines_and_detects_deleted_anchors() {
        let root = std::env::temp_dir().join(format!("code-map-{}", Uuid::now_v7()));
        let project = Uuid::now_v7();
        let repo = root.join(format!("{project}.git"));
        let work = root.join("work");
        std::fs::create_dir_all(&work).unwrap();
        let run_git = |dir: &std::path::Path, args: &[&str]| {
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
            String::from_utf8_lossy(&output.stdout).trim().to_string()
        };
        run_git(&work, &["init", "-b", "main"]);
        run_git(&work, &["config", "user.email", "test@example.com"]);
        run_git(&work, &["config", "user.name", "Test"]);
        run_git(&work, &["init", "--bare", repo.to_string_lossy().as_ref()]);
        std::fs::write(work.join("file.txt"), "a\nb\nc\n").unwrap();
        run_git(&work, &["add", "file.txt"]);
        run_git(&work, &["commit", "-m", "one"]);
        run_git(&work, &["push", repo.to_string_lossy().as_ref(), "main"]);
        let first = run_git(&work, &["rev-parse", "HEAD"]);
        std::fs::write(work.join("file.txt"), "a\nx\nb\nc\n").unwrap();
        run_git(&work, &["add", "file.txt"]);
        run_git(&work, &["commit", "-m", "insert"]);
        run_git(&work, &["push", repo.to_string_lossy().as_ref(), "main"]);
        let second = run_git(&work, &["rev-parse", "HEAD"]);
        std::fs::write(work.join("file.txt"), "a\nx\nc\n").unwrap();
        run_git(&work, &["add", "file.txt"]);
        run_git(&work, &["commit", "-m", "delete"]);
        run_git(&work, &["push", repo.to_string_lossy().as_ref(), "main"]);
        let third = run_git(&work, &["rev-parse", "HEAD"]);

        let access = CodeAccess::new(&root);
        assert_eq!(
            access
                .map_line(project, &first, &second, "file.txt", 2)
                .await
                .unwrap(),
            Some(("file.txt".to_string(), 3))
        );
        assert_eq!(
            access
                .map_line(project, &first, &third, "file.txt", 2)
                .await
                .unwrap(),
            None
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn rejects_every_non_text_file() {
        let root = std::env::temp_dir().join(format!("code-text-{}", Uuid::now_v7()));
        let project = Uuid::now_v7();
        let repo = root.join(format!("{project}.git"));
        let work = root.join("work");
        std::fs::create_dir_all(&work).unwrap();
        let run_git = |dir: &std::path::Path, args: &[&str]| {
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
            String::from_utf8_lossy(&output.stdout).trim().to_string()
        };
        run_git(&work, &["init", "-b", "main"]);
        run_git(&work, &["config", "user.email", "test@example.com"]);
        run_git(&work, &["config", "user.name", "Test"]);
        run_git(&work, &["init", "--bare", repo.to_string_lossy().as_ref()]);
        std::fs::write(work.join("text.txt"), "a\nb\n").unwrap();
        std::fs::write(work.join("nul.bin"), [0x61, 0x00, 0x62]).unwrap();
        std::fs::write(work.join("legacy.bin"), [0xff, 0xfe, 0xfd]).unwrap();
        std::fs::write(work.join("control.bin"), [0x01, 0x02, 0x03]).unwrap();
        run_git(&work, &["add", "."]);
        run_git(&work, &["commit", "-m", "files"]);
        run_git(&work, &["push", repo.to_string_lossy().as_ref(), "main"]);

        let access = CodeAccess::new(&root);
        assert!(
            access
                .file(project, "main", "text.txt", None, None)
                .await
                .is_ok()
        );
        for path in ["nul.bin", "legacy.bin", "control.bin"] {
            let error = access
                .file(project, "main", path, None, None)
                .await
                .expect_err(path);
            assert!(error.contains("unsupported data format"), "{path}: {error}");
        }
        let text_paths = access.text_paths(project, "main").await.unwrap();
        assert!(text_paths.contains("text.txt"), "{text_paths:?}");
        for path in ["nul.bin", "legacy.bin", "control.bin"] {
            assert!(!text_paths.contains(path), "{path} in {text_paths:?}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}
