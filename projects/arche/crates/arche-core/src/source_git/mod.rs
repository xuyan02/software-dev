//! The read-only source Git checkout a repository can carry.
//!
//! An Arche repository can name a source Git URL (`arche init --source`, a clone of a
//! project that has one). The commands under `arche source` synchronise that checkout:
//! they run `git`, manage `source.git`/the worktree under `.arche`, write the exclude
//! list that keeps `.arche` itself out of the checkout, and turn the Git tree into
//! objects of the repository.
//!
//! This is a subsystem of its own, with its own failure modes (a missing `git`, a
//! dirty worktree, a renamed file the sync has to follow) and its own external
//! process. It reads and writes the object graph, but nothing here is about the
//! object graph's rules: that is why it lives here and not with the store, the
//! snapshots or the maintenance locks of the repository itself.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::Ordering;

use anyhow::{Context, Result, bail};

use super::{
    DocFieldValue, Repository, WORKTREE_COUNTER, doc_fields, git_commit_hex, object_file,
    object_source_path, parent_path, parse_git_commit, run_git,
};
use crate::hash::{GitCommit, ObjectHash, SymbolHash};
use crate::object::{Object, ObjectList, TechnicalDirectory, TechnicalFile};
use crate::snapshot::{Snapshot, SnapshotName};
use crate::source::SourcePath;

mod exclude;
mod sync;
mod worktree;

/// Which git directory a source command uses, and which worktree it treats as the
/// files.
///
/// Almost every command runs in the worktree and uses its own `.git`. The migration of
/// a linked layout builds the repository that replaces it in a directory beside the
/// workspace and checks it against the workspace's files, before that repository takes
/// the place of the linked pointer: that needs a git directory which is not the
/// worktree's own yet.
#[derive(Clone, Copy)]
enum SourceRepo<'a> {
    /// The worktree's own `.git` - a directory, or the file a linked worktree has.
    Worktree(&'a Path),
    /// A git directory built elsewhere, applied to the worktree that is to take it over.
    Staged {
        git_dir: &'a Path,
        work_tree: &'a Path,
    },
}

impl<'a> SourceRepo<'a> {
    fn command(self) -> Command {
        let mut command = Command::new("git");
        match self {
            Self::Worktree(path) => {
                command.arg("-C").arg(path);
            }
            Self::Staged { git_dir, work_tree } => {
                command.arg("-C").arg(work_tree);
                command
                    .env("GIT_DIR", git_dir)
                    .env("GIT_WORK_TREE", work_tree);
            }
        }
        command
    }

    fn work_tree(self) -> &'a Path {
        match self {
            Self::Worktree(path) => path,
            Self::Staged { work_tree, .. } => work_tree,
        }
    }
}

impl Repository {
    pub fn source_fetch(&self) -> Result<()> {
        let url = self.source_url().context("repository has no source URL")?;
        let root_git = self.root().join(".git");
        if root_git.is_dir() {
            self.set_source_origin(url)?;
            self.fetch_source_refs()?;
            self.ensure_source_exclude()?;
            return Ok(());
        }
        if root_git.is_file() {
            self.migrate_linked_source(url)?;
            return Ok(());
        }
        self.init_normal_source(url)?;
        let _ = fs::remove_dir_all(self.source_cache());
        Ok(())
    }

    fn init_normal_source(&self, url: &str) -> Result<()> {
        let mut command = Command::new("git");
        command.arg("init").arg("--quiet").arg(self.root());
        run_git(command, "init source")?;
        self.set_source_origin(url)?;
        self.fetch_source_refs()?;
        self.checkout_source_default()?;
        self.ensure_source_exclude()?;
        Ok(())
    }

    fn set_source_origin(&self, url: &str) -> Result<()> {
        if url.trim().is_empty() {
            bail!("source URL must not be empty");
        }
        let output = Command::new("git")
            .arg("-C")
            .arg(self.root())
            .args(["remote", "get-url", "origin"])
            .output()
            .context("read source remote")?;
        let has_origin = output.status.success();
        let current = String::from_utf8_lossy(&output.stdout);
        let mut command = Command::new("git");
        command.arg("-C").arg(self.root()).args(["remote"]);
        if has_origin {
            if current.trim() == url {
                return Ok(());
            }
            command.args(["set-url", "origin", url]);
        } else {
            command.args(["add", "origin", url]);
        }
        run_git(command, "configure source remote")
    }

    fn fetch_source_refs(&self) -> Result<()> {
        let mut command = Command::new("git");
        command.arg("-C").arg(self.root()).args([
            "fetch",
            "--prune",
            "--tags",
            "origin",
            "+refs/heads/*:refs/remotes/origin/*",
        ]);
        run_git(command, "fetch source")
    }

    fn checkout_source_default(&self) -> Result<()> {
        let _ = Command::new("git")
            .arg("-C")
            .arg(self.root())
            .args(["remote", "set-head", "origin", "--auto"])
            .output();
        let branch = self
            .source_git_text(
                self.root(),
                ["symbolic-ref", "--short", "refs/remotes/origin/HEAD"],
            )
            .ok()
            .and_then(|value| value.trim().strip_prefix("origin/").map(str::to_owned))
            .or_else(|| {
                self.source_git_text(
                    self.root(),
                    [
                        "for-each-ref",
                        "--format=%(refname:short)",
                        "refs/remotes/origin",
                    ],
                )
                .ok()
                .and_then(|text| {
                    text.lines()
                        .map(str::trim)
                        .find(|line| *line != "origin/HEAD")
                        .and_then(|line| line.strip_prefix("origin/"))
                        .map(str::to_owned)
                })
            });
        let Some(branch) = branch else {
            return Ok(());
        };
        let mut command = Command::new("git");
        command.arg("-C").arg(self.root()).args([
            "checkout",
            "-B",
            &branch,
            &format!("origin/{branch}"),
        ]);
        run_git(command, "checkout source")
    }

    pub fn source_checkout(&self, git_ref: &str) -> Result<()> {
        if git_ref.trim().is_empty() || git_ref.starts_with('-') || git_ref.contains('\0') {
            bail!("invalid git ref");
        }
        let worktree = self.source_worktree()?;
        let dirty = self.source_status_text(SourceRepo::Worktree(&worktree))?;
        if !dirty.trim().is_empty() {
            bail!("source worktree has uncommitted changes");
        }
        let ref_text = git_ref.trim();
        let commit = self
            .source_git_text(
                &worktree,
                [
                    "rev-parse",
                    "--verify",
                    &format!("refs/remotes/origin/{ref_text}^{{commit}}"),
                ],
            )
            .or_else(|_| {
                self.source_git_text(
                    &worktree,
                    ["rev-parse", "--verify", &format!("{ref_text}^{{commit}}")],
                )
            })?;
        let mut command = Command::new("git");
        command
            .arg("-C")
            .arg(&worktree)
            .args([
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "submodule.recurse=false",
            ])
            .args(["checkout", "--force", "--detach", commit.trim()]);
        run_git(command, "checkout source")?;
        Ok(())
    }

    pub fn source_status(&self) -> Result<String> {
        let root_git = self.root().join(".git");
        if !root_git.is_dir() && !root_git.is_file() {
            return Ok("no source worktree\n".to_owned());
        }
        self.source_status_text(SourceRepo::Worktree(self.root()))
    }

    pub fn source_changes(&self, base: Option<&str>) -> Result<String> {
        let head = self.source_git_text(self.root(), ["rev-parse", "HEAD"])?;
        let head = head.trim();
        let base = match base {
            Some(base) => self
                .source_git_text(self.root(), ["rev-parse", base])?
                .trim()
                .to_owned(),
            None => {
                let snapshot = self.worktree_snapshot()?;
                let root_symbol = self.intern("root")?;
                let commit = snapshot
                    .get(root_symbol)
                    .and_then(|hash| self.read(hash).ok())
                    .and_then(|object| match object {
                        Object::Root(value) => Some(value.source_commit),
                        _ => None,
                    })
                    .unwrap_or(GitCommit::ZERO);
                if commit.is_zero() {
                    let output = self.source_git_bytes(self.root(), ["ls-files", "-z"])?;
                    let mut text = String::new();
                    for chunk in output.split(|byte| *byte == 0) {
                        if chunk.is_empty() {
                            continue;
                        }
                        text.push_str("A\t");
                        text.push_str(std::str::from_utf8(chunk)?);
                        text.push('\n');
                    }
                    return Ok(text);
                }
                git_commit_hex(commit)
            }
        };
        if base == head {
            return Ok(String::new());
        }
        let ancestor = Command::new("git")
            .arg("-C")
            .arg(self.root())
            .args(["merge-base", "--is-ancestor", &base, head])
            .status()
            .context("run git merge-base")?
            .success();
        if !ancestor {
            let output = self.source_git_bytes(self.root(), ["ls-files", "-z"])?;
            let mut text = String::new();
            for chunk in output.split(|byte| *byte == 0) {
                if chunk.is_empty() {
                    continue;
                }
                text.push_str("A\t");
                text.push_str(std::str::from_utf8(chunk)?);
                text.push('\n');
            }
            return Ok(text);
        }
        let range = format!("{base}..{head}");
        let output =
            self.source_git_text(self.root(), ["diff", "--name-status", "-M", range.as_str()])?;
        let mut text = String::new();
        for line in output.lines() {
            let fields = line.split('\t').collect::<Vec<_>>();
            match fields.as_slice() {
                [status, path]
                    if status.starts_with('A')
                        || status.starts_with('M')
                        || status.starts_with('D') =>
                {
                    text.push_str(&format!("{}\t{path}\n", &status[..1]));
                }
                [status, old, new] if status.starts_with('R') => {
                    text.push_str(&format!("R\t{old}\t{new}\n"));
                }
                _ => {}
            }
        }
        Ok(text)
    }

    fn source_head_commit(&self) -> Result<GitCommit> {
        let text = self.source_git_text(self.root(), ["rev-parse", "HEAD"])?;
        parse_git_commit(text.trim())
    }

    fn source_renames(&self, base: GitCommit, head: GitCommit) -> Result<HashMap<String, String>> {
        let range = format!("{}..{}", git_commit_hex(base), git_commit_hex(head));
        let output =
            self.source_git_text(self.root(), ["diff", "--name-status", "-M", range.as_str()])?;
        let mut renames = HashMap::new();
        for line in output.lines() {
            let fields = line.split('\t').collect::<Vec<_>>();
            if let [status, old, new] = fields.as_slice()
                && status.starts_with('R')
            {
                renames.insert(new.to_string(), old.to_string());
            }
        }
        Ok(renames)
    }

    fn source_cache(&self) -> PathBuf {
        self.dir().join("source.git")
    }

    fn source_git_text<const N: usize>(&self, cwd: &Path, args: [&str; N]) -> Result<String> {
        self.run_source_git(SourceRepo::Worktree(cwd), &args)
    }

    fn run_source_git(&self, repo: SourceRepo<'_>, args: &[&str]) -> Result<String> {
        let mut command = repo.command();
        command.args(args);
        let output = command.output().context("run git")?;
        if !output.status.success() {
            bail!(
                "git failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        String::from_utf8(output.stdout).context("git output is not UTF-8")
    }

    /// What `git status --porcelain` reports, without the `.gitignore` change
    /// [`Repository::ensure_source_exclude`] makes itself.
    ///
    /// The `.arche/` rule is arche's own write, and every path that judges the worktree
    /// (checkout, status, the migration of a linked layout) asks for it first: counting
    /// it would report a freshly fetched checkout as modified, and `source checkout` -
    /// the step `help/source.md` takes after `source fetch` - would refuse to run. A
    /// `.gitignore` change that goes beyond that one rule is the user's own and is
    /// reported as before.
    fn source_status_text(&self, repo: SourceRepo<'_>) -> Result<String> {
        let mut text = self.run_source_git(
            repo,
            &["status", "--porcelain", "--", ".", ":(exclude).gitignore"],
        )?;
        let ignore = self.run_source_git(repo, &["status", "--porcelain", "--", ".gitignore"])?;
        if ignore.trim().is_empty() || self.source_gitignore_is_only_the_arche_rule(repo)? {
            return Ok(text);
        }
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&ignore);
        Ok(text)
    }

    /// Whether the worktree's `.gitignore` differs from the one the repository holds
    /// only by the `.arche/` rule arche writes there.
    fn source_gitignore_is_only_the_arche_rule(&self, repo: SourceRepo<'_>) -> Result<bool> {
        let tracked = !self
            .run_source_git(repo, &["ls-files", "--", ".gitignore"])?
            .trim()
            .is_empty();
        if !tracked {
            // An untracked `.gitignore` is arche's own as long as it holds nothing but
            // the rule: anything else in it is the user's uncommitted work.
            let text = fs::read_to_string(repo.work_tree().join(".gitignore")).unwrap_or_default();
            return Ok(text
                .lines()
                .all(|line| line.trim().is_empty() || line.trim() == ".arche/"));
        }
        for args in [
            &["diff", "--no-color", "--unified=0", "--", ".gitignore"][..],
            &[
                "diff",
                "--cached",
                "--no-color",
                "--unified=0",
                "--",
                ".gitignore",
            ][..],
        ] {
            let diff = self.run_source_git(repo, args)?;
            for line in diff.lines() {
                if line.starts_with("diff ")
                    || line.starts_with("index ")
                    || line.starts_with("---")
                    || line.starts_with("+++")
                    || line.starts_with("@@")
                    || line.starts_with('\\')
                {
                    continue;
                }
                match line.strip_prefix('+') {
                    Some(added) if added.trim_end() == ".arche/" => {}
                    Some(_) => return Ok(false),
                    None if line.starts_with('-') => return Ok(false),
                    None => {}
                }
            }
        }
        Ok(true)
    }

    fn source_git_bytes<const N: usize>(&self, cwd: &Path, args: [&str; N]) -> Result<Vec<u8>> {
        let mut command = Command::new("git");
        command.arg("-C").arg(cwd).args(args);
        let output = command.output().context("run git")?;
        if !output.status.success() {
            bail!(
                "git failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        Ok(output.stdout)
    }
}
