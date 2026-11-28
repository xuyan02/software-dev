//! Shared decision node for interaction review stages.
//!
//! After a reviewer uploads comments, decide `approved` or `rejected` from the
//! presence of open comments and send the current stage's operation.

use crate::{Shell, ShellOutput};
use async_trait::async_trait;
use graph_agent::{Context, Node, NodeError, TransitionIndex};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(300);

pub struct InteractionReviewDecisionNode {
    shell: Arc<dyn Shell>,
}

impl InteractionReviewDecisionNode {
    pub fn new(shell: Arc<dyn Shell>) -> Self {
        Self { shell }
    }
}

#[async_trait]
impl Node for InteractionReviewDecisionNode {
    async fn run(&self, _input: Value, ctx: &mut Context) -> Result<Value, NodeError> {
        let task_id = ctx.var::<String>("task_id")?;
        let registry = ctx.tool_registry()?.clone();
        let comments = match run_arche(
            &self.shell,
            &workspace(ctx)?,
            "comment list interaction --subtree --open",
        )
        .await
        {
            Ok(output) if output.exit_code == Some(0) => output.stdout,
            Ok(output) => {
                return Ok(json!({
                    "ok": false,
                    "error": command_error("arche comment list", &output),
                }));
            }
            Err(error) => return Ok(json!({"ok": false, "error": error})),
        };
        let decision = if comments.trim().is_empty() {
            "approved"
        } else {
            "rejected"
        };

        let task = match registry
            .call(
                "task_get",
                json!({ "task_id": task_id }),
                ctx.tool_context(),
            )
            .await
        {
            Ok(output) if !output.is_error => {
                match serde_json::from_str::<Value>(&output.content) {
                    Ok(task) => task,
                    Err(error) => {
                        return Ok(json!({
                            "ok": false,
                            "error": format!("task_get returned invalid JSON: {error}"),
                        }));
                    }
                }
            }
            Ok(output) => return Ok(json!({"ok": false, "error": output.content})),
            Err(error) => return Ok(json!({"ok": false, "error": error.message})),
        };
        let (stage, operation) = match review_operation(&task, decision) {
            Ok(value) => value,
            Err(error) => return Ok(json!({"ok": false, "error": error})),
        };
        match registry
            .call(
                "task_operation",
                json!({ "task_id": task_id, "operation": operation }),
                ctx.tool_context(),
            )
            .await
        {
            Ok(output) if !output.is_error => Ok(json!({
                "ok": true,
                "decision": decision,
                "stage": stage,
                "operation": operation,
                "response": output.content,
            })),
            Ok(output) => Ok(json!({
                "ok": false,
                "decision": decision,
                "stage": stage,
                "operation": operation,
                "error": output.content,
            })),
            Err(error) => Ok(json!({
                "ok": false,
                "decision": decision,
                "stage": stage,
                "operation": operation,
                "error": error.message,
            })),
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

fn review_operation(task: &Value, decision: &str) -> Result<(String, String), String> {
    let stage = task
        .get("stage")
        .and_then(Value::as_str)
        .filter(|stage| !stage.is_empty())
        .ok_or_else(|| "task has no current stage".to_owned())?;
    let operation = format!("{stage}:{decision}");
    let allowed = task
        .get("allowed_operations")
        .and_then(Value::as_array)
        .ok_or_else(|| "task has no allowed operations".to_owned())?;
    if !allowed
        .iter()
        .filter_map(|operation| operation.get("name").and_then(Value::as_str))
        .any(|name| name == operation)
    {
        return Err(format!(
            "stage {stage} does not allow operation {operation}"
        ));
    }
    Ok((stage.to_owned(), operation))
}

fn workspace(ctx: &Context) -> Result<String, NodeError> {
    match ctx.var::<String>("arche_workspace") {
        Ok(workspace) => Ok(workspace),
        Err(_) => Ok(ctx
            .var::<String>("workspace")
            .unwrap_or_else(|_| "/home/project".to_owned())),
    }
}

async fn run_arche(
    shell: &Arc<dyn Shell>,
    workspace: &str,
    args: &str,
) -> Result<ShellOutput, String> {
    let command = format!("cd '{}' && arche {}", workspace, args);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_the_review_operation() {
        let task = json!({
            "stage": "definition_review",
            "allowed_operations": [
                {"name": "definition_review:approved"},
                {"name": "definition_review:rejected"}
            ]
        });
        assert_eq!(
            review_operation(&task, "approved").unwrap(),
            (
                "definition_review".to_owned(),
                "definition_review:approved".to_owned()
            )
        );
        assert_eq!(
            review_operation(&task, "rejected").unwrap(),
            (
                "definition_review".to_owned(),
                "definition_review:rejected".to_owned()
            )
        );
    }
}
