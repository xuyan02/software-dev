//! The shell, `arche` and graph-variable helpers every node here uses.

use crate::tool_shell::quote;
use crate::workspace::{self, Commands, Project, ShellCommands};
use crate::{Shell, ShellOutput};
use graph_agent::{Context, NodeError};
use serde::Serialize;
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;

use super::Verdict;

pub(crate) async fn exec(
    shell: &Arc<dyn Shell>,
    command: String,
) -> Result<ShellOutput, NodeError> {
    match tokio::time::timeout(Duration::from_secs(300), shell.exec(&command)).await {
        Ok(Ok(output)) => Ok(output),
        Ok(Err(error)) => Err(NodeError::failed(error.to_string())),
        Err(_) => Err(NodeError::failed(format!(
            "shell command timed out: {command}"
        ))),
    }
}

pub(crate) async fn arche(
    shell: &Arc<dyn Shell>,
    workspace: &str,
    args: String,
) -> Result<ShellOutput, NodeError> {
    let command = format!("cd {} && arche {}", quote(workspace), args);
    exec(shell, command).await
}

pub(crate) async fn arche_ok(
    shell: &Arc<dyn Shell>,
    workspace: &str,
    args: String,
) -> Result<String, NodeError> {
    let output = arche(shell, workspace, args.clone()).await?;
    if output.exit_code != Some(0) {
        return Err(NodeError::failed(format!(
            "arche {args} failed:\n{}",
            output.stderr
        )));
    }
    Ok(output.stdout)
}

pub(crate) async fn arche_source(
    shell: &Arc<dyn Shell>,
    workspace: &str,
    args: String,
) -> Result<String, NodeError> {
    let output = arche(shell, workspace, format!("source {args}")).await?;
    if output.exit_code != Some(0) {
        return Err(NodeError::failed(format!(
            "arche source {args} failed:\n{}",
            output.stderr
        )));
    }
    Ok(output.stdout)
}

/// Put the checkout on `base_branch` and align its Git worktree.
///
/// A checkout that is healthy for this project but cannot reach `base_branch`
/// is replaced: the workspace is disposable, and a branch left over from
/// another task would otherwise be carried into every later step.
pub(crate) async fn prepare_checkout(
    commands: &mut ShellCommands<'_>,
    project: &Project,
    base_branch: &str,
) -> Result<(), String> {
    workspace::ensure_cloned(commands, project, Some(base_branch)).await?;
    let reset = commands
        .run(&format!(
            "cd {} && arche reset --hard",
            quote(workspace::WORKSPACE)
        ))
        .await?;
    let checkout = commands
        .run(&format!(
            "cd {} && arche checkout {}",
            quote(workspace::WORKSPACE),
            quote(base_branch)
        ))
        .await?;
    if !reset.ok() || !checkout.ok() {
        commands
            .run(&format!("rm -rf {}", quote(workspace::WORKSPACE)))
            .await?;
        workspace::ensure_cloned(commands, project, Some(base_branch)).await?;
    } else {
        // Both are best effort: the branch may be local-only, and a pull that
        // fails is answered by the stage's own conflict handling.
        let _ = commands
            .run(&format!(
                "cd {} && arche fetch",
                quote(workspace::WORKSPACE)
            ))
            .await;
        let _ = commands
            .run(&format!("cd {} && arche pull", quote(workspace::WORKSPACE)))
            .await;
    }
    workspace::align_source(commands, project).await
}

pub(crate) fn workspace_path(ctx: &Context) -> Result<String, NodeError> {
    Ok(ctx.var("arche_workspace")?)
}

pub(crate) fn json_result<T: Serialize>(value: &T) -> Result<Value, NodeError> {
    serde_json::to_value(value).map_err(|error| NodeError::failed(error.to_string()))
}

pub(crate) fn parse_verdict(value: &Value) -> Verdict {
    serde_json::from_value(value.clone()).unwrap_or_else(|_| Verdict {
        passed: false,
        sections: Vec::new(),
        files: Vec::new(),
        directories: Vec::new(),
    })
}

pub(crate) fn no_progress(ctx: &mut Context, signature: String) -> Result<bool, NodeError> {
    let mut seen = ctx.var::<Vec<String>>("seen").unwrap_or_default();
    if seen.contains(&signature) {
        return Ok(true);
    }
    seen.push(signature);
    ctx.set_var("seen", seen)?;
    Ok(false)
}
