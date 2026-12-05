//! Finalizing one quality round: replay the review decisions, raise the level, open the
//! downstream issues, complete the stage.

use super::StageSpec;
use super::nodes::find_operation;
use super::spec::review_stage;
use crate::quality_gate::QualityGate;
use crate::{AgentRunRequest, RunError, RunResult};
use graph_agent::ToolRegistry;
use serde_json::Value;
use serde_json::json;
use std::sync::Arc;

/// Deterministically finalize one quality round.
///
/// - replay the four review decisions;
/// - raise the project stage level to the clean-prefix candidate;
/// - create one downstream work Issue;
/// - create one comment-handling Issue when reviewers wrote comments;
/// - complete the `finalize` stage.
pub async fn run_finalize(
    spec: &StageSpec,
    tools: Arc<ToolRegistry>,
    request: AgentRunRequest,
) -> Result<RunResult, RunError> {
    let context = graph_agent::ToolContext {
        run_id: request.task_id.clone(),
        agent_id: Some(request.agent_id.clone()),
        task_id: Some(request.task_id.clone()),
        project_id: request.project_id.clone(),
    };
    match run_finalize_steps(spec, Arc::clone(&tools), request, context.clone()).await {
        Ok(result) => Ok(result),
        Err(error) => {
            // `finalize` declares only `done`, so a failed step would leave the
            // task parked in the stage forever. Report the failure on the task
            // and use the platform-level `failed` operation so it becomes
            // visible and retryable.
            let RunError::Graph(reason) = &error;
            let _ = crate::tool_shell::tool_json(
                &tools,
                &context,
                "task_comment",
                json!({
                    "task_id": context.task_id.clone().unwrap_or_default(),
                    "body": format!("finalize 失败：{reason}"),
                }),
            )
            .await;
            let _ = crate::tool_shell::tool_json(
                &tools,
                &context,
                "task_operation",
                json!({
                    "task_id": context.task_id.clone().unwrap_or_default(),
                    "operation": "failed",
                }),
            )
            .await;
            Err(error)
        }
    }
}

async fn run_finalize_steps(
    spec: &StageSpec,
    tools: Arc<ToolRegistry>,
    request: AgentRunRequest,
    context: graph_agent::ToolContext,
) -> Result<RunResult, RunError> {
    let task = crate::tool_shell::tool_json(
        &tools,
        &context,
        "task_get",
        json!({ "task_id": request.task_id }),
    )
    .await?;
    let current = crate::tool_shell::tool_json(
        &tools,
        &context,
        "project",
        json!({ "action": "quality_get" }),
    )
    .await?;
    let current = current
        .get("quality")
        .and_then(|quality| quality.get(spec.quality_stage))
        .and_then(Value::as_u64)
        .ok_or_else(|| {
            RunError::Graph(format!(
                "project quality has no {} level",
                spec.quality_stage
            ))
        })? as u8;
    let mut gate = QualityGate::new(current);
    let mut has_comments = false;
    for level in 1..=4u8 {
        let operation = find_operation(&task, &format!("{}:", review_stage(level)));
        let reviewed = operation
            .as_deref()
            .is_some_and(|operation| operation.ends_with("_with_comments"));
        has_comments |= reviewed;
        gate.review(level, reviewed);
    }
    let candidate = gate.candidate_level();
    let quality = crate::tool_shell::tool_json(
        &tools,
        &context,
        "project",
        json!({
            "action": "quality_set",
            "stage": spec.quality_stage,
            "level": candidate,
            "source": format!("{}_finalize", spec.quality_stage),
            "evidence": format!("clean prefix reached L{}", candidate + 1),
        }),
    )
    .await?;
    let downstream = match spec.next_pool {
        Some(pool) => Some(
            crate::tool_shell::tool_json(
                &tools,
                &context,
                "issue_create",
                json!({
                    "kind": "task_request",
                    "title": spec.next_label,
                    "description": spec.next_description,
                    "pool": pool,
                }),
            )
            .await?,
        ),
        None => None,
    };
    let comment_issue = if has_comments {
        Some(
            crate::tool_shell::tool_json(
                &tools,
                &context,
                "issue_create",
                json!({
                    "kind": "task_request",
                    "title": "处理审查评论",
                    // The branch is part of the issue, not just of its prose: the child
                    // `code_develop` task derives its working branch from **its own** task id
                    // (`prepare_arche`: `branch_prefix` + task id) unless the issue names one,
                    // so an issue without this line sent the follow-up work to an empty
                    // branch - the comments it was created for were never read, and the
                    // resulting merge request merged nothing. `code_branch=<branch>` is the
                    // same key the child workflow already accepts, and the dispatcher
                    // forwards it (`deterministic::issue_code_branch`).
                    "description": format!(
                        "本轮{}存在审查评论，请处理任务 {} 分支上的 open 评论。\ncode_branch={}{}\n",
                        spec.label, request.task_id, spec.branch_prefix, request.task_id
                    ),
                    "pool": spec.pool,
                }),
            )
            .await?,
        )
    } else {
        None
    };
    let operation = "finalize:done";
    crate::tool_shell::tool_json(
        &tools,
        &context,
        "task_operation",
        json!({ "task_id": request.task_id, "operation": operation }),
    )
    .await?;
    Ok(RunResult {
        final_message: Some(
            json!({
                "candidate_level": candidate,
                "quality": quality,
                "downstream_issue": downstream,
                "comment_issue": comment_issue,
                "operation": operation,
            })
            .to_string(),
        ),
    })
}
