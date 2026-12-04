//! Tools for arche merge requests.

use async_trait::async_trait;
use serde_json::{Value, json};
use std::sync::Arc;
use uuid::Uuid;

use crate::{FoundryClient, FoundryError, Tool, ToolContext, ToolError, ToolOutput, ToolSpec};

pub struct MergeRequestTool {
    client: Arc<FoundryClient>,
}

impl MergeRequestTool {
    pub fn new(client: Arc<FoundryClient>) -> Self {
        Self { client }
    }
}

#[async_trait]
impl Tool for MergeRequestTool {
    fn definition(&self) -> ToolSpec {
        ToolSpec {
            name: "merge_request".to_string(),
            description: "Create, read, merge or clean up an Arche merge request. create_for_task attaches the MR to the current task and reuses the existing MR on retry. get_for_task answers {\"merge_request\": null} when the task has none."
                .to_string(),
            input_schema: json!({
                "type": "object",
                "required": ["action"],
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["create_for_task", "get_for_task", "merge", "delete_branch"]
                    },
                    "task_id": { "type": "string", "format": "uuid" },
                    "merge_request_id": { "type": "string", "format": "uuid" },
                    "source_branch": { "type": "string" },
                    "target_branch": { "type": "string" },
                    "title": { "type": "string" },
                    "description": { "type": "string" },
                    "branch": { "type": "string" }
                }
            }),
        }
    }

    async fn call(&self, arguments: Value, context: &ToolContext) -> Result<ToolOutput, ToolError> {
        let action = arguments
            .get("action")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidArguments("missing action".to_string()))?;
        let result = match action {
            "create_for_task" => {
                let task_id = parse_uuid(&arguments, "task_id")?;
                let body = json!({
                    "title": required(&arguments, "title")?,
                    "description": arguments.get("description").and_then(Value::as_str).unwrap_or(""),
                    "source_branch": required(&arguments, "source_branch")?,
                    "target_branch": required(&arguments, "target_branch")?,
                });
                self.client
                    .create_merge_request_for_task(task_id, body)
                    .await
            }
            "get_for_task" => {
                let task_id = parse_uuid(&arguments, "task_id")?;
                match self.client.get_merge_request_for_task(task_id).await {
                    Ok(value) => Ok(value),
                    // "This task has no merge request" (the route answers 404) is an answer,
                    // not a failure: a caller that cannot tell the two apart has to guess
                    // whether a branch was ever submitted, and guessing it wrong is what
                    // made a re-entered summary stage resubmit the same commit for ever.
                    Err(FoundryError::Status { status: 404, .. }) => {
                        return pretty(json!({
                            "merge_request": Value::Null,
                            "status": Value::Null,
                        }));
                    }
                    Err(error) => Err(error),
                }
            }
            "merge" => {
                let merge_request_id = parse_uuid(&arguments, "merge_request_id")?;
                return match self.client.merge_merge_request(merge_request_id).await {
                    Ok(value) => pretty(value),
                    // "The merge has to be refreshed or resolved" is a different outcome
                    // from "the merge failed": the workflow sends `merge:conflict` for the
                    // first and `merge:failed` for the second. It is read from the status
                    // (`ServiceError::MergeConflict` answers 409), not from a word in the
                    // message - the messages are Chinese, so matching "conflict" in the
                    // text never fired and every comment/approval conflict landed in the
                    // stage that can only retry the same merge.
                    Err(FoundryError::Status { status, body }) => Ok(ToolOutput::error(
                        json!({
                            "ok": false,
                            "conflict": status == 409,
                            "status": status,
                            "error": body,
                        })
                        .to_string(),
                    )),
                    Err(error) => Err(ToolError::Failed(error.to_string())),
                };
            }
            "delete_branch" => {
                let _project = context.project_id.as_deref().ok_or_else(|| {
                    ToolError::Failed("merge_request requires a project".to_string())
                })?;
                let branch = required(&arguments, "branch")?;
                self.client.delete_arche_branch(branch).await
            }
            other => {
                return Err(ToolError::InvalidArguments(format!(
                    "unknown merge_request action: {other}"
                )));
            }
        };
        let value = result.map_err(|error| ToolError::Failed(error.to_string()))?;
        pretty(value)
    }
}

fn required<'a>(arguments: &'a Value, key: &str) -> Result<&'a str, ToolError> {
    arguments
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| ToolError::InvalidArguments(format!("missing {key}")))
}

fn parse_uuid(arguments: &Value, key: &str) -> Result<Uuid, ToolError> {
    required(arguments, key)?
        .parse()
        .map_err(|_| ToolError::InvalidArguments(format!("invalid {key}")))
}

fn pretty(value: Value) -> Result<ToolOutput, ToolError> {
    let content = serde_json::to_string_pretty(&value)
        .map_err(|error| ToolError::Failed(error.to_string()))?;
    Ok(ToolOutput::success(content))
}
