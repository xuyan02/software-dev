use super::*;

impl Repository {
    /// The ref the linked-layout migration names the commit the workspace sits on by, so
    /// the repository it builds can fetch that commit out of the cache behind the
    /// worktree.
    const MIGRATION_HEAD_REF: &'static str = "refs/arche/migration-head";

    pub(super) fn migrate_linked_source(&self, url: &str) -> Result<()> {
        let root_git = self.root().join(".git");
        let dirty = self.source_status_text(SourceRepo::Worktree(self.root()))?;
        if !dirty.trim().is_empty() {
            bail!(
                "source worktree has uncommitted changes; commit or discard them before migration"
            );
        }
        let head = self
            .source_git_text(self.root(), ["rev-parse", "HEAD"])?
            .trim()
            .to_owned();
        let cache = self.source_cache();
        if !cache.join("HEAD").is_file() {
            bail!("source repository is missing; run `arche source fetch`");
        }
        // A linked worktree shares its object database with the cache behind it, so the
        // commit the workspace sits on is in there even when no fetched ref names it: a
        // commit made in the workspace, or one a force-push took away from the URL.
        // Naming it lets the new repository fetch it by ref - git does not fetch a bare
        // commit id - and carrying it over happens before the linked pointer is replaced,
        // so a commit that cannot be carried leaves the workspace exactly as it was
        // instead of half migrated: pointer replaced, files switched to a fetched branch.
        let mut command = Command::new("git");
        command
            .arg("--git-dir")
            .arg(&cache)
            .args(["update-ref", Self::MIGRATION_HEAD_REF, &head]);
        run_git(command, "name the source commit to keep")?;
        let staged = self.dir().join(format!(
            "source-migrate-{}-{}",
            std::process::id(),
            WORKTREE_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        if let Err(error) = self.stage_migrated_source(url, &cache, &head, &staged) {
            let _ = fs::remove_dir_all(&staged);
            return Err(error);
        }
        // Everything the new repository needs is in place and checked against the
        // workspace; only now does the linked pointer go. It is renamed rather than
        // removed, so a failure to move the new `.git` into its place puts the linked
        // layout back byte for byte.
        fs::create_dir_all(self.dir())?;
        let staged_git = staged.join(".git");
        let backup = self.dir().join(format!(
            "source-linked-pointer-{}-{}",
            std::process::id(),
            WORKTREE_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::rename(&root_git, &backup)?;
        if let Err(error) = fs::rename(&staged_git, &root_git) {
            let _ = fs::rename(&backup, &root_git);
            let _ = fs::remove_dir_all(&staged);
            return Err(error).context("move the migrated source repository into place");
        }
        let _ = fs::remove_file(&backup);
        let _ = fs::remove_dir_all(&staged);
        let _ = fs::remove_dir_all(&cache);
        self.ensure_source_exclude()?;
        Ok(())
    }

    /// Build the repository that replaces a linked layout beside the workspace, and check
    /// it against the workspace's files while the linked layout is still in place.
    ///
    /// Everything that can refuse the migration is answered here, before `<root>/.git` is
    /// touched: the URL is fetched, the commit the workspace sits on is carried over from
    /// the cache, and the workspace is read through the new repository - the index it
    /// keeps has to describe the files that are there, or the workspace would be reported
    /// as modified after the migration.
    fn stage_migrated_source(
        &self,
        url: &str,
        cache: &Path,
        head: &str,
        staged: &Path,
    ) -> Result<()> {
        if staged.exists() {
            fs::remove_dir_all(staged)?;
        }
        fs::create_dir_all(staged)?;
        // `git` resolves the directory it is given against its own working directory;
        // absolute paths keep the staged commands independent of where the caller ran
        // arche from.
        let staged = fs::canonicalize(staged)?;
        let work_tree = fs::canonicalize(self.root())?;
        let git_dir = staged.join(".git");
        let mut command = Command::new("git");
        command.args(["init", "--quiet"]).arg(&staged);
        run_git(command, "init migrated source")?;
        let mut command = Command::new("git");
        command
            .arg("-C")
            .arg(&staged)
            .args(["remote", "add", "origin", url]);
        run_git(command, "configure migrated source remote")?;
        let mut command = Command::new("git");
        command.arg("-C").arg(&staged).args([
            "fetch",
            "--prune",
            "--tags",
            "origin",
            "+refs/heads/*:refs/remotes/origin/*",
        ]);
        run_git(command, "fetch migrated source")?;
        let mut command = Command::new("git");
        command
            .arg("-C")
            .arg(&staged)
            .arg("fetch")
            .arg(cache)
            .arg(Self::MIGRATION_HEAD_REF);
        run_git(command, "fetch the source commit")
            .with_context(|| format!("carry commit {head} into the migrated source"))?;
        let mut command = Command::new("git");
        command
            .arg("-C")
            .arg(&staged)
            .args(["update-ref", "HEAD", head]);
        run_git(command, "restore the source commit")?;
        // The exclude rule first: the workspace holds `.arche/`, and both the index
        // prepared below and the check after it must see the workspace the way git will
        // see it once this repository is in place.
        super::exclude::write_exclude_list(&git_dir)?;
        let repo = SourceRepo::Staged {
            git_dir: &git_dir,
            work_tree: &work_tree,
        };
        let mut command = repo.command();
        command.args(["read-tree", head]);
        run_git(command, "prepare the migrated source index")?;
        let dirty = self.source_status_text(repo)?;
        if !dirty.trim().is_empty() {
            bail!(
                "source worktree has uncommitted changes; commit or discard them before migration"
            );
        }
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
        // This file is the other half of that pointer, and git takes it as a plain path:
        // `git worktree add` writes the worktree's `.git` as an absolute path, while a
        // relative one is not resolved against the admin directory - `git worktree list`
        // reports `prunable gitdir file points to non-existent location` and `git
        // worktree prune` (which `git gc` runs) then removes the admin directory this
        // workspace's `.git` points at. The workspace root exists here, so the path git
        // would have written is the one that cannot drift from the layout above it.
        let pointer = fs::canonicalize(self.root())?.join(".git");
        fs::write(
            final_admin.join("gitdir"),
            format!("{}\n", pointer.display()),
        )?;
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
