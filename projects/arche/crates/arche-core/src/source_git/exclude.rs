use super::*;

/// Append the `.arche/` rule to the local exclude list of `git_dir`.
///
/// This is the list git reads without a tracked file changing, so it is the rule that
/// keeps `.arche/` out of the checkout whatever the project's `.gitignore` holds. It is
/// also what the migration writes into the repository it stages: that repository has no
/// `.gitignore` of its own yet, and the workspace holds `.arche/`, so without the rule
/// the staged repository would report the workspace as dirty for arche's own directory.
pub(super) fn write_exclude_list(git_dir: &Path) -> Result<()> {
    let info = git_dir.join("info");
    fs::create_dir_all(&info)?;
    let path = info.join("exclude");
    let mut text = fs::read_to_string(&path).unwrap_or_default();
    if !text.lines().any(|line| line.trim() == ".arche/") {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(".arche/\n");
    }
    fs::write(path, text)?;
    Ok(())
}

impl Repository {
    pub(super) fn ensure_source_exclude(&self) -> Result<()> {
        let root_git = self.root().join(".git");
        let git_dir = if root_git.is_dir() {
            root_git
        } else {
            self.source_cache()
        };
        write_exclude_list(&git_dir)?;

        // `.gitignore` is the tracked, project-visible place for this rule.
        let gitignore = self.root().join(".gitignore");
        let mut ignore = fs::read_to_string(&gitignore).unwrap_or_default();
        if !ignore.lines().any(|line| line.trim() == ".arche/") {
            if !ignore.is_empty() && !ignore.ends_with('\n') {
                ignore.push('\n');
            }
            ignore.push_str(".arche/\n");
            fs::write(&gitignore, ignore)?;
        }

        // `.git/info/exclude` remains a local fallback. Also install a hook so
        // even `git add -f .arche` cannot commit arche data into source.
        //
        // A `pre-commit` the project already has is its own check - formatting, lint, type
        // checking - and it is run first instead of being replaced: this rule only needs to
        // refuse `.arche/`, while overwriting the file silenced every check the project had,
        // with no backup and no notice. The project's script keeps its name and mode under
        // `pre-commit.arche-project`, and a second run of this function does not wrap it
        // twice (the marker below is what tells the two apart).
        const MARKER: &str = "# arche: keep .arche/ out of the project's commits";
        let hooks = git_dir.join("hooks");
        fs::create_dir_all(&hooks)?;
        let hook = hooks.join("pre-commit");
        let project_hook = hooks.join("pre-commit.arche-project");
        if hook.is_file() {
            let existing = fs::read_to_string(&hook).unwrap_or_default();
            if !existing.contains(MARKER) {
                if project_hook.exists() {
                    fs::remove_file(&project_hook)?;
                }
                // The rename keeps the executable bit, which is what git runs.
                fs::rename(&hook, &project_hook)?;
            }
        }
        fs::write(
            &hook,
            format!(
                "#!/bin/sh\n{MARKER}\n\
                 # The project's own pre-commit, if it had one, runs first: its refusal still\n\
                 # stops the commit, and its output is the one the author expects.\n\
                 hooks=$(dirname \"$0\")\n\
                 if [ -x \"$hooks/pre-commit.arche-project\" ]; then\n\
                 \t\"$hooks/pre-commit.arche-project\" \"$@\" || exit $?\n\
                 fi\n\
                 if git diff --cached --name-only | grep -q '^\\.arche/'; then\n\
                 \tprintf '%s\\n' 'refusing to commit .arche/: Arche data is not source' >&2\n\
                 \texit 1\n\
                 fi\n"
            ),
        )?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut permissions = fs::metadata(&hook)?.permissions();
            permissions.set_mode(0o755);
            fs::set_permissions(&hook, permissions)?;
        }
        Ok(())
    }
}
