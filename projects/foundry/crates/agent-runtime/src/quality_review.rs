//! Deterministic quality-review gate node.
//!
//! Reviewer graphs prepare the branch, run their LLM review node and upload
//! comments. This node then does all mechanical gate work:
//!
//! 1. read the open comments the round started with and the ones on the branch
//!    now; only the comments added by this reviewer count as `has_comments`;
//! 2. read the project quality level through the `project` tool;
//! 3. compute the blocking budget and clean-prefix candidate;
//! 4. send the stage operation (`approved`, `approved_with_comments` or
//!    `rejected`).

use crate::quality_gate::{QualityGate, QualityReviewOutcome};
use crate::tool_shell::{call_shell, command_error, quote};
use async_trait::async_trait;
use graph_agent::{Context, Node, NodeError, TransitionIndex};
use serde_json::{Value, json};

/// Snapshots the ids of the comments already open before the reviewer writes
/// any, so the gate can tell this reviewer's comments from inherited ones.
pub struct CommentSnapshotNode {
    /// Arche comment command without the leading `arche`, ending in `--open`.
    comment_command: String,
}

impl CommentSnapshotNode {
    pub fn new(comment_command: impl Into<String>) -> Self {
        Self {
            comment_command: comment_command.into(),
        }
    }
}

#[async_trait]
impl Node for CommentSnapshotNode {
    async fn run(&self, _input: Value, ctx: &mut Context) -> Result<Value, NodeError> {
        let workspace = workspace(ctx)?;
        let output = match call_shell(
            ctx,
            &format!("cd {} && arche {}", quote(&workspace), self.comment_command),
        )
        .await
        {
            Ok(output) if output.exit_code == Some(0) => output,
            Ok(output) => {
                return Ok(json!({
                    "ok": false,
                    "error": command_error("arche comment list", &output),
                }));
            }
            Err(error) => return Ok(json!({"ok": false, "error": error})),
        };
        let ids = open_comment_ids(&output.stdout);
        let count = ids.len();
        ctx.set_var("review_open_comments_before", ids)?;
        Ok(json!({"ok": true, "open_comments": count}))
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

/// Comment ids in `arche comment list` output. Each comment starts a line with
/// its id, followed by tab-separated state, target and body; indented lines are
/// annotations.
fn open_comment_ids(stdout: &str) -> Vec<String> {
    stdout
        .lines()
        .filter_map(|line| {
            let id = line.split('\t').next()?.trim();
            let bytes = id.as_bytes();
            let shape_ok = bytes.len() == 36
                && bytes.iter().enumerate().all(|(index, byte)| {
                    if matches!(index, 8 | 13 | 18 | 23) {
                        *byte == b'-'
                    } else {
                        byte.is_ascii_hexdigit()
                    }
                });
            shape_ok.then(|| id.to_owned())
        })
        .collect()
}

pub struct QualityGateNode {
    /// Workflow stage name, for example `review_l2`.
    stage: String,
    /// Quality stage key in `project quality_get`, for example `requirement`.
    quality_stage: &'static str,
    /// Reviewer index, 1..=4.
    reviewer_index: u8,
    /// Arche comment command without the leading `arche`.
    comment_command: String,
}

impl QualityGateNode {
    pub fn new(
        stage: impl Into<String>,
        quality_stage: &'static str,
        reviewer_index: u8,
        comment_command: impl Into<String>,
    ) -> Self {
        Self {
            stage: stage.into(),
            quality_stage,
            reviewer_index,
            comment_command: comment_command.into(),
        }
    }
}

#[async_trait]
impl Node for QualityGateNode {
    async fn run(&self, _input: Value, ctx: &mut Context) -> Result<Value, NodeError> {
        let workspace = workspace(ctx)?;
        let comments = match call_shell(
            ctx,
            &format!("cd {} && arche {}", quote(&workspace), self.comment_command),
        )
        .await
        {
            Ok(output) if output.exit_code == Some(0) => output,
            Ok(output) => {
                return Ok(json!({
                    "ok": false,
                    "error": command_error("arche comment list", &output),
                }));
            }
            Err(error) => return Ok(json!({"ok": false, "error": error})),
        };
        // `has_comments` means "this reviewer wrote at least one open
        // comment". A plain "any open comment exists" test would also count
        // comments left open by an earlier reviewer of the same round (they
        // return `approved_with_comments` on purpose) or carried over from the
        // branch baseline, and would reject a round nobody reviewed.
        let has_comments = match ctx.var::<Vec<String>>("review_open_comments_before") {
            Ok(before) => open_comment_ids(&comments.stdout)
                .iter()
                .any(|id| !before.contains(id)),
            Err(_) => !comments.stdout.trim().is_empty(),
        };

        let registry = ctx.tool_registry()?.clone();
        let project = match registry
            .call(
                "project",
                json!({ "action": "quality_get" }),
                ctx.tool_context(),
            )
            .await
        {
            Ok(output) if !output.is_error => {
                match serde_json::from_str::<Value>(&output.content) {
                    Ok(value) => value,
                    Err(error) => {
                        return Ok(json!({
                            "ok": false,
                            "error": format!("project quality_get returned invalid JSON: {error}"),
                        }));
                    }
                }
            }
            Ok(output) => return Ok(json!({"ok": false, "error": output.content})),
            Err(error) => return Ok(json!({"ok": false, "error": error.message})),
        };
        let Some(current_level) = project
            .get("quality")
            .and_then(|quality| quality.get(self.quality_stage))
            .and_then(Value::as_u64)
        else {
            return Ok(json!({
                "ok": false,
                "error": format!(
                    "project quality_get has no stage {}",
                    self.quality_stage
                ),
            }));
        };
        let current_level = current_level as u8;

        let mut gate = QualityGate::new(current_level);
        let outcome = gate.review(self.reviewer_index, has_comments);
        let operation = format!(
            "{}:{}",
            self.stage,
            match outcome {
                QualityReviewOutcome::Approved => "approved",
                QualityReviewOutcome::ApprovedWithComments => "approved_with_comments",
                QualityReviewOutcome::Rejected => "rejected",
            }
        );
        let task_id = ctx.var::<String>("task_id")?;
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
                "operation": operation,
                "outcome": format!("{outcome:?}"),
                "current_level": current_level,
                "blocking_reviewers": gate.blocking_reviewers(),
                "candidate_level": gate.candidate_level(),
                "has_comments": has_comments,
            })),
            Ok(output) => Ok(json!({
                "ok": false,
                "operation": operation,
                "error": output.content,
            })),
            Err(error) => Ok(json!({
                "ok": false,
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

fn workspace(ctx: &Context) -> Result<String, NodeError> {
    ctx.var::<String>("arche_workspace")
        .or_else(|_| ctx.var::<String>("workspace"))
        .map_err(Into::into)
}
