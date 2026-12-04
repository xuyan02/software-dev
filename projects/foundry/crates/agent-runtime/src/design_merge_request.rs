//! Deterministic merge-request creation for the graded quality stages.
//!
//! Every stage that pushes a design branch and asks for it to be merged uses this one body: the
//! branch prefix and the title prefix come from the stage's [`StageSpec`], the description from the
//! caller. The five stage-specific modules are thin wrappers, because a line-for-line copy of this
//! body is how the interaction and requirements stages ended up creating the merge request before
//! checking that the stage allows `{stage}:created`.

use crate::quality_stage::StageSpec;
use crate::tool_shell;
use crate::{AgentRunRequest, RunError, RunResult, ToolContext, ToolRegistry};
use serde_json::{Value, json};

pub async fn run(
    tools: &ToolRegistry,
    request: AgentRunRequest,
    spec: &StageSpec,
    description: &str,
) -> Result<RunResult, RunError> {
    let context = ToolContext {
        run_id: request.task_id.clone(),
        agent_id: Some(request.agent_id.clone()),
        task_id: Some(request.task_id.clone()),
        project_id: request.project_id.clone(),
    };
    let stage_name = spec.quality_stage;
    let task = tool_shell::tool_json(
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
        .ok_or_else(|| RunError::Graph(format!("{stage_name} MR task has no stage")))?;
    let title = task
        .get("title")
        .and_then(Value::as_str)
        .filter(|title| !title.is_empty())
        .unwrap_or(spec.label);
    let project =
        tool_shell::tool_json(tools, &context, "project", json!({ "action": "get" })).await?;
    let target_branch = project
        .get("arche_branch")
        .and_then(Value::as_str)
        .filter(|branch| !branch.is_empty())
        .ok_or_else(|| {
            RunError::Graph(format!("project has no arche branch for {stage_name} MR"))
        })?;
    let source_branch = format!("{}{}", spec.branch_prefix, request.task_id);
    let operation = format!("{stage}:created");
    let allowed = task
        .get("allowed_operations")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            RunError::Graph(format!("{stage_name} MR task has no allowed operations"))
        })?;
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
    let merge_request = tool_shell::tool_json(
        tools,
        &context,
        "merge_request",
        json!({
            "action": "create_for_task",
            "task_id": request.task_id,
            "source_branch": source_branch,
            "target_branch": target_branch,
            "title": format!("{}：{title}", spec.title_prefix),
            "description": description,
        }),
    )
    .await?;

    tool_shell::tool_json(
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
