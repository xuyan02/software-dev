//! Deterministic merge-request creation for arche quality stages.

use crate::{AgentRunRequest, RunError, RunResult, ToolContext, ToolRegistry};
use serde_json::{Value, json};

pub async fn run(
    tools: &ToolRegistry,
    request: AgentRunRequest,
    source_prefix: &str,
    title_prefix: &str,
) -> Result<RunResult, RunError> {
    let context = ToolContext {
        run_id: request.task_id.clone(),
        agent_id: Some(request.agent_id.clone()),
        task_id: Some(request.task_id.clone()),
        project_id: request.project_id.clone(),
    };
    let task = tool_json(
        tools,
        &context,
        "task_get",
        json!({ "task_id": request.task_id }),
    )
    .await?;
    let stage = task
        .get("stage")
        .and_then(Value::as_str)
        .filter(|stage| !stage.is_empty())
        .ok_or_else(|| RunError::Graph("design MR task has no stage".to_owned()))?;
    let title = task
        .get("title")
        .and_then(Value::as_str)
        .filter(|title| !title.is_empty())
        .unwrap_or("Design");
    let project = tool_json(tools, &context, "project", json!({ "action": "get" })).await?;
    let target_branch = project
        .get("arche_branch")
        .and_then(Value::as_str)
        .filter(|branch| !branch.is_empty())
        .ok_or_else(|| RunError::Graph("project has no arche branch for design MR".to_owned()))?;
    let source_branch = format!("{source_prefix}/{}", request.task_id);
    let operation = format!("{stage}:created");
    let allowed = task
        .get("allowed_operations")
        .and_then(Value::as_array)
        .ok_or_else(|| RunError::Graph("design MR task has no allowed operations".to_owned()))?;
    if !allowed
        .iter()
        .filter_map(|operation| operation.get("name").and_then(Value::as_str))
        .any(|name| name == operation)
    {
        return Err(RunError::Graph(format!(
            "stage {stage} does not allow operation {operation}"
        )));
    }
    // The merge request is created only after the operation is known to be allowed: creating it
    // first left a merge request attached to the task on platforms where the stage does not
    // declare `created`, and the error path had no way to take it back.
    let merge_request = tool_json(
        tools,
        &context,
        "merge_request",
        json!({
            "action": "create_for_task",
            "task_id": request.task_id,
            "source_branch": source_branch,
            "target_branch": target_branch,
            "title": format!("{title_prefix}：{title}"),
            "description": "本轮设计已完成质量审查，等待审批合入。",
        }),
    )
    .await?;

    tool_json(
        tools,
        &context,
        "task_operation",
        json!({ "task_id": request.task_id, "operation": operation }),
    )
    .await?;

    Ok(RunResult {
        final_message: Some(
            json!({
                "merge_request": merge_request,
                "source_branch": source_branch,
                "target_branch": target_branch,
                "operation": operation,
            })
            .to_string(),
        ),
    })
}

async fn tool_json(
    tools: &ToolRegistry,
    context: &ToolContext,
    name: &str,
    arguments: Value,
) -> Result<Value, RunError> {
    let output = tools
        .call(name, arguments, context)
        .await
        .map_err(|error| RunError::Graph(format!("{name} failed: {error}")))?;
    if output.is_error {
        return Err(RunError::Graph(format!(
            "{name} failed: {}",
            output.content
        )));
    }
    serde_json::from_str(&output.content)
        .map_err(|error| RunError::Graph(format!("{name} returned invalid JSON: {error}")))
}
