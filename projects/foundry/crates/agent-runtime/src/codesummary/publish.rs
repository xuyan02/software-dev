//! Publishing a finished round: checks, commit, push and the platform request.

use async_trait::async_trait;
use graph_agent::{Context, Node, NodeError, TransitionIndex};
use serde_json::{Value, json};
use std::sync::Arc;

use crate::Shell;
use crate::tool_shell::quote;

use super::*;

pub(crate) struct VerifyNode {
    pub(crate) shell: Arc<dyn Shell>,
    pub(crate) round: Round,
}

#[async_trait]
impl Node for VerifyNode {
    async fn run(&self, _input: Value, ctx: &mut Context) -> Result<Value, NodeError> {
        let workspace = workspace_path(ctx)?;
        arche_ok(&self.shell, &workspace, "add -A".to_owned()).await?;
        if let Err(error) = verify_worktree(&self.shell, &workspace).await {
            return Ok(json!({"failed":true, "error": error}));
        }

        let status = arche(&self.shell, &workspace, "status".to_owned())
            .await?
            .stdout;
        let has_staged = status.contains("Changes to be committed:");
        let mut commit = String::new();
        if has_staged {
            let source = arche_source(&self.shell, &workspace, "changes".to_owned()).await?;
            let short = source
                .lines()
                .find_map(|line| line.strip_prefix("commit: "))
                .map(|value| value.chars().take(12).collect::<String>())
                .unwrap_or_default();
            let git_branch = ctx.var::<String>("git_branch").unwrap_or_default();
            let message = format!("CodeSummary: {git_branch}@{short}");
            let output = arche(
                &self.shell,
                &workspace,
                format!("commit -m {} --author code-summary", quote(&message)),
            )
            .await?;
            if output.exit_code != Some(0) {
                return Err(NodeError::failed(format!(
                    "arche commit failed:\n{}",
                    output.stderr
                )));
            }
            commit = output.stdout.trim().to_owned();
            let pushed = arche(&self.shell, &workspace, "push".to_owned()).await?;
            if pushed.exit_code != Some(0) {
                return Err(NodeError::failed(format!(
                    "arche push failed:\n{}",
                    pushed.stderr
                )));
            }
        }
        // A group only reaches the review stage through a published branch. "Nothing staged"
        // means "nothing to submit" only for a group that never submitted anything: the
        // summary stage is re-entered (a style/content review sends it back, `failed` retries
        // into it, conflict resolution re-enters it), and `prepare` checks the group branch
        // out again, so the design committed last round is already in the branch and the
        // model re-summarising the same sources stages nothing.
        //
        // What the local worktree cannot answer is whether that branch ever reached the
        // platform: a local branch is here whether or not the round that created it managed
        // to `arche push` (a failed push fails the run and retries into this stage with the
        // commit already in the branch). The merge-request record for this task is the one
        // witness of "an earlier round handed this branch over", so it is what decides.
        let group_mode = self.round == Round::Group;
        let submitted_before = if group_mode {
            submitted_merge_request(ctx).await?
        } else {
            None
        };
        // A group branch with no merge request and nothing staged may be a branch whose push
        // never landed (the commit is in the branch, the platform never saw it), or a branch
        // that carries nothing to submit at all - `prepare` creates it from the target branch
        // when the group has no design change to make, or when an earlier group already
        // summarised its files. The local branch cannot tell the two apart: it exists in both
        // cases. What separates them is the content the branch holds *relative to the target
        // branch*: publishing the second kind pushed a branch whose head equals the target's
        // and then asked for a merge request, which the platform refuses
        // (`source branch has no new commit`), failing the group - and with it the whole
        // maintenance round - every round, and making the `skipped` exit (`result =
        // 'unchanged'`) unreachable.
        let mut publish = false;
        if group_mode && !has_staged && submitted_before.is_none() {
            let target_branch = ctx.var::<String>("group_target_branch")?;
            publish = ahead_of_target(&self.shell, &workspace, &target_branch).await?;
            if publish {
                let pushed = arche(&self.shell, &workspace, "push".to_owned()).await?;
                if pushed.exit_code != Some(0) {
                    return Err(NodeError::failed(format!(
                        "arche push failed:\n{}",
                        pushed.stderr
                    )));
                }
            }
        }
        // Whether this round put new content into the branch. It is what tells a resubmission
        // (`submitted` with the same head the review already saw, which re-reviews the same
        // design) apart from a submission, and the task caps the resubmissions on it: without
        // that, a rejection the summariser answers with "nothing to change" loops
        // `summary -> review -> summary` for as long as the task exists - one LLM run per
        // round, and the maintenance task above waiting on a group that never ends.
        let submit = group_mode && (has_staged || publish || submitted_before.is_some());
        let changed = has_staged || publish;
        if submit {
            let registry = ctx.tool_registry()?.clone();
            let task_id = ctx.var::<String>("task_id")?;
            let source_branch = ctx.var::<String>("group_source_branch")?;
            let target_branch = ctx.var::<String>("group_target_branch")?;
            registry
                .call(
                    "merge_request",
                    json!({
                        "action": "create_for_task",
                        "task_id": task_id,
                        "source_branch": source_branch,
                        "target_branch": target_branch,
                        "title": format!("CodeSummary: {source_branch}"),
                        "description": "Code summary group submitted for Arche design review",
                    }),
                    ctx.tool_context(),
                )
                .await
                .map_err(|error| {
                    NodeError::failed(format!("merge request creation failed: {}", error.message))
                })?;
        }
        Ok(json!({
            "next": "done",
            "commit": commit,
            "staged": has_staged,
            "changed": changed,
            "submitted": submit,
        }))
    }

    fn to(&self, output: &Value, _ctx: &Context) -> Result<TransitionIndex, NodeError> {
        Ok(TransitionIndex(
            if output.get("next").and_then(Value::as_str) == Some("done") {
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

/// The merge request the platform already recorded for this group task, if there is one.
///
/// The tool answers `{"merge_request": null}` for a task without a request; any other failure
/// means the record could not be read, which is a different thing and fails the run.
pub(crate) async fn submitted_merge_request(ctx: &Context) -> Result<Option<Value>, NodeError> {
    let registry = ctx.tool_registry()?.clone();
    let task_id = ctx.var::<String>("task_id")?;
    let output = registry
        .call(
            "merge_request",
            json!({"action": "get_for_task", "task_id": task_id}),
            ctx.tool_context(),
        )
        .await
        .map_err(|error| {
            NodeError::failed(format!(
                "cannot read the group merge request: {}",
                error.message
            ))
        })?;
    if output.is_error {
        return Err(NodeError::failed(format!(
            "cannot read the group merge request: {}",
            output.content
        )));
    }
    let value: Value = serde_json::from_str(&output.content)
        .map_err(|error| NodeError::failed(format!("merge request answer is not JSON: {error}")))?;
    Ok(value
        .get("merge_request")
        .filter(|request| !request.is_null())
        .cloned())
}

/// Whether the checked-out branch holds design content `reference` does not - i.e. whether
/// there is anything to publish. `arche diff --ref` compares the worktree, which equals the
/// branch head once the round has committed, against the reference branch's snapshot, and
/// prints one row per differing object after its two header lines.
///
/// This is the question the publish decision needs: "the branch exists" is true both for a
/// branch left by a round whose push failed and for the branch `prepare` just created from
/// the target, and only the first one has something to submit.
///
/// The answer has three values, not two: content, no content, and "the comparison could not
/// be made" - `arche` itself failed (shell error, the 300 s timeout) or the reference does
/// not resolve in this workspace. Folding the third into "no content" made the caller take
/// the `skipped` exit (`result = 'unchanged'`), so a transient failure ended the group as
/// "this group's design already matches the code" and the round carried on to integration and
/// merge without the design the group had committed to its branch. A failed comparison has to
/// fail the node: that ends the group in `failed`, which is visible and retryable, instead of
/// silently dropping the content.
pub(crate) async fn ahead_of_target(
    shell: &Arc<dyn Shell>,
    workspace: &str,
    reference: &str,
) -> Result<bool, NodeError> {
    let output = arche(shell, workspace, format!("diff --ref {}", quote(reference))).await?;
    if output.exit_code != Some(0) {
        let detail = if output.stderr.trim().is_empty() {
            output.stdout.trim()
        } else {
            output.stderr.trim()
        };
        return Err(NodeError::failed(format!(
            "arche diff --ref {reference} failed, so whether the branch has content to publish \
             is unknown:\n{detail}"
        )));
    }
    Ok(output.stdout.lines().count() > 2)
}

pub(crate) async fn verify_worktree(shell: &Arc<dyn Shell>, workspace: &str) -> Result<(), String> {
    // The commands and their pass rule live in `quality_stage::CODE_SUMMARY_CHECKS`, next to
    // the stage verify node that owns "what counts as passing"; a new check (or a change to
    // `empty_output`) must not have to be made twice.
    for check in crate::quality_stage::CODE_SUMMARY_CHECKS {
        let command = check
            .command
            .strip_prefix("arche ")
            .unwrap_or(check.command);
        let output = arche(shell, workspace, command.to_owned())
            .await
            .map_err(|error| error.to_string())?;
        // `arche check` always exits 0; validation errors are printed to
        // stdout. `arche structure check` still reports failure through its
        // exit status and prints `ok` on success.
        let passed = output.exit_code == Some(0)
            && (!check.empty_output
                || (output.stdout.trim().is_empty() && output.stderr.trim().is_empty()));
        if !passed {
            let message = if output.stderr.trim().is_empty() {
                output.stdout.trim().to_owned()
            } else {
                format!("{}\n{}", output.stdout.trim(), output.stderr.trim())
                    .trim()
                    .to_owned()
            };
            return Err(format!("arche {command} failed: {message}"));
        }
    }
    Ok(())
}
