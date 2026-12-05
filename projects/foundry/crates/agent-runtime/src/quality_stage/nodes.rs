//! The nodes a quality stage graph is built from: prepare, verify and the prompt node the
//! LLM stages share.

use super::spec::StageSpec;
use crate::tool_shell::{call_shell, command_error, quote};
use crate::workspace::{self, Project, Target, ToolCommands};
use async_trait::async_trait;
use graph_agent::{Context, Node, NodeError, TransitionIndex};
use serde_json::{Value, json};

pub(super) struct StagePrepareNode {
    pub(super) spec: StageSpec,
    pub(super) create_branch: bool,
}

#[async_trait]
impl Node for StagePrepareNode {
    async fn run(&self, _input: Value, ctx: &mut Context) -> Result<Value, NodeError> {
        let task_id = ctx.var::<String>("task_id")?;
        let project = Project::read(ctx).await?;
        // Only the conflict round needs the target branch in this branch: every other
        // stage starts from it and its own commits are the design work. `--onto` walks
        // the same three-way object merge as `pull --rebase`, so an object both sides
        // changed still ends the round with a named conflict instead of a merge request
        // that can never be fast-forwarded.
        let stage = ctx.var::<String>("stage").unwrap_or_default();
        let onto = (stage.trim() == "conflict_resolution").then_some(project.arche_branch.as_str());
        let target = Target {
            branch_prefix: self.spec.branch_prefix,
            create_branch: self.create_branch,
            onto,
        };
        let prepared =
            match workspace::prepare(&mut ToolCommands(ctx), &project, &task_id, &target).await {
                Ok(prepared) => prepared,
                Err(error) => return Ok(json!({ "failed": true, "error": error })),
            };
        workspace::publish(ctx, &project, Some(&prepared))?;
        Ok(json!({
            "failed": false,
            "workspace": workspace::WORKSPACE,
            "arche_workspace": workspace::WORKSPACE,
            "branch": prepared.branch,
            "created": prepared.created,
            "remote_branch": prepared.remote_branch,
        }))
    }

    fn to(&self, output: &Value, _ctx: &Context) -> Result<TransitionIndex, NodeError> {
        Ok(TransitionIndex(
            if output.get("failed").and_then(Value::as_bool) == Some(true) {
                1
            } else {
                0
            },
        ))
    }

    fn transition_count(&self) -> usize {
        2
    }
}

pub(super) struct StageVerifyNode {
    pub(super) spec: StageSpec,
}

#[async_trait]
impl Node for StageVerifyNode {
    async fn run(&self, _input: Value, ctx: &mut Context) -> Result<Value, NodeError> {
        let workspace = workspace(ctx)?;
        let mut problems = Vec::new();
        for check in self.spec.checks {
            let command = format!("cd {} && {}", quote(&workspace), check.command);
            match call_shell(ctx, &command).await {
                Ok(output)
                    if output.exit_code == Some(0)
                        && (!check.empty_output
                            || (output.stdout.trim().is_empty()
                                && output.stderr.trim().is_empty())) => {}
                Ok(output) => problems.push(command_error(check.command, &output)),
                Err(error) => problems.push(format!("{} failed: {error}", check.command)),
            }
        }
        Ok(json!({
            "passed": problems.is_empty(),
            "problems": problems,
        }))
    }

    fn to(&self, output: &Value, _ctx: &Context) -> Result<TransitionIndex, NodeError> {
        Ok(TransitionIndex(
            if output.get("passed").and_then(Value::as_bool) == Some(true) {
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

fn workspace(ctx: &Context) -> Result<String, NodeError> {
    ctx.var::<String>("arche_workspace")
        .or_else(|_| ctx.var::<String>("workspace"))
        .map_err(Into::into)
}

pub(super) fn find_operation(task: &Value, prefix: &str) -> Option<String> {
    task.get("operations")
        .and_then(Value::as_array)?
        .iter()
        .filter_map(|operation| {
            operation
                .get("payload")
                .and_then(|payload| find_string(payload, prefix))
        })
        .next()
}

pub(super) fn find_string(value: &Value, prefix: &str) -> Option<String> {
    match value {
        Value::String(text) if text.starts_with(prefix) => Some(text.clone()),
        Value::Array(items) => items.iter().find_map(|item| find_string(item, prefix)),
        Value::Object(map) => map.values().find_map(|item| find_string(item, prefix)),
        _ => None,
    }
}
