//! The `/home/project` checkout: one implementation of "prepare the workspace".
//!
//! Four stages used to prepare this checkout themselves - `arche_prepare`,
//! `quality_stage`, `code_develop` and `codesummary` - each with its own copy of
//! the health check, the clone/fetch step, the branch selection and the pull
//! fallback. The copies had already drifted: only the quality stages rebased
//! onto the target branch, only `arche_prepare` answered "is the worktree
//! clean?" from a line whitelist, and each had its own project read and its own
//! error text. Every caller now says which branch it needs and what it may do
//! to it; the rules live here.
//!
//! Callers reach the shell two ways: a held [`Shell`] (the `arche_prepare` and
//! `code_develop` nodes, which are built with one) and the `shell` tool (the
//! quality stages, whose module rule is that nodes never hold a shell). The
//! [`Commands`] adapters keep that difference out of the rules.

use crate::tool_shell::{call_shell, quote};
use crate::{Shell, ShellOutput};
use async_trait::async_trait;
use graph_agent::{Context, NodeError};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

/// The workspace every stage works in.
pub const WORKSPACE: &str = "/home/project";

/// How long one workspace command may take before preparation fails.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(300);

/// A command's answer, independent of who ran it.
pub struct Output {
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl Output {
    pub fn ok(&self) -> bool {
        self.exit_code == Some(0)
    }

    /// What to show a human when this command did not succeed.
    pub fn error(&self, command: &str) -> String {
        let mut text = format!("{command} failed");
        if let Some(code) = self.exit_code {
            text.push_str(&format!(" (exit {code})"));
        }
        if !self.stdout.trim().is_empty() {
            text.push('\n');
            text.push_str(self.stdout.trim());
        }
        if !self.stderr.trim().is_empty() {
            text.push('\n');
            text.push_str(self.stderr.trim());
        }
        text
    }
}

impl From<ShellOutput> for Output {
    fn from(output: ShellOutput) -> Self {
        Self {
            exit_code: output.exit_code,
            stdout: output.stdout,
            stderr: output.stderr,
        }
    }
}

/// Runs one workspace command.
///
/// The rules below only need "run this and give me exit code and streams"; how
/// the command reaches the capsule is the adapter's business.
#[async_trait]
pub trait Commands: Send {
    async fn run(&mut self, command: &str) -> Result<Output, String>;
}

/// Commands run through a [`Shell`] the node holds.
pub struct ShellCommands<'a>(pub &'a Arc<dyn Shell>);

#[async_trait]
impl Commands for ShellCommands<'_> {
    async fn run(&mut self, command: &str) -> Result<Output, String> {
        match tokio::time::timeout(COMMAND_TIMEOUT, self.0.exec(command)).await {
            Ok(Ok(output)) => Ok(output.into()),
            Ok(Err(error)) => Err(error.to_string()),
            Err(_) => Err(format!("shell command timed out: {command}")),
        }
    }
}

/// Commands run through the `shell` tool, for nodes that do not hold a shell.
pub struct ToolCommands<'a>(pub &'a mut Context);

#[async_trait]
impl Commands for ToolCommands<'_> {
    async fn run(&mut self, command: &str) -> Result<Output, String> {
        let output = call_shell(self.0, command).await?;
        Ok(Output {
            exit_code: output.exit_code,
            stdout: output.stdout,
            stderr: output.stderr,
        })
    }
}

/// The project fields workspace preparation depends on.
///
/// Read once, from the `project` tool, by [`Project::read`]; the stages that
/// also need the Git worktree use [`Project::require_source`].
#[derive(Debug, Clone, Default)]
pub struct Project {
    pub id: String,
    pub arche_url: String,
    pub arche_branch: String,
    pub git_repository: String,
    pub git_branch: String,
}

impl Project {
    /// Read the project this task belongs to.
    pub async fn read(ctx: &mut Context) -> Result<Self, NodeError> {
        let registry = ctx.tool_registry()?.clone();
        let output = registry
            .call("project", json!({"action": "get"}), ctx.tool_context())
            .await
            .map_err(|error| NodeError::failed(error.message))?;
        if output.is_error {
            return Err(NodeError::failed(output.content));
        }
        let value: Value = serde_json::from_str(&output.content)
            .map_err(|error| NodeError::failed(format!("project json: {error}")))?;
        let field = |name: &str| {
            value
                .get(name)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let project = Self {
            id: field("id"),
            arche_url: field("arche_url"),
            arche_branch: field("arche_branch"),
            git_repository: field("git_repository"),
            git_branch: field("git_branch"),
        };
        if project.id.is_empty() {
            return Err(NodeError::failed("project has no id".to_owned()));
        }
        Ok(project)
    }

    /// The design space this workspace must be a clone of.
    pub fn require_arche(&self) -> Result<(), String> {
        if self.arche_url.trim().is_empty() {
            return Err("project has no Arche design remote".to_owned());
        }
        Ok(())
    }

    /// The Git repository the source worktree must come from.
    pub fn require_source(&self) -> Result<(), String> {
        if self.git_repository.trim().is_empty() {
            return Err("project has no Git repository".to_owned());
        }
        Ok(())
    }
}

/// What the caller decides about the branch the workspace must be on.
pub struct Target<'a> {
    /// Prefix of the task branch; the task id is appended.
    pub branch_prefix: &'a str,
    /// Whether a missing remote branch may be created from the base branch.
    pub create_branch: bool,
    /// Branch this work merges into, when the sync has to rebase onto its
    /// remote tip (a merge request is fast-forwarded, so a source that fell
    /// behind the target can never be merged without a conflict round).
    pub onto: Option<&'a str>,
}

/// A prepared workspace.
#[derive(Debug)]
pub struct Prepared {
    pub branch: String,
    pub created: bool,
    pub remote_branch: bool,
}

/// Publish the prepared workspace and the project it belongs to into the run
/// context.
///
/// Later nodes read the path and the branch names from these variables; each
/// stage used to write its own subset, which is why `requirement-quality` could
/// end up with no workspace variable at all.
pub fn publish(
    ctx: &mut Context,
    project: &Project,
    prepared: Option<&Prepared>,
) -> Result<(), NodeError> {
    ctx.set_var("workspace", WORKSPACE)?;
    ctx.set_var("arche_workspace", WORKSPACE)?;
    ctx.set_var("project_id", project.id.clone())?;
    ctx.set_var("arche_url", project.arche_url.clone())?;
    ctx.set_var("arche_branch", project.arche_branch.clone())?;
    if !project.git_repository.trim().is_empty() {
        ctx.set_var("git_repository", project.git_repository.clone())?;
    }
    if !project.git_branch.trim().is_empty() {
        ctx.set_var("git_branch", project.git_branch.clone())?;
    }
    if let Some(prepared) = prepared {
        ctx.set_var("task_branch", prepared.branch.clone())?;
    }
    Ok(())
}

/// The task branch name for a prefix and task id.
///
/// A prefix ending in `/` or `-` is used as-is; otherwise `-` is inserted.
pub fn branch_name(branch_prefix: &str, task_id: &str) -> String {
    if branch_prefix.ends_with('/') || branch_prefix.ends_with('-') {
        format!("{}{}", branch_prefix, task_id.trim())
    } else {
        format!("{}-{}", branch_prefix.trim_end_matches('-'), task_id.trim())
    }
}

/// Prepare [`WORKSPACE`] and put it on the task branch.
pub async fn prepare(
    commands: &mut dyn Commands,
    project: &Project,
    task_id: &str,
    target: &Target<'_>,
) -> Result<Prepared, String> {
    project.require_arche()?;
    let base = project.arche_branch.trim().to_owned();
    let onto = target
        .onto
        .map(str::trim)
        .filter(|branch| !branch.is_empty());
    let branch = branch_name(target.branch_prefix, task_id);

    ensure_cloned(commands, project, None).await?;

    let head_path = format!("{WORKSPACE}/.arche/HEAD");
    let on_branch = ok(
        commands,
        &format!(
            "test \"$(cat {})\" = {}",
            quote(&head_path),
            quote(&format!("ref: refs/heads/{branch}"))
        ),
    )
    .await?;

    let remote_branch = format!("{WORKSPACE}/.arche/refs/remotes/origin/{branch}");
    let remote_exists = ok(commands, &format!("test -f {}", quote(&remote_branch))).await?;
    let local_branch = format!("{WORKSPACE}/.arche/refs/heads/{branch}");
    let local_exists = ok(commands, &format!("test -f {}", quote(&local_branch))).await?;

    let mut created = false;
    if remote_exists {
        // Reusing an existing branch: never discard the agent's workspace.
        // Already being on the branch is the normal retry/reviewer case.
        if !on_branch {
            run_ok(
                commands,
                &format!(
                    "cd {} && arche checkout {}",
                    quote(WORKSPACE),
                    quote(&branch)
                ),
            )
            .await?;
            pull_before_work(commands, WORKSPACE, onto).await?;
        } else {
            // A previous run may have left the workspace on the branch while
            // another agent advanced the remote. Fast-forward when the
            // workspace is clean; keep uncommitted work otherwise.
            let report = status(commands, WORKSPACE).await?;
            if report.staged.is_empty() && report.unstaged.is_empty() {
                pull_before_work(commands, WORKSPACE, onto).await?;
            }
        }
    } else {
        if !target.create_branch {
            return Err(format!(
                "remote branch {branch} does not exist and create_branch is false"
            ));
        }
        if !on_branch {
            // Creating a fresh work branch is the only case that discards
            // leftovers: start from the current base branch, never from
            // whatever the workspace happened to check out last.
            run_ok(
                commands,
                &format!("cd {} && arche reset --hard", quote(WORKSPACE)),
            )
            .await?;
            if !base.is_empty() {
                run_ok(
                    commands,
                    &format!("cd {} && arche checkout {}", quote(WORKSPACE), quote(&base)),
                )
                .await?;
                pull_before_work(commands, WORKSPACE, onto).await?;
            }
            if local_exists {
                run_ok(
                    commands,
                    &format!(
                        "cd {} && arche branch delete {}",
                        quote(WORKSPACE),
                        quote(&branch)
                    ),
                )
                .await?;
            }
            run_ok(
                commands,
                &format!(
                    "cd {} && arche checkout -b {}",
                    quote(WORKSPACE),
                    quote(&branch)
                ),
            )
            .await?;
            // Create the remote task branch now, at the base commit. The agent
            // commits and uploads onto this branch later.
            run_ok(commands, &format!("cd {} && arche push", quote(WORKSPACE))).await?;
            created = true;
        } else {
            // Already on a local-only task branch: keep the workspace, but
            // publish the branch now so later uploads can pull from it.
            run_ok(commands, &format!("cd {} && arche push", quote(WORKSPACE))).await?;
        }
    }

    Ok(Prepared {
        branch,
        created,
        remote_branch: remote_exists,
    })
}

/// Make sure [`WORKSPACE`] is a clone of this project's design space.
///
/// A directory that cannot answer `arche status`/`log`/`ls` or that points at
/// another project's remote is removed and cloned again: the workspace is a
/// fixed path, so "it exists" says nothing about whose clone it is.
pub async fn ensure_cloned(
    commands: &mut dyn Commands,
    project: &Project,
    base_branch: Option<&str>,
) -> Result<(), String> {
    project.require_arche()?;
    let exists = ok(commands, &format!("test -d {}", quote(WORKSPACE))).await?;
    let healthy = exists && is_healthy(commands, WORKSPACE, &project.arche_url).await?;
    if exists && !healthy {
        run_ok(commands, &format!("rm -rf {}", quote(WORKSPACE))).await?;
    }
    if !exists || !healthy {
        run_ok(commands, &format!("mkdir -p {}", quote(WORKSPACE))).await?;
        let base = base_branch.unwrap_or(&project.arche_branch);
        let clone = if base.trim().is_empty() {
            format!(
                "arche clone {} {}",
                quote(&project.arche_url),
                quote(WORKSPACE)
            )
        } else {
            format!(
                "arche clone {} {} --branch {}",
                quote(&project.arche_url),
                quote(WORKSPACE),
                quote(base)
            )
        };
        run_ok(commands, &clone).await?;
    } else {
        run_ok(commands, &format!("cd {} && arche fetch", quote(WORKSPACE))).await?;
    }
    Ok(())
}

/// Point the source worktree inside [`WORKSPACE`] at this project's Git
/// repository and branch.
///
/// The workspace outlives a task, so the worktree may still be on another
/// project's repository or on another task's commit; both are set explicitly
/// instead of trusting whatever the previous run left behind.
pub async fn align_source(commands: &mut dyn Commands, project: &Project) -> Result<(), String> {
    project.require_source()?;
    // `source set-url` is best effort: a clone that never had a source remote
    // is fixed by the fetch below only if the URL is already right, and a
    // failure here is reported by that fetch rather than twice.
    let _ = commands
        .run(&format!(
            "cd {} && arche source set-url {}",
            quote(WORKSPACE),
            quote(&project.git_repository)
        ))
        .await;
    run_ok(
        commands,
        &format!("cd {} && arche source fetch", quote(WORKSPACE)),
    )
    .await?;
    run_ok(
        commands,
        &format!(
            "cd {} && arche source checkout {}",
            quote(WORKSPACE),
            quote(&project.git_branch)
        ),
    )
    .await?;
    Ok(())
}

/// Whether [`WORKSPACE`] is a healthy clone of `expected_remote`.
pub async fn is_healthy(
    commands: &mut dyn Commands,
    workspace: &str,
    expected_remote: &str,
) -> Result<bool, String> {
    if expected_remote.trim().is_empty() {
        return Ok(false);
    }
    let commands_to_run = [
        format!("test -d {}", quote(&format!("{workspace}/.arche"))),
        format!("cd {} && arche status", quote(workspace)),
        format!("cd {} && arche log --limit 1", quote(workspace)),
        format!("cd {} && arche ls >/dev/null", quote(workspace)),
    ];
    for command in commands_to_run {
        if !ok(commands, &command).await? {
            return Ok(false);
        }
    }
    let remote = commands
        .run(&format!("cd {} && arche remote show", quote(workspace)))
        .await?;
    if !remote.ok() {
        return Ok(false);
    }
    Ok(remote.stdout.trim().trim_end_matches('/') == expected_remote.trim().trim_end_matches('/'))
}

/// What `arche status` says about the worktree.
#[derive(Debug, Default)]
pub struct StatusReport {
    pub branch: String,
    pub staged: Vec<String>,
    pub unstaged: Vec<String>,
}

/// Read `arche status` for a workspace.
pub async fn status(commands: &mut dyn Commands, workspace: &str) -> Result<StatusReport, String> {
    let output = run_ok(
        commands,
        &format!("cd {} && arche status", quote(workspace)),
    )
    .await?;
    Ok(parse_status(&output.stdout))
}

/// Parse `arche status` output into its three sections.
pub fn parse_status(stdout: &str) -> StatusReport {
    let mut report = StatusReport::default();
    let mut section = 0;
    for line in stdout.lines() {
        if let Some(branch) = line.strip_prefix("branch: ") {
            report.branch = branch.trim().to_owned();
            continue;
        }
        let line = line.trim();
        if line == "Changes to be committed:" {
            section = 1;
            continue;
        }
        if line == "Changes not staged for commit:" {
            section = 2;
            continue;
        }
        if line.is_empty() {
            continue;
        }
        match section {
            1 => report.staged.push(line.to_owned()),
            2 => report.unstaged.push(line.to_owned()),
            _ => {}
        }
    }
    report
}

/// Sync an existing branch before the agent starts working.
///
/// `onto` is the branch this work merges into; see [`Target::onto`].
///
/// Prepared workspaces are disposable. If pulling fails, take the remote
/// branch as-is and discard the local branch commit, index and worktree
/// changes.
///
/// Each command reports with its exit code, and one exit code means one thing:
/// the workspace is at the remote. `arche pull --discard` fails instead of
/// exiting 0 when the remote no longer has the branch (Foundry deletes a branch
/// after every merge), so a discard that moved nothing is not taken here for a
/// workspace that was reset - the preparation fails and says the remote does
/// not have the branch, and running it again recomputes `remote_exists` and
/// takes the branch to be created.
pub async fn pull_before_work(
    commands: &mut dyn Commands,
    workspace: &str,
    onto: Option<&str>,
) -> Result<(), String> {
    let command = match onto {
        Some(branch) => format!("arche pull --rebase --onto {}", quote(branch)),
        None => "arche pull --rebase".to_owned(),
    };
    let output = commands
        .run(&format!("cd {} && {command}", quote(workspace)))
        .await?;
    if output.ok() {
        return Ok(());
    }
    let pull_error = output.error(&command);
    let discard = commands
        .run(&format!("cd {} && arche pull --discard", quote(workspace)))
        .await?;
    if discard.ok() {
        return Ok(());
    }
    Err(format!(
        "{pull_error}\n{}",
        discard.error("arche pull --discard")
    ))
}

async fn ok(commands: &mut dyn Commands, command: &str) -> Result<bool, String> {
    Ok(commands.run(command).await?.ok())
}

async fn run_ok(commands: &mut dyn Commands, command: &str) -> Result<Output, String> {
    let output = commands.run(command).await?;
    if !output.ok() {
        return Err(output.error(command));
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Answers one command: `None` means "behave like a healthy checkout".
    type Respond = Box<dyn Fn(&str) -> Option<Output> + Send + Sync>;

    /// A workspace that answers commands from a list of answers.
    struct Fake {
        commands: Mutex<Vec<String>>,
        respond: Respond,
    }

    impl Fake {
        fn new(respond: impl Fn(&str) -> Option<Output> + Send + Sync + 'static) -> Self {
            Self {
                commands: Mutex::new(Vec::new()),
                respond: Box::new(respond),
            }
        }

        fn commands(&self) -> Vec<String> {
            self.commands.lock().unwrap().clone()
        }

        fn ran(&self, needle: &str) -> bool {
            self.commands()
                .iter()
                .any(|command| command.contains(needle))
        }
    }

    /// What a healthy checkout on an existing branch answers.
    fn healthy(command: &str) -> Output {
        if command.contains("arche remote show") {
            text("ssh://foundry@example/project")
        } else if command.contains("arche status") {
            text("branch: main\n")
        } else {
            code(0)
        }
    }

    fn code(exit_code: i32) -> Output {
        Output {
            exit_code: Some(exit_code),
            stdout: String::new(),
            stderr: String::new(),
        }
    }

    fn text(stdout: &str) -> Output {
        Output {
            exit_code: Some(0),
            stdout: stdout.to_owned(),
            stderr: String::new(),
        }
    }

    #[async_trait]
    impl Commands for Fake {
        async fn run(&mut self, command: &str) -> Result<Output, String> {
            self.commands.lock().unwrap().push(command.to_owned());
            Ok((self.respond)(command).unwrap_or_else(|| healthy(command)))
        }
    }

    fn project() -> Project {
        Project {
            id: "project".to_owned(),
            arche_url: "ssh://foundry@example/project".to_owned(),
            arche_branch: "main".to_owned(),
            git_repository: "https://example/project.git".to_owned(),
            git_branch: "main".to_owned(),
        }
    }

    fn target<'a>(branch_prefix: &'a str, create_branch: bool) -> Target<'a> {
        Target {
            branch_prefix,
            create_branch,
            onto: None,
        }
    }

    #[tokio::test]
    async fn clones_when_project_directory_is_missing() {
        let mut shell = Fake::new(|command| {
            (command.contains("test -d '/home/project'") || command.contains(".arche/HEAD"))
                .then(|| code(1))
        });
        let prepared = prepare(
            &mut shell,
            &project(),
            "task-1",
            &target("requirement-", false),
        )
        .await
        .unwrap();
        assert_eq!(prepared.branch, "requirement-task-1");
        assert!(!prepared.created);
        assert!(shell.ran("arche clone"));
        assert!(shell.ran("arche checkout"));
        assert!(shell.ran("arche pull"));
    }

    #[tokio::test]
    async fn slash_prefix_is_used_as_a_branch_directory() {
        let mut shell =
            Fake::new(|command| command.contains("test -d '/home/project'").then(|| code(1)));
        let prepared = prepare(
            &mut shell,
            &project(),
            "task-1",
            &target("requirements/", true),
        )
        .await
        .unwrap();
        assert_eq!(prepared.branch, "requirements/task-1");
    }

    #[tokio::test]
    async fn missing_remote_branch_fails_when_creation_is_disabled() {
        let mut shell = Fake::new(|command| {
            (command.contains(".arche/HEAD") || command.contains("test -f")).then(|| code(1))
        });
        let error = prepare(
            &mut shell,
            &project(),
            "task-1",
            &target("requirement-", false),
        )
        .await
        .unwrap_err();
        assert!(error.contains("does not exist"), "{error}");
        assert!(!shell.ran("arche checkout -b"));
    }

    #[tokio::test]
    async fn missing_remote_branch_can_be_created_from_the_base_branch() {
        let mut shell = Fake::new(|command| {
            (command.contains(".arche/HEAD") || command.contains("test -f")).then(|| code(1))
        });
        let prepared = prepare(
            &mut shell,
            &project(),
            "task-1",
            &target("requirement-", true),
        )
        .await
        .unwrap();
        assert!(prepared.created);
        assert!(shell.ran("arche checkout 'main'"));
        assert!(shell.ran("arche pull"));
        assert!(shell.ran("arche checkout -b"));
        // The remote branch must exist before later uploads pull from it.
        assert!(shell.ran(" && arche push"));
    }

    #[tokio::test]
    async fn does_not_push_when_creating_branches_is_disabled() {
        let mut shell = Fake::new(|command| {
            (command.contains(".arche/HEAD") || command.contains("test -f")).then(|| code(1))
        });
        let _ = prepare(
            &mut shell,
            &project(),
            "task-1",
            &target("requirement-", false),
        )
        .await;
        assert!(!shell.ran("arche push"));
    }

    #[tokio::test]
    async fn keeps_the_workspace_when_already_on_the_task_branch() {
        let mut shell = Fake::new(|command| command.contains("test -f").then(|| code(1)));
        let prepared = prepare(
            &mut shell,
            &project(),
            "task-1",
            &target("requirement-", true),
        )
        .await
        .unwrap();
        assert!(!prepared.created);
        assert!(!shell.ran("arche reset"));
        assert!(!shell.ran("arche checkout"));
        // A resumed local-only branch still needs its remote created.
        assert!(shell.ran(" && arche push"));
    }

    #[tokio::test]
    async fn removes_unhealthy_project_before_cloning() {
        // Only the health check fails: after the directory is removed and
        // cloned again the workspace answers `arche status` normally.
        let removed = std::sync::Arc::new(Mutex::new(false));
        let seen = removed.clone();
        let mut shell = Fake::new(move |command| {
            if command.contains("rm -rf") {
                *seen.lock().unwrap() = true;
            }
            (command.contains("arche status") && !*seen.lock().unwrap()).then(|| code(1))
        });
        let prepared = prepare(
            &mut shell,
            &project(),
            "task-1",
            &target("requirement-", false),
        )
        .await
        .unwrap();
        assert_eq!(prepared.branch, "requirement-task-1");
        assert!(shell.ran("rm -rf '/home/project'"));
        assert!(shell.ran("arche clone"));
    }

    #[tokio::test]
    async fn an_existing_branch_is_rebased_onto_the_target_when_one_is_given() {
        let mut shell = Fake::new(|command| command.contains(".arche/HEAD").then(|| code(1)));
        let target = Target {
            branch_prefix: "design-",
            create_branch: true,
            onto: Some("main"),
        };
        prepare(&mut shell, &project(), "task-1", &target)
            .await
            .unwrap();
        assert!(shell.ran("arche pull --rebase --onto 'main'"));
    }

    #[tokio::test]
    async fn a_clean_workspace_on_the_branch_is_fast_forwarded_and_a_dirty_one_is_not() {
        let mut dirty = Fake::new(|command| {
            (command.contains("arche status") && !command.contains("test"))
                .then(|| text("branch: design-task-1\nChanges to be committed:\n  A source/x.rs\n"))
        });
        prepare(&mut dirty, &project(), "task-1", &target("design-", false))
            .await
            .unwrap();
        assert!(!dirty.ran("arche pull"));

        let mut clean = Fake::new(|command| {
            command
                .contains("arche status")
                .then(|| text("branch: design-task-1\n"))
        });
        prepare(&mut clean, &project(), "task-1", &target("design-", false))
            .await
            .unwrap();
        assert!(clean.ran("arche pull"));
    }

    #[tokio::test]
    async fn source_alignment_checks_out_the_projects_git_branch() {
        let mut shell = Fake::new(|_| None);
        align_source(&mut shell, &project()).await.unwrap();
        assert!(shell.ran("arche source set-url 'https://example/project.git'"));
        assert!(shell.ran("arche source fetch"));
        assert!(shell.ran("arche source checkout 'main'"));
    }

    #[tokio::test]
    async fn a_project_without_a_design_remote_or_source_is_refused() {
        let mut shell = Fake::new(|_| None);
        let mut no_design = project();
        no_design.arche_url = " ".to_owned();
        let error = prepare(&mut shell, &no_design, "task-1", &target("design-", true))
            .await
            .unwrap_err();
        assert_eq!(error, "project has no Arche design remote");
        assert!(shell.commands().is_empty());

        let mut no_source = project();
        no_source.git_repository = String::new();
        let error = align_source(&mut shell, &no_source).await.unwrap_err();
        assert_eq!(error, "project has no Git repository");
    }

    #[test]
    fn status_sections_are_parsed_once() {
        let report = parse_status(
            "repository: x\nbranch: main\nChanges to be committed:\n  A source/a.rs\n\
             Changes not staged for commit:\n  M source/b.rs\n",
        );
        assert_eq!(report.branch, "main");
        assert_eq!(report.staged, vec!["A source/a.rs".to_owned()]);
        assert_eq!(report.unstaged, vec!["M source/b.rs".to_owned()]);
    }
}
