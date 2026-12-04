use super::*;

impl Repository {
    pub(super) fn migrate_linked_source(&self, url: &str) -> Result<()> {
        let root_git = self.root().join(".git");
        let dirty = self.source_git_text(self.root(), ["status", "--porcelain"])?;
        if !dirty.trim().is_empty() {
            bail!(
                "source worktree has uncommitted changes; commit or discard them before migration"
            );
        }
        let head = self
            .source_git_text(self.root(), ["rev-parse", "HEAD"])?
            .trim()
            .to_owned();
        fs::remove_file(&root_git)?;
        self.init_normal_source(url)?;
        let mut command = Command::new("git");
        command
            .arg("-C")
            .arg(self.root())
            .args(["reset", "--hard", &head]);
        run_git(command, "restore source commit")?;
        let _ = fs::remove_dir_all(self.source_cache());
        self.ensure_source_exclude()?;
        Ok(())
    }

    pub fn source_worktree(&self) -> Result<PathBuf> {
        let root_git = self.root().join(".git");
        if root_git.is_dir() {
            self.ensure_source_exclude()?;
            return Ok(self.root().to_path_buf());
        }
        if root_git.is_file() {
            let text = fs::read_to_string(&root_git)
                .with_context(|| format!("read {}", root_git.display()))?;
            if !text.contains(".arche/source.git/worktrees/root") {
                bail!("workspace root has a different .git pointer");
            }
            self.ensure_source_exclude()?;
            return Ok(self.root().to_path_buf());
        }
        let cache = self.source_cache();
        if !cache.join("HEAD").is_file() {
            bail!("source repository is missing; run `arche source fetch`");
        }
        // A materialisation that was interrupted - killed, a full disk, a rename that
        // failed - leaves the entries it had not moved yet in its temporary worktree. The
        // marker names that directory so the next run finishes *that* tree instead of
        // building a second one on top of the entries the first run already moved: the
        // second run would then collide with its own work ("source file collides with
        // workspace data") and remove the temporary tree, which is the only remaining copy
        // of the entries the first run had not moved yet.
        let marker = self
            .root()
            .join(".arche")
            .join("source-worktree-in-progress");
        let resumed = fs::read_to_string(&marker).ok().and_then(|path| {
            let path = PathBuf::from(path.trim());
            path.is_dir().then_some(path)
        });
        let temp = match resumed {
            Some(temp) => temp,
            None => {
                let _ = fs::remove_file(&marker);
                let commit = self.source_git_text(&cache, ["rev-parse", "HEAD"])?;
                let commit = commit.trim();
                let parent = self
                    .root()
                    .parent()
                    .context("workspace root has no parent")?
                    .to_path_buf();
                let temp = parent.join(format!(
                    ".arche-worktree-{}-{}",
                    std::process::id(),
                    WORKTREE_COUNTER.fetch_add(1, Ordering::Relaxed)
                ));
                if temp.exists() {
                    fs::remove_dir_all(&temp)?;
                }
                let mut command = Command::new("git");
                command
                    .args([
                        "-c",
                        "core.hooksPath=/dev/null",
                        "-c",
                        "submodule.recurse=false",
                    ])
                    .arg("--git-dir")
                    .arg(&cache)
                    .args(["worktree", "add", "--detach", "--force"])
                    .arg(&temp)
                    .arg(commit);
                if let Err(error) = run_git(command, "create source worktree") {
                    let _ = fs::remove_dir_all(&temp);
                    return Err(error);
                }
                if temp.join(".arche").exists() {
                    let _ = fs::remove_dir_all(&temp);
                    bail!("source repository contains a .arche directory");
                }
                fs::create_dir_all(self.root().join(".arche"))?;
                fs::write(&marker, format!("{}\n", temp.display()))?;
                temp
            }
        };
        let gitfile = fs::read_to_string(temp.join(".git"))?;
        let admin = gitfile
            .trim()
            .strip_prefix("gitdir: ")
            .map(PathBuf::from)
            .context("source worktree has no gitdir pointer")?;
        // What is to be moved is decided before anything is moved. Iterating a directory
        // that is being emptied and moving each entry as it is read leaves `read_dir`'s
        // positions unspecified (the standard library says so), so an entry could be
        // skipped and then deleted with the temporary tree - a clean worktree missing a few
        // tracked files, which `git status` reports as deletions rather than as an error.
        let mut entries = Vec::new();
        for entry in fs::read_dir(&temp)? {
            let entry = entry?;
            if entry.file_name() == ".git" {
                continue;
            }
            entries.push((entry.file_name(), entry.path()));
        }
        // Every target is judged before the first move, so a collision cannot leave half
        // the tree in the workspace.
        for (name, _) in &entries {
            let target = self.root().join(name);
            if target.exists() {
                let _ = fs::remove_dir_all(&temp);
                let _ = fs::remove_file(&marker);
                bail!(
                    "source file collides with workspace data: {}",
                    target.display()
                );
            }
        }
        let mut moved = Vec::new();
        for (name, path) in entries {
            let target = self.root().join(&name);
            if let Err(error) = fs::rename(&path, &target) {
                // What this run moved goes back, so the workspace is the one it was and the
                // retry (which resumes this temporary tree) starts from the same place.
                for name in moved.into_iter().rev() {
                    let _ = fs::rename(self.root().join(&name), temp.join(&name));
                }
                let _ = fs::remove_dir_all(&temp);
                let _ = fs::remove_file(&marker);
                return Err(error).with_context(|| {
                    format!("move {} into the workspace", name.to_string_lossy())
                });
            }
            moved.push(name);
        }
        let worktrees = cache.join("worktrees");
        let final_admin = worktrees.join("root");
        if final_admin.exists() {
            fs::remove_dir_all(&final_admin)?;
        }
        fs::create_dir_all(&worktrees)?;
        fs::rename(&admin, &final_admin)?;
        let root_git = self.root().join(".git");
        fs::write(root_git, "gitdir: .arche/source.git/worktrees/root\n")?;
        fs::write(final_admin.join("gitdir"), "../../../.git\n")?;
        let _ = fs::remove_dir_all(&temp);
        let _ = fs::remove_file(&marker);
        self.ensure_source_exclude()?;
        Ok(self.root().to_path_buf())
    }

    /// Move the pre-rename `.arche/source` bare cache to `.arche/source.git`
    /// and update the workspace `.git` pointer.
    pub(crate) fn migrate_source_cache(&self) -> Result<()> {
        let old = self.dir().join("source");
        let new = self.dir().join("source.git");
        if old.is_dir() && !new.exists() {
            fs::rename(&old, &new)
                .with_context(|| format!("rename {} to {}", old.display(), new.display()))?;
        }
        let root_git = self.root().join(".git");
        if let Ok(text) = fs::read_to_string(&root_git)
            && text.contains(".arche/source/worktrees/root")
        {
            fs::write(&root_git, "gitdir: .arche/source.git/worktrees/root\n")?;
        }
        Ok(())
    }
}
