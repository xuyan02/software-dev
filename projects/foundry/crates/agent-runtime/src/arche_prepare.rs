//! Deterministic Arche workspace preparation.
//!
//! The node owns the `/home/project` checkout used by later nodes. The rules -
//! health check, clone, fetch, branch selection, pull - live in
//! [`crate::workspace`] so every stage that prepares the same checkout follows
//! the same decisions; this node only says which branch this workflow wants and
//! publishes the result into the run context.

use crate::Shell;
use crate::workspace::{self, Project, ShellCommands, Target};
use async_trait::async_trait;
use graph_agent::{Context, Node, NodeError, TransitionIndex};
use serde_json::{Value, json};
use std::sync::Arc;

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
        let project = Project::read(ctx).await?;
        let task_id = ctx.var::<String>("task_id")?;
        let target = Target {
            branch_prefix: &self.branch_prefix,
            create_branch: self.create_branch,
            onto: None,
        };
        let prepared =
            match workspace::prepare(&mut ShellCommands(&self.shell), &project, &task_id, &target)
                .await
            {
                Ok(prepared) => prepared,
                // A preparation that cannot be completed is an answer to this node,
                // not a graph error: the workflow has a `failed` exit for it.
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
