//! Upload staged Arche design changes.
//!
//! The public node wraps a child graph:
//!
//! ```text
//! add --(object changes)--> commit (LLM) -> commit check -> push -> done
//!  |                                                        ^
//!  +----------------(comments only)-------------------------+
//!  |
//!  +-------------------------------------------------------> failed
//! ```
//!
//! The LLM node writes and executes the commit message only when there are
//! object changes. Its JSON reply is advisory: the commit check node verifies
//! the actual repository state, so a valid commit is not lost when the model
//! reports a malformed or pessimistic result. Comment-only runs skip the commit
//! and still push so comments reach the remote. The push node verifies that no
//! staged or unstaged object changes remain.

use crate::{Shell, ShellOutput};
use async_trait::async_trait;
use graph_agent::{
    Context, Graph, GraphError, GraphNode, LlmConfig, LlmNode, LlmParams, ModelProfileRef, Node,
    NodeError, PromptTemplate, TransitionIndex,
};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

const ADD_NODE: &str = "arche_upload_add";
const COMMIT_NODE: &str = "arche_upload_commit";
const COMMIT_CHECK_NODE: &str = "arche_upload_commit_check";
const PUSH_NODE: &str = "arche_upload_push";
const DONE_EXIT: &str = "done";
const FAILED_EXIT: &str = "failed";
const DEFAULT_WORKSPACE: &str = "/home/project";
const HEAD_BEFORE_VAR: &str = "arche_upload_head_before";
const TIMEOUT: Duration = Duration::from_secs(300);

/// Run `arche add`, an LLM-authored commit, and `arche push`.
pub struct ArcheUploadNode {
    graph: GraphNode,
}

impl ArcheUploadNode {
    pub fn new(shell: Arc<dyn Shell>) -> Result<Self, GraphError> {
        let graph = Graph::builder("arche-upload")
            .entry(ADD_NODE)
            .exit(DONE_EXIT)
            .exit(FAILED_EXIT)
            .node(
                ADD_NODE,
                ArcheAddNode {
                    shell: Arc::clone(&shell),
                },
            )
            .llm_node(COMMIT_NODE, ArcheCommitNode)
            .node(
                COMMIT_CHECK_NODE,
                ArcheCommitCheckNode {
                    shell: Arc::clone(&shell),
                },
            )
            .node(PUSH_NODE, ArchePushNode { shell })
            .edge(ADD_NODE, 0, COMMIT_NODE)
            .edge(ADD_NODE, 1, FAILED_EXIT)
            .edge(ADD_NODE, 2, PUSH_NODE)
            // The commit node is an LLM: it can create the commit and still
            // return malformed or pessimistic JSON. Verify the repository
            // state instead of trusting the model's `ok` field.
            .edge(COMMIT_NODE, 0, COMMIT_CHECK_NODE)
            .edge(COMMIT_NODE, 1, COMMIT_CHECK_NODE)
            .edge(COMMIT_CHECK_NODE, 0, PUSH_NODE)
            .edge(COMMIT_CHECK_NODE, 1, FAILED_EXIT)
            .edge(PUSH_NODE, 0, DONE_EXIT)
            .edge(PUSH_NODE, 1, FAILED_EXIT)
            .build()?;
        Ok(Self {
            // Any unexpected child error is a failed upload.
            graph: GraphNode::with_failure_exit(graph, FAILED_EXIT)?,
        })
    }
}

#[async_trait]
impl Node for ArcheUploadNode {
    async fn run(&self, input: Value, ctx: &mut Context) -> Result<Value, NodeError> {
        ctx.set_llm_config(
            COMMIT_NODE,
            LlmConfig {
                model: ModelProfileRef::new(""),
                shared_system: PromptTemplate::literal(""),
                tools: vec!["shell".to_owned()],
                params: LlmParams::default(),
            },
        );
        // The commit node must not inherit the writing/review conversation:
        // models tend to keep the previous node's output shape, which caused
        // commits to be reported as `{"message": ...}` instead of `{"ok": ...}`.
        // Run the upload subgraph with an isolated history and restore the
        // parent conversation afterwards.
        let history = ctx.history().clone();
        ctx.clear_history();
        let result = self.graph.run(input, ctx).await;
        ctx.replace_history(history);
        result
    }

    fn to(&self, output: &Value, ctx: &Context) -> Result<TransitionIndex, NodeError> {
        self.graph.to(output, ctx)
    }

    fn transition_count(&self) -> usize {
        self.graph.transition_count()
    }
}

struct ArcheAddNode {
    shell: Arc<dyn Shell>,
}

#[async_trait]
impl Node for ArcheAddNode {
    async fn run(&self, _input: Value, ctx: &mut Context) -> Result<Value, NodeError> {
        let workspace = workspace(ctx)?;
        match run_arche(&self.shell, &workspace, "add -A").await {
            Ok(output) if output.exit_code == Some(0) => {
                let status = match run_arche(&self.shell, &workspace, "status").await {
                    Ok(output) if output.exit_code == Some(0) => parse_status(&output.stdout),
                    Ok(output) => {
                        return Ok(json!({
                            "ok": false,
                            "workspace": workspace,
                            "error": command_error("arche status", &output),
                        }));
                    }
                    Err(error) => {
                        return Ok(json!({
                            "ok": false,
                            "workspace": workspace,
                            "error": error,
                        }));
                    }
                };
                let changed = !status.staged.is_empty() || !status.unstaged.is_empty();
                if changed {
                    match local_head(&self.shell, &workspace).await {
                        Ok(head) => ctx.set_var(HEAD_BEFORE_VAR, head)?,
                        Err(error) => {
                            return Ok(json!({
                                "ok": false,
                                "workspace": workspace,
                                "error": error,
                            }));
                        }
                    }
                }
                // Comments are not part of the object graph. A review run may
                // produce only comments, so the upload must still reach push
                // even when there is nothing to commit.
                ctx.set_var("arche_upload_comments_only", !changed)?;
                Ok(json!({
                    "ok": true,
                    "workspace": workspace,
                    "changed": changed,
                }))
            }
            Ok(output) => Ok(json!({
                "ok": false,
                "workspace": workspace,
                "error": command_error("arche add -A", &output),
            })),
            Err(error) => Ok(json!({
                "ok": false,
                "workspace": workspace,
                "error": error,
            })),
        }
    }

    fn to(&self, output: &Value, _ctx: &Context) -> Result<TransitionIndex, NodeError> {
        if output.get("ok").and_then(Value::as_bool) != Some(true) {
            return Ok(TransitionIndex(1));
        }
        Ok(TransitionIndex(
            if output.get("changed").and_then(Value::as_bool) == Some(true) {
                0
            } else {
                2
            },
        ))
    }

    fn transition_count(&self) -> usize {
        3
    }
}

struct ArcheCommitNode;

impl LlmNode for ArcheCommitNode {
    fn system(&self) -> &PromptTemplate {
        static TEMPLATE: std::sync::OnceLock<PromptTemplate> = std::sync::OnceLock::new();
        TEMPLATE.get_or_init(|| PromptTemplate::literal(COMMIT_SYSTEM_PROMPT))
    }

    fn user(&self) -> &PromptTemplate {
        static TEMPLATE: std::sync::OnceLock<PromptTemplate> = std::sync::OnceLock::new();
        TEMPLATE
            .get_or_init(|| PromptTemplate::parse(COMMIT_USER_PROMPT).expect("valid commit prompt"))
    }

    fn to(&self, output: &Value, _ctx: &Context) -> Result<TransitionIndex, NodeError> {
        Ok(TransitionIndex(
            if output.get("ok").and_then(Value::as_bool) == Some(true) {
                0
            } else {
                1
            },
        ))
    }

    fn transition_count(&self) -> usize {
        2
    }
}

/// Verify that the LLM commit actually happened and left a clean repository.
struct ArcheCommitCheckNode {
    shell: Arc<dyn Shell>,
}

#[async_trait]
impl Node for ArcheCommitCheckNode {
    async fn run(&self, _input: Value, ctx: &mut Context) -> Result<Value, NodeError> {
        let workspace = workspace(ctx)?;
        let status = match run_arche(&self.shell, &workspace, "status").await {
            Ok(output) if output.exit_code == Some(0) => parse_status(&output.stdout),
            Ok(output) => {
                return Ok(json!({
                    "ok": false,
                    "error": command_error("arche status", &output),
                }));
            }
            Err(error) => return Ok(json!({"ok": false, "error": error})),
        };
        if !status.staged.is_empty() || !status.unstaged.is_empty() {
            return Ok(json!({
                "ok": false,
                "error": "arche commit did not leave a clean index and worktree",
                "branch": status.branch,
                "staged": status.staged,
                "unstaged": status.unstaged,
            }));
        }
        let head = match local_head(&self.shell, &workspace).await {
            Ok(head) => head,
            Err(error) => return Ok(json!({"ok": false, "error": error})),
        };
        let before = ctx.var::<String>(HEAD_BEFORE_VAR).unwrap_or_default();
        if !before.is_empty() && before == head {
            return Ok(json!({
                "ok": false,
                "error": "arche commit did not create a new commit",
                "branch": status.branch,
                "head": head,
            }));
        }
        Ok(json!({
            "ok": true,
            "branch": status.branch,
            "head": head,
        }))
    }

    fn to(&self, output: &Value, _ctx: &Context) -> Result<TransitionIndex, NodeError> {
        Ok(TransitionIndex(
            if output.get("ok").and_then(Value::as_bool) == Some(true) {
                0
            } else {
                1
            },
        ))
    }

    fn transition_count(&self) -> usize {
        2
    }
}

const COMMIT_SYSTEM_PROMPT: &str = include_str!("../prompts/arche-upload/commit.system.md");

const COMMIT_USER_PROMPT: &str = include_str!("../prompts/arche-upload/commit.user.md");

struct ArchePushNode {
    shell: Arc<dyn Shell>,
}

#[async_trait]
impl Node for ArchePushNode {
    async fn run(&self, _input: Value, ctx: &mut Context) -> Result<Value, NodeError> {
        let workspace = workspace(ctx)?;
        let status = match run_arche(&self.shell, &workspace, "status").await {
            Ok(output) if output.exit_code == Some(0) => output,
            Ok(output) => {
                return Ok(json!({
                    "ok": false,
                    "error": command_error("arche status", &output),
                }));
            }
            Err(error) => {
                return Ok(json!({"ok": false, "error": error}));
            }
        };
        let status = parse_status(&status.stdout);
        if status.branch.is_empty() {
            return Ok(json!({
                "ok": false,
                "error": "arche status did not report a branch",
            }));
        }
        if !status.staged.is_empty() || !status.unstaged.is_empty() {
            return Ok(json!({
                "ok": false,
                "error": "arche upload did not leave a clean index and worktree",
                "branch": status.branch,
                "staged": status.staged,
                "unstaged": status.unstaged,
            }));
        }
        let comments_only = ctx
            .var::<bool>("arche_upload_comments_only")
            .unwrap_or(false);

        let local = match local_head(&self.shell, &workspace).await {
            Ok(hash) => hash,
            Err(error) => return Ok(json!({"ok": false, "error": error})),
        };
        let remote = match remote_head(&self.shell, &workspace, &status.branch).await {
            Ok(hash) => hash,
            Err(error) => return Ok(json!({"ok": false, "error": error})),
        };
        let ahead = match &remote {
            None => true,
            Some(remote) if remote == &local => false,
            Some(remote) => match local_history(&self.shell, &workspace).await {
                Ok(history) => history.iter().any(|hash| hash == remote),
                Err(error) => return Ok(json!({"ok": false, "error": error})),
            },
        };

        if !ahead && !comments_only {
            return Ok(json!({
                "ok": true,
                "pushed": false,
                "branch": status.branch,
                "local": local,
                "remote": remote,
            }));
        }

        match run_arche(&self.shell, &workspace, "push").await {
            Ok(output) if output.exit_code == Some(0) => Ok(json!({
                "ok": true,
                "pushed": true,
                "branch": status.branch,
                "local": local,
                "remote": remote,
            })),
            Ok(output) => Ok(json!({
                "ok": false,
                "error": command_error("arche push", &output),
                "branch": status.branch,
                "local": local,
                "remote": remote,
            })),
            Err(error) => Ok(json!({"ok": false, "error": error})),
        }
    }

    fn to(&self, output: &Value, _ctx: &Context) -> Result<TransitionIndex, NodeError> {
        Ok(TransitionIndex(
            if output.get("ok").and_then(Value::as_bool) == Some(true) {
                0
            } else {
                1
            },
        ))
    }

    fn transition_count(&self) -> usize {
        2
    }
}

#[derive(Debug, Default)]
struct StatusReport {
    branch: String,
    staged: Vec<String>,
    unstaged: Vec<String>,
}

fn parse_status(stdout: &str) -> StatusReport {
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

async fn local_head(shell: &Arc<dyn Shell>, workspace: &str) -> Result<String, String> {
    let output = run_arche(shell, workspace, "log --limit 1").await?;
    if output.exit_code != Some(0) {
        return Err(command_error("arche log --limit 1", &output));
    }
    parse_commit(&output.stdout).ok_or_else(|| "arche log did not report a commit".to_owned())
}

async fn remote_head(
    shell: &Arc<dyn Shell>,
    workspace: &str,
    branch: &str,
) -> Result<Option<String>, String> {
    let path = format!("{workspace}/.arche/refs/remotes/origin/{branch}");
    let output = run_shell(shell, format!("cat {}", q(&path))).await?;
    if output.exit_code != Some(0) {
        return Ok(None);
    }
    let hash = output.stdout.trim();
    if hash.is_empty() {
        Ok(None)
    } else {
        Ok(Some(hash.to_owned()))
    }
}

async fn local_history(shell: &Arc<dyn Shell>, workspace: &str) -> Result<Vec<String>, String> {
    let output = run_arche(shell, workspace, "log --limit 10000").await?;
    if output.exit_code != Some(0) {
        return Err(command_error("arche log --limit 10000", &output));
    }
    Ok(output
        .stdout
        .lines()
        .filter_map(|line| line.strip_prefix("commit "))
        .map(|hash| hash.trim().to_owned())
        .collect())
}

fn parse_commit(stdout: &str) -> Option<String> {
    stdout
        .lines()
        .find_map(|line| line.strip_prefix("commit "))
        .map(|hash| hash.trim().to_owned())
        .filter(|hash| !hash.is_empty())
}

fn workspace(ctx: &Context) -> Result<String, NodeError> {
    match ctx.var::<String>("arche_workspace") {
        Ok(workspace) => Ok(workspace),
        Err(_) => Ok(ctx
            .var::<String>("workspace")
            .unwrap_or_else(|_| DEFAULT_WORKSPACE.to_owned())),
    }
}

async fn run_arche(
    shell: &Arc<dyn Shell>,
    workspace: &str,
    args: impl AsRef<str>,
) -> Result<ShellOutput, String> {
    run_shell(
        shell,
        format!("cd {} && arche {}", q(workspace), args.as_ref()),
    )
    .await
}

async fn run_shell(shell: &Arc<dyn Shell>, command: String) -> Result<ShellOutput, String> {
    match tokio::time::timeout(TIMEOUT, shell.exec(&command)).await {
        Ok(Ok(output)) => Ok(output),
        Ok(Err(error)) => Err(error.to_string()),
        Err(_) => Err(format!("shell command timed out: {command}")),
    }
}

fn command_error(command: &str, output: &ShellOutput) -> String {
    let mut text = format!("{command} failed");
    if let Some(code) = output.exit_code {
        text.push_str(&format!(" (exit {code})"));
    }
    if !output.stdout.trim().is_empty() {
        text.push('\n');
        text.push_str(output.stdout.trim());
    }
    if !output.stderr.trim().is_empty() {
        text.push('\n');
        text.push_str(output.stderr.trim());
    }
    text
}

fn q(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ToolError;
    use std::sync::Mutex;

    struct FakeShell {
        commands: Mutex<Vec<String>>,
        respond: Box<dyn Fn(&str) -> ShellOutput + Send + Sync>,
    }

    impl FakeShell {
        fn new(respond: impl Fn(&str) -> ShellOutput + Send + Sync + 'static) -> Arc<Self> {
            Arc::new(Self {
                commands: Mutex::new(Vec::new()),
                respond: Box::new(respond),
            })
        }

        fn commands(&self) -> Vec<String> {
            self.commands.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl Shell for FakeShell {
        async fn exec(&self, command: &str) -> Result<ShellOutput, ToolError> {
            self.commands.lock().unwrap().push(command.to_owned());
            Ok((self.respond)(command))
        }

        async fn upload(
            &self,
            _local: &std::path::Path,
            _container_path: &str,
        ) -> Result<(), ToolError> {
            Err(ToolError::Failed("not supported".to_owned()))
        }
    }

    fn output(code: i32, stdout: &str) -> ShellOutput {
        ShellOutput {
            exit_code: Some(code),
            stdout: stdout.to_owned(),
            stderr: String::new(),
        }
    }

    fn clean_status(branch: &str) -> String {
        format!(
            "repository: /home/project\nbranch: {branch}\nHEAD: aaaa\n\n\
             Changes to be committed:\n\nChanges not staged for commit:\n"
        )
    }

    fn context() -> Context {
        let mut ctx = Context::new();
        ctx.set_var("arche_workspace", "/home/project".to_owned())
            .unwrap();
        ctx
    }

    #[tokio::test]
    async fn add_stages_everything() {
        let shell = FakeShell::new(|command| {
            if command.contains("arche status") {
                output(
                    0,
                    "repository: /home/project\nbranch: main\nHEAD: aaaa\n\n\
                     Changes to be committed:\n  M requirement/user/alice\n\n\
                     Changes not staged for commit:\n",
                )
            } else if command.contains("arche log") {
                output(0, "commit aaaa\nAuthor: test\n")
            } else {
                output(0, "")
            }
        });
        let node = ArcheAddNode {
            shell: shell.clone(),
        };
        let mut ctx = context();

        let result = node.run(Value::Null, &mut ctx).await.unwrap();

        assert_eq!(result["ok"], true);
        assert_eq!(result["workspace"], "/home/project");
        assert_eq!(result["changed"], true);
        assert_eq!(
            ctx.var::<String>(HEAD_BEFORE_VAR).unwrap(),
            "aaaa"
        );
        assert_eq!(node.to(&result, &ctx).unwrap(), TransitionIndex(0));
        assert_eq!(
            shell.commands(),
            vec![
                "cd '/home/project' && arche add -A",
                "cd '/home/project' && arche status",
                "cd '/home/project' && arche log --limit 1",
            ]
        );
    }

    #[tokio::test]
    async fn add_without_object_changes_goes_straight_to_push() {
        let shell = FakeShell::new(|command| {
            if command.contains("arche status") {
                output(0, &clean_status("main"))
            } else {
                output(0, "")
            }
        });
        let node = ArcheAddNode {
            shell: shell.clone(),
        };
        let mut ctx = context();

        let result = node.run(Value::Null, &mut ctx).await.unwrap();

        assert_eq!(result["ok"], true);
        assert_eq!(result["changed"], false);
        assert_eq!(node.to(&result, &ctx).unwrap(), TransitionIndex(2));
        assert!(ctx.var::<bool>("arche_upload_comments_only").unwrap());
    }

    #[tokio::test]
    async fn add_failure_goes_to_failed() {
        let shell = FakeShell::new(|_| output(1, "no such repository"));
        let node = ArcheAddNode {
            shell: shell.clone(),
        };
        let mut ctx = context();

        let result = node.run(Value::Null, &mut ctx).await.unwrap();

        assert_eq!(result["ok"], false);
        assert_eq!(node.to(&result, &ctx).unwrap(), TransitionIndex(1));
    }

    #[tokio::test]
    async fn push_skips_when_local_and_remote_match() {
        let shell = FakeShell::new(|command| {
            if command.contains("arche status") {
                output(0, &clean_status("main"))
            } else if command.contains("arche log") {
                output(0, "commit aaaa\nAuthor: test\n")
            } else if command.contains("cat ") {
                output(0, "aaaa\n")
            } else {
                output(0, "")
            }
        });
        let node = ArchePushNode {
            shell: shell.clone(),
        };
        let mut ctx = context();

        let result = node.run(Value::Null, &mut ctx).await.unwrap();

        assert_eq!(result["ok"], true);
        assert_eq!(result["pushed"], false);
        assert_eq!(node.to(&result, &ctx).unwrap(), TransitionIndex(0));
        assert!(
            !shell
                .commands()
                .iter()
                .any(|command| command == "cd '/home/project' && arche push")
        );
    }

    #[tokio::test]
    async fn push_runs_for_comments_only_even_when_local_matches_remote() {
        let shell = FakeShell::new(|command| {
            if command.contains("arche status") {
                output(0, &clean_status("main"))
            } else if command.contains("arche log") {
                output(0, "commit aaaa\nAuthor: test\n")
            } else if command.contains("cat ") {
                output(0, "aaaa\n")
            } else {
                output(0, "")
            }
        });
        let node = ArchePushNode {
            shell: shell.clone(),
        };
        let mut ctx = context();
        ctx.set_var("arche_upload_comments_only", true).unwrap();

        let result = node.run(Value::Null, &mut ctx).await.unwrap();

        assert_eq!(result["ok"], true);
        assert_eq!(result["pushed"], true);
        assert!(
            shell
                .commands()
                .iter()
                .any(|command| command == "cd '/home/project' && arche push")
        );
    }

    #[tokio::test]
    async fn push_rejects_an_uncommitted_index() {
        let shell = FakeShell::new(|command| {
            if command.contains("arche status") {
                output(
                    0,
                    "repository: /home/project\nbranch: main\nHEAD: aaaa\n\n\
                     Changes to be committed:\n  M requirement/user/alice\n\n\
                     Changes not staged for commit:\n  M requirement/story/main\n",
                )
            } else {
                output(0, "")
            }
        });
        let node = ArchePushNode {
            shell: shell.clone(),
        };
        let mut ctx = context();

        let result = node.run(Value::Null, &mut ctx).await.unwrap();

        assert_eq!(result["ok"], false);
        assert_eq!(node.to(&result, &ctx).unwrap(), TransitionIndex(1));
        assert_eq!(result["staged"][0], "M requirement/user/alice");
        assert_eq!(result["unstaged"][0], "M requirement/story/main");
        assert!(
            !shell
                .commands()
                .iter()
                .any(|command| command.contains("arche push"))
        );
    }

    #[tokio::test]
    async fn push_pushes_when_local_is_ahead() {
        let shell = FakeShell::new(|command| {
            if command.contains("arche status") {
                output(0, &clean_status("main"))
            } else if command.contains("arche log --limit 10000") {
                output(
                    0,
                    "commit bbbb\nAuthor: test\n\ncommit aaaa\nAuthor: test\n",
                )
            } else if command.contains("arche log --limit 1") {
                output(0, "commit bbbb\nAuthor: test\n")
            } else if command.contains("cat ") {
                output(0, "aaaa\n")
            } else {
                output(0, "")
            }
        });
        let node = ArchePushNode {
            shell: shell.clone(),
        };
        let mut ctx = context();

        let result = node.run(Value::Null, &mut ctx).await.unwrap();

        assert_eq!(result["ok"], true);
        assert_eq!(result["pushed"], true);
        assert!(
            shell
                .commands()
                .iter()
                .any(|command| command == "cd '/home/project' && arche push")
        );
    }

    #[tokio::test]
    async fn commit_check_accepts_a_clean_worktree_with_a_new_head() {
        let shell = FakeShell::new(|command| {
            if command.contains("arche status") {
                output(0, &clean_status("main"))
            } else if command.contains("arche log") {
                output(0, "commit bbbb\nAuthor: test\n")
            } else {
                output(0, "")
            }
        });
        let node = ArcheCommitCheckNode { shell };
        let mut ctx = context();
        ctx.set_var(HEAD_BEFORE_VAR, "aaaa".to_owned()).unwrap();

        let result = node.run(Value::Null, &mut ctx).await.unwrap();

        assert_eq!(result["ok"], true);
        assert_eq!(result["head"], "bbbb");
        assert_eq!(node.to(&result, &ctx).unwrap(), TransitionIndex(0));
    }

    #[tokio::test]
    async fn commit_check_rejects_an_uncommitted_index() {
        let shell = FakeShell::new(|command| {
            if command.contains("arche status") {
                output(
                    0,
                    "repository: /home/project\nbranch: main\nHEAD: aaaa\n\n\
                     Changes to be committed:\n  M requirement/user/alice\n\n\
                     Changes not staged for commit:\n",
                )
            } else {
                output(0, "")
            }
        });
        let node = ArcheCommitCheckNode { shell };
        let mut ctx = context();

        let result = node.run(Value::Null, &mut ctx).await.unwrap();

        assert_eq!(result["ok"], false);
        assert_eq!(node.to(&result, &ctx).unwrap(), TransitionIndex(1));
    }

    #[tokio::test]
    async fn commit_check_rejects_an_unchanged_head() {
        let shell = FakeShell::new(|command| {
            if command.contains("arche status") {
                output(0, &clean_status("main"))
            } else if command.contains("arche log") {
                output(0, "commit aaaa\nAuthor: test\n")
            } else {
                output(0, "")
            }
        });
        let node = ArcheCommitCheckNode { shell };
        let mut ctx = context();
        ctx.set_var(HEAD_BEFORE_VAR, "aaaa".to_owned()).unwrap();

        let result = node.run(Value::Null, &mut ctx).await.unwrap();

        assert_eq!(result["ok"], false);
        assert_eq!(result["error"], "arche commit did not create a new commit");
        assert_eq!(node.to(&result, &ctx).unwrap(), TransitionIndex(1));
    }

    #[test]
    fn commit_output_selects_the_next_node_or_failed() {
        let node = ArcheCommitNode;
        let ctx = context();
        assert_eq!(
            node.to(&json!({"ok": true}), &ctx).unwrap(),
            TransitionIndex(0)
        );
        assert_eq!(
            node.to(&json!({"ok": false}), &ctx).unwrap(),
            TransitionIndex(1)
        );
        assert_eq!(node.to(&json!({}), &ctx).unwrap(), TransitionIndex(1));
        assert_eq!(node.transition_count(), 2);
    }

    #[test]
    fn upload_graph_builds() {
        let shell = FakeShell::new(|_| output(0, ""));
        let node = ArcheUploadNode::new(shell).unwrap();
        assert_eq!(node.transition_count(), 2);
    }

    #[tokio::test]
    async fn upload_isolates_and_restores_the_parent_history() {
        let shell = FakeShell::new(|command| {
            if command.contains("arche status") {
                output(
                    0,
                    "repository: /home/project\nbranch: main\nHEAD: aaaa\n\n\
                     Changes to be committed:\n  M requirement/user/alice\n\n\
                     Changes not staged for commit:\n",
                )
            } else if command.contains("arche log") {
                output(0, "commit aaaa\nAuthor: test\n")
            } else {
                output(0, "")
            }
        });
        let node = ArcheUploadNode::new(shell).unwrap();
        let mut ctx = context();
        let mut history = graph_agent::History::default();
        history.push(graph_agent::LlmMessage::user("parent conversation"));
        ctx.replace_history(history);

        // The commit LLM has no runtime, so the child graph fails; the parent
        // history must still be restored unchanged.
        let result = node.run(Value::Null, &mut ctx).await.unwrap();

        assert_eq!(result["result"], "failed");
        assert_eq!(ctx.history().messages().len(), 1);
        assert_eq!(ctx.history().messages()[0].content, "parent conversation");
    }

    #[tokio::test]
    async fn upload_routes_internal_errors_to_failed() {
        let shell = FakeShell::new(|command| {
            if command.contains("arche status") {
                output(
                    0,
                    "repository: /home/project\nbranch: main\nHEAD: aaaa\n\n\
                     Changes to be committed:\n  M requirement/user/alice\n\n\
                     Changes not staged for commit:\n",
                )
            } else if command.contains("arche log") {
                output(0, "commit aaaa\nAuthor: test\n")
            } else {
                output(0, "")
            }
        });
        let node = ArcheUploadNode::new(shell).unwrap();
        let mut ctx = context();

        // The commit LLM node has no runtime in this context, so the child
        // graph errors and GraphNode must turn it into the failed result.
        let result = node.run(Value::Null, &mut ctx).await.unwrap();

        assert_eq!(result["result"], "failed");
        assert!(
            result["data"]["error"]
                .as_str()
                .unwrap()
                .contains("LLM runtime")
        );
        assert_eq!(node.to(&result, &ctx).unwrap(), TransitionIndex(1));
    }
}
