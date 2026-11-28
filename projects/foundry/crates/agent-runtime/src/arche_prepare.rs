//! Deterministic Arche workspace preparation.
//!
//! The node owns the `/home/project` checkout used by later nodes:
//! health checking, cloning, fetching, branch selection and pull.

use crate::{Shell, ShellOutput};
use async_trait::async_trait;
use graph_agent::{Context, Node, NodeError, TransitionIndex};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

/// Prepare `/home/project` for later graph nodes.
///
/// `branch_prefix` is joined with the task id. A prefix ending in `/` or `-`
/// is used as-is; otherwise `-` is inserted between prefix and task id.
/// `create_branch` controls what happens when the remote branch is missing:
/// `true` creates it, `false` selects the `failed` transition.
pub struct ArchePrepareNode {
    shell: Arc<dyn Shell>,
    branch_prefix: String,
    create_branch: bool,
}

impl ArchePrepareNode {
    pub fn new(
        shell: Arc<dyn Shell>,
        branch_prefix: impl Into<String>,
        create_branch: bool,
    ) -> Self {
        Self {
            shell,
            branch_prefix: branch_prefix.into(),
            create_branch,
        }
    }
}

#[async_trait]
impl Node for ArchePrepareNode {
    async fn run(&self, _input: Value, ctx: &mut Context) -> Result<Value, NodeError> {
        let project = project_info(ctx).await?;
        let task_id = ctx.var::<String>("task_id")?;
        let result = prepare_arche(
            &self.shell,
            &project,
            &task_id,
            &self.branch_prefix,
            self.create_branch,
        )
        .await?;

        if let Some(workspace) = result.get("workspace").and_then(Value::as_str) {
            ctx.set_var("workspace", workspace.to_owned())?;
        }
        if let Some(arche_workspace) = result.get("arche_workspace").and_then(Value::as_str) {
            ctx.set_var("arche_workspace", arche_workspace.to_owned())?;
        }
        ctx.set_var("project_id", project.id.clone())?;
        ctx.set_var("design_space_url", project.design_space_url.clone())?;
        ctx.set_var("design_space_branch", project.design_space_branch.clone())?;
        if let Some(branch) = result.get("branch").and_then(Value::as_str) {
            ctx.set_var("task_branch", branch.to_owned())?;
        }
        Ok(result)
    }

    fn to(&self, output: &Value, _ctx: &Context) -> Result<TransitionIndex, NodeError> {
        let failed = output
            .get("failed")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        Ok(TransitionIndex(if failed { 1 } else { 0 }))
    }

    fn transition_count(&self) -> usize {
        2
    }
}

async fn prepare_arche(
    shell: &Arc<dyn Shell>,
    project: &ProjectInfo,
    task_id: &str,
    branch_prefix: &str,
    create_branch: bool,
) -> Result<Value, NodeError> {
    let workspace = "/home/project".to_owned();
    let arche_workspace = workspace.clone();
    let branch = if branch_prefix.ends_with('/') || branch_prefix.ends_with('-') {
        format!("{}{}", branch_prefix, task_id.trim())
    } else {
        format!("{}-{}", branch_prefix.trim_end_matches('-'), task_id.trim())
    };

    let project_exists = command_ok(shell, format!("test -d {}", q(&workspace))).await?;
    let healthy =
        project_exists && is_healthy(shell, &arche_workspace, &project.design_space_url).await?;

    if project_exists && !healthy {
        run_ok(shell, format!("rm -rf {}", q(&workspace))).await?;
    }

    if !project_exists || !healthy {
        run_ok(shell, format!("mkdir -p {}", q(&workspace))).await?;
        let clone = if project.design_space_branch.is_empty() {
            format!(
                "arche clone {} {}",
                q(&project.design_space_url),
                q(&arche_workspace)
            )
        } else {
            format!(
                "arche clone {} {} --branch {}",
                q(&project.design_space_url),
                q(&arche_workspace),
                q(&project.design_space_branch)
            )
        };
        run_ok(shell, clone).await?;
    } else {
        run_ok(shell, format!("cd {} && arche fetch", q(&arche_workspace))).await?;
    }

    let remote_branch = format!("{}/.arche/refs/remotes/origin/{}", arche_workspace, branch);
    let remote_exists = command_ok(shell, format!("test -f {}", q(&remote_branch))).await?;

    let mut created = false;
    if remote_exists {
        run_ok(
            shell,
            format!(
                "cd {} && arche checkout {}",
                q(&arche_workspace),
                q(&branch)
            ),
        )
        .await?;
        run_ok(shell, format!("cd {} && arche pull", q(&arche_workspace))).await?;
    } else {
        let local_checkout =
            arche(shell, &arche_workspace, format!("checkout {}", q(&branch))).await?;
        if local_checkout.exit_code == Some(0) {
            // A local-only branch has no remote to pull from.
        } else if create_branch {
            run_ok(
                shell,
                format!(
                    "cd {} && arche checkout -b {}",
                    q(&arche_workspace),
                    q(&branch)
                ),
            )
            .await?;
            created = true;
        } else {
            return Ok(json!({
                "failed": true,
                "error": format!(
                    "remote branch {branch} does not exist and create_branch is false"
                ),
                "workspace": workspace,
                "arche_workspace": arche_workspace,
                "branch": branch,
            }));
        }
    }

    Ok(json!({
        "failed": false,
        "workspace": workspace,
        "arche_workspace": arche_workspace,
        "branch": branch,
        "created": created,
        "remote_branch": remote_exists,
    }))
}

async fn is_healthy(
    shell: &Arc<dyn Shell>,
    arche_workspace: &str,
    expected_remote: &str,
) -> Result<bool, NodeError> {
    if expected_remote.trim().is_empty() {
        return Ok(false);
    }
    if !command_ok(
        shell,
        format!("test -d {}", q(&format!("{arche_workspace}/.arche"))),
    )
    .await?
    {
        return Ok(false);
    }
    if !command_ok(shell, format!("cd {} && arche status", q(arche_workspace))).await? {
        return Ok(false);
    }
    if !command_ok(
        shell,
        format!("cd {} && arche log --limit 1", q(arche_workspace)),
    )
    .await?
    {
        return Ok(false);
    }
    if !command_ok(
        shell,
        format!("cd {} && arche ls >/dev/null", q(arche_workspace)),
    )
    .await?
    {
        return Ok(false);
    }
    let remote = arche(shell, arche_workspace, "remote show".to_owned()).await?;
    if remote.exit_code != Some(0) {
        return Ok(false);
    }
    Ok(remote.stdout.trim().trim_end_matches('/') == expected_remote.trim().trim_end_matches('/'))
}

async fn project_info(ctx: &mut Context) -> Result<ProjectInfo, NodeError> {
    let registry = ctx.tool_registry()?.clone();
    let output = registry
        .call("project", json!({"action": "get"}), ctx.tool_context())
        .await
        .map_err(|error| NodeError::failed(error.message))?;
    if output.is_error {
        return Err(NodeError::failed(output.content));
    }
    let text = output.content;
    let value: Value = serde_json::from_str(&text)
        .map_err(|error| NodeError::failed(format!("project json: {error}")))?;
    let field = |name: &str| {
        value
            .get(name)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    let project = ProjectInfo {
        id: field("id"),
        design_space_url: field("design_space_url"),
        design_space_branch: field("design_space_branch"),
    };
    if project.id.is_empty() {
        return Err(NodeError::failed("project has no id".to_owned()));
    }
    if project.design_space_url.is_empty() {
        return Err(NodeError::failed(
            "project has no Arche design remote".to_owned(),
        ));
    }
    Ok(project)
}

struct ProjectInfo {
    id: String,
    design_space_url: String,
    design_space_branch: String,
}

async fn command_ok(shell: &Arc<dyn Shell>, command: String) -> Result<bool, NodeError> {
    Ok(exec(shell, command).await?.exit_code == Some(0))
}

async fn run_ok(shell: &Arc<dyn Shell>, command: String) -> Result<ShellOutput, NodeError> {
    let output = exec(shell, command.clone()).await?;
    if output.exit_code != Some(0) {
        return Err(NodeError::failed(format!(
            "command failed: {command}\n{}",
            output.stderr
        )));
    }
    Ok(output)
}

async fn arche(
    shell: &Arc<dyn Shell>,
    workspace: &str,
    args: String,
) -> Result<ShellOutput, NodeError> {
    exec(shell, format!("cd {} && arche {}", q(workspace), args)).await
}

async fn exec(shell: &Arc<dyn Shell>, command: String) -> Result<ShellOutput, NodeError> {
    match tokio::time::timeout(Duration::from_secs(300), shell.exec(&command)).await {
        Ok(Ok(output)) => Ok(output),
        Ok(Err(error)) => Err(NodeError::failed(error.to_string())),
        Err(_) => Err(NodeError::failed(format!(
            "shell command timed out: {command}"
        ))),
    }
}

fn q(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ToolError;
    use async_trait::async_trait;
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

    fn output(code: i32) -> ShellOutput {
        ShellOutput {
            exit_code: Some(code),
            stdout: String::new(),
            stderr: String::new(),
        }
    }

    fn project() -> ProjectInfo {
        ProjectInfo {
            id: "project".to_owned(),
            design_space_url: "ssh://foundry@example/project".to_owned(),
            design_space_branch: "source".to_owned(),
        }
    }

    #[tokio::test]
    async fn clones_when_project_directory_is_missing() {
        let shell = FakeShell::new(|command| {
            if command.contains("test -d '/home/project'") {
                output(1)
            } else {
                output(0)
            }
        });
        let result = prepare_arche(
            &(shell.clone() as Arc<dyn Shell>),
            &project(),
            "task-1",
            "requirement-",
            false,
        )
        .await
        .unwrap();
        assert_eq!(result["failed"], false);
        assert_eq!(result["branch"], "requirement-task-1");
        let commands = shell.commands();
        assert!(
            commands
                .iter()
                .any(|command| command.contains("arche clone"))
        );
        assert!(
            commands
                .iter()
                .any(|command| command.contains("arche checkout"))
        );
        assert!(
            commands
                .iter()
                .any(|command| command.contains("arche pull"))
        );
    }

    #[tokio::test]
    async fn slash_prefix_is_used_as_a_branch_directory() {
        let shell = FakeShell::new(|command| {
            if command.contains("test -d '/home/project'") {
                output(1)
            } else {
                output(0)
            }
        });
        let result = prepare_arche(
            &(shell.clone() as Arc<dyn Shell>),
            &project(),
            "task-1",
            "requirements/",
            true,
        )
        .await
        .unwrap();
        assert_eq!(result["failed"], false);
        assert_eq!(result["branch"], "requirements/task-1");
    }

    #[tokio::test]
    async fn missing_remote_branch_fails_when_creation_is_disabled() {
        let shell = FakeShell::new(|command| {
            if command.contains("test -d '/home/project'")
                || command.contains("test -f")
                || command.contains("arche checkout")
            {
                output(1)
            } else {
                output(0)
            }
        });
        let result = prepare_arche(
            &(shell.clone() as Arc<dyn Shell>),
            &project(),
            "task-1",
            "requirement-",
            false,
        )
        .await
        .unwrap();
        assert_eq!(result["failed"], true);
        assert!(result["error"].as_str().unwrap().contains("does not exist"));
        assert!(
            !shell
                .commands()
                .iter()
                .any(|command| command.contains("arche checkout -b"))
        );
    }

    #[tokio::test]
    async fn missing_remote_branch_can_be_created() {
        let shell = FakeShell::new(|command| {
            if command.contains("test -d '/home/project'")
                || command.contains("test -f")
                || (command.contains("arche checkout ") && !command.contains("arche checkout -b"))
            {
                output(1)
            } else {
                output(0)
            }
        });
        let result = prepare_arche(
            &(shell.clone() as Arc<dyn Shell>),
            &project(),
            "task-1",
            "requirement-",
            true,
        )
        .await
        .unwrap();
        assert_eq!(result["failed"], false);
        assert_eq!(result["created"], true);
        assert!(
            shell
                .commands()
                .iter()
                .any(|command| command.contains("arche checkout -b"))
        );
        assert!(
            !shell
                .commands()
                .iter()
                .any(|command| command.contains("arche pull"))
        );
    }

    #[tokio::test]
    async fn removes_unhealthy_project_before_cloning() {
        let shell = FakeShell::new(|command| {
            if command.contains("test -d '/home/project'")
                || command.contains("test -d '/home/project/.arche'")
            {
                output(0)
            } else if command.contains("arche status") {
                output(1)
            } else {
                output(0)
            }
        });
        let result = prepare_arche(
            &(shell.clone() as Arc<dyn Shell>),
            &project(),
            "task-1",
            "requirement-",
            false,
        )
        .await
        .unwrap();
        assert_eq!(result["failed"], false);
        let commands = shell.commands();
        assert!(
            commands
                .iter()
                .any(|command| command.contains("rm -rf '/home/project'"))
        );
        assert!(
            commands
                .iter()
                .any(|command| command.contains("arche clone"))
        );
    }
}
