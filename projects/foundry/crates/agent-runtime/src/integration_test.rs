//! Deterministic finalization of the integration-test workflow.

use crate::{AgentRunRequest, RunError, RunResult, ToolContext, ToolRegistry};
use serde_json::{Value, json};

pub async fn run_finalize(
    tools: &ToolRegistry,
    request: AgentRunRequest,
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
    let (level, failed) = product_level(&task);
    let quality = tool_json(
        tools,
        &context,
        "project",
        json!({
            "action": "quality_set",
            "stage": "product",
            "level": level,
            "source": "integration_test",
            "evidence": if failed.is_empty() {
                "integration tests L2-L5 passed".to_string()
            } else {
                format!("integration tests failed: {}", failed.join(", "))
            },
            "allow_decrease": true,
        }),
    )
    .await?;
    let bug_issue = if failed.is_empty() {
        None
    } else {
        Some(
            tool_json(
                tools,
                &context,
                "issue_create",
                json!({
                    "kind": "bug",
                    "title": "集成测试失败",
                    "description": format!(
                        "集成测试未通过（{}），请根据测试报告修复后重新测试。",
                        failed.join("、")
                    ),
                    "pool": "tests",
                }),
            )
            .await?,
        )
    };
    let operation = "finalize:done";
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
                "level": level,
                "quality": quality,
                "failed": failed,
                "bug_issue": bug_issue,
                "operation": operation,
            })
            .to_string(),
        ),
    })
}

/// Product quality follows the first failed test. Later tests still run to
/// collect bugs, but cannot raise the level above the failure point.
pub fn product_level(task: &Value) -> (u8, Vec<String>) {
    let mut level = 0u8;
    let mut prefix_clean = true;
    let mut failed = Vec::new();
    for index in 2..=5u8 {
        let stage = format!("test_l{index}");
        let operation = find_operation(task, &format!("{stage}:"));
        let passed = operation
            .as_deref()
            .is_some_and(|operation| operation.ends_with(":passed"));
        if passed {
            if prefix_clean {
                level = index - 1;
            }
        } else {
            prefix_clean = false;
            failed.push(stage);
        }
    }
    (level, failed)
}

fn find_operation(task: &Value, prefix: &str) -> Option<String> {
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

fn find_string(value: &Value, prefix: &str) -> Option<String> {
    match value {
        Value::String(text) if text.starts_with(prefix) => Some(text.clone()),
        Value::Array(items) => items.iter().find_map(|item| find_string(item, prefix)),
        Value::Object(map) => map.values().find_map(|item| find_string(item, prefix)),
        _ => None,
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn task(operations: &[&str]) -> Value {
        json!({
            "operations": operations
                .iter()
                .map(|operation| json!({ "payload": { "operation": operation } }))
                .collect::<Vec<_>>(),
        })
    }

    #[test]
    fn product_level_uses_the_first_failure() {
        assert_eq!(
            product_level(&task(&[
                "test_l2:passed",
                "test_l3:passed",
                "test_l4:passed",
                "test_l5:passed"
            ])),
            (4, vec![])
        );
        assert_eq!(
            product_level(&task(&[
                "test_l2:passed",
                "test_l3:failed",
                "test_l4:passed",
                "test_l5:passed"
            ])),
            (1, vec!["test_l3".to_string()])
        );
        assert_eq!(
            product_level(&task(&[
                "test_l2:failed",
                "test_l3:passed",
                "test_l4:passed",
                "test_l5:passed"
            ])),
            (0, vec!["test_l2".to_string()])
        );
    }
}
