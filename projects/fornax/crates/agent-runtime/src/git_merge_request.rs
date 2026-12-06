//! Agent tool for Git merge requests and anchored review threads.
//!
//! This is deliberately separate from the arche `merge_request` tool.

use async_trait::async_trait;
use serde_json::{Value, json};
use std::sync::Arc;
use uuid::Uuid;

use crate::tool::{parse_str, parse_uuid, pretty};
use crate::{FornaxClient, Tool, ToolContext, ToolError, ToolOutput, ToolSpec};

pub struct GitMergeRequestTool {
    client: Arc<FornaxClient>,
}

impl GitMergeRequestTool {
    pub fn new(client: Arc<FornaxClient>) -> Self {
        Self { client }
    }
}

#[async_trait]
impl Tool for GitMergeRequestTool {
    fn definition(&self) -> ToolSpec {
        ToolSpec {
            name: "git_merge_request".to_string(),
            description: "Create and review a Git merge request. Threads support \
                          general and file/line anchors; comments are stored in Fornax, \
                          not in Arche."
                .to_string(),
            input_schema: json!({
                "type": "object",
                "required": ["action"],
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["create", "get", "get_for_task", "list", "update_head", "check", "set_diff", "revisions", "threads", "comment", "reply", "resolve", "approve", "merge"]
                    },
                    "merge_request_id": { "type": "string", "format": "uuid" },
                    "thread_id": { "type": "string", "format": "uuid" },
                    "task_id": { "type": "string", "format": "uuid" },
                    "title": { "type": "string" },
                    "description": { "type": "string" },
                    "source_branch": { "type": "string" },
                    "target_branch": { "type": "string" },
                    "base_commit": { "type": "string" },
                    "head_commit": { "type": "string" },
                    "anchor": {
                        "type": "object",
                        "description": "general, or file_line with path/line/side/blob_sha",
                        "properties": {
                            "kind": { "type": "string", "enum": ["general", "file_line"] },
                            "path": { "type": "string" },
                            "line": { "type": "integer", "minimum": 1 },
                            "side": { "type": "string", "enum": ["base", "head"] },
                            "blob_sha": { "type": "string" }
                        }
                    },
                    "body": {
                        "type": "string",
                        "description": "comment or reply text; for set_diff it is the diff, the same as `patch`"
                    },
                    "patch": {
                        "type": "string",
                        "description": "set_diff only: the diff text (`body` is accepted as a fallback)"
                    },
                    "kind": { "type": "string" },
                    "command": { "type": "string" },
                    "exit_code": { "type": "integer" },
                    "summary": { "type": "string" },
                    "log": { "type": "string" },
                    "commit": { "type": "string" },
                    "merge_commit": { "type": "string" },
                    "blocking": { "type": "boolean" },
                    "resolution": { "type": "string" }
                }
            }),
        }
    }

    async fn call(&self, arguments: Value, context: &ToolContext) -> Result<ToolOutput, ToolError> {
        let action = parse_str(&arguments, "action")?;
        let result = match action {
            "create" => {
                let task_id = arguments
                    .get("task_id")
                    .and_then(Value::as_str)
                    .and_then(|id| id.parse::<Uuid>().ok())
                    .or_else(|| context.task_id.as_deref().and_then(|id| id.parse().ok()));
                self.client
                    .create_git_merge_request(json!({
                        "task_id": task_id,
                        "title": parse_str(&arguments, "title")?,
                        "description": arguments.get("description").and_then(Value::as_str).unwrap_or(""),
                        "source_branch": parse_str(&arguments, "source_branch")?,
                        "target_branch": parse_str(&arguments, "target_branch")?,
                        "base_commit": parse_str(&arguments, "base_commit")?,
                        "head_commit": parse_str(&arguments, "head_commit")?,
                    }))
                    .await
            }
            "get" => {
                self.client
                    .get_git_merge_request(parse_uuid(&arguments, "merge_request_id")?)
                    .await
            }
            "get_for_task" => {
                let task_id = context.task_id.as_deref().ok_or_else(|| {
                    ToolError::InvalidArguments("missing task context".to_string())
                })?;
                let task_id = Uuid::parse_str(task_id).map_err(|_| {
                    ToolError::InvalidArguments(format!("task context {task_id} is not a uuid"))
                })?;
                let request = self
                    .client
                    .list_git_merge_requests_for_task(task_id)
                    .await
                    .map_err(|error| ToolError::Failed(error.to_string()))?
                    .as_array()
                    .and_then(|requests| requests.first().cloned())
                    .ok_or_else(|| {
                        ToolError::Failed(format!("task {task_id} has no git merge request"))
                    })?;
                return Ok(pretty(&request)?.with_structured(request));
            }
            "list" => self.client.list_git_merge_requests().await,
            "update_head" => {
                self.client
                    .update_git_merge_request_head(
                        parse_uuid(&arguments, "merge_request_id")?,
                        json!({
                            "base_commit": parse_str(&arguments, "base_commit")?,
                            "head_commit": parse_str(&arguments, "head_commit")?,
                        }),
                    )
                    .await
            }
            "check" => self
                .client
                .create_git_merge_request_check(
                    parse_uuid(&arguments, "merge_request_id")?,
                    json!({
                        "kind": parse_str(&arguments, "kind")?,
                        "command": parse_str(&arguments, "command")?,
                        "exit_code": arguments.get("exit_code").and_then(Value::as_i64),
                        "summary": arguments.get("summary").and_then(Value::as_str).unwrap_or(""),
                        "log": arguments.get("log").and_then(Value::as_str).unwrap_or(""),
                        "commit": parse_str(&arguments, "commit")?,
                    }),
                )
                .await,
            "set_diff" => {
                self.client
                    .set_git_merge_request_diff(
                        parse_uuid(&arguments, "merge_request_id")?,
                        json!({
                            "base_commit": parse_str(&arguments, "base_commit")?,
                            "head_commit": parse_str(&arguments, "head_commit")?,
                            "patch": patch_text(&arguments)?,
                        }),
                    )
                    .await
            }
            "revisions" => {
                self.client
                    .git_merge_request_revisions(parse_uuid(&arguments, "merge_request_id")?)
                    .await
            }
            "threads" => {
                self.client
                    .list_git_review_threads(parse_uuid(&arguments, "merge_request_id")?)
                    .await
            }
            "comment" => {
                let anchor = arguments
                    .get("anchor")
                    .cloned()
                    .ok_or_else(|| ToolError::InvalidArguments("missing anchor".to_string()))?;
                self.client
                    .create_git_review_thread(
                        parse_uuid(&arguments, "merge_request_id")?,
                        json!({
                            "anchor": anchor,
                            "body": parse_str(&arguments, "body")?,
                            "blocking": arguments.get("blocking").and_then(Value::as_bool).unwrap_or(false),
                        }),
                    )
                    .await
            }
            "reply" => {
                self.client
                    .reply_git_review_thread(
                        parse_uuid(&arguments, "merge_request_id")?,
                        parse_uuid(&arguments, "thread_id")?,
                        json!({ "body": parse_str(&arguments, "body")? }),
                    )
                    .await
            }
            "resolve" => {
                self.client
                    .resolve_git_review_thread(
                        parse_uuid(&arguments, "merge_request_id")?,
                        parse_uuid(&arguments, "thread_id")?,
                        json!({ "resolution": parse_str(&arguments, "resolution")? }),
                    )
                    .await
            }
            "approve" => {
                self.client
                    .approve_git_merge_request(parse_uuid(&arguments, "merge_request_id")?)
                    .await
            }
            "merge" => {
                let body = match arguments.get("merge_commit").and_then(Value::as_str) {
                    Some(commit) if !commit.trim().is_empty() => {
                        json!({ "merge_commit": commit })
                    }
                    _ => json!({}),
                };
                self.client
                    .merge_git_merge_request(parse_uuid(&arguments, "merge_request_id")?, body)
                    .await
            }
            other => {
                return Err(ToolError::InvalidArguments(format!(
                    "unknown git_merge_request action: {other}"
                )));
            }
        };
        let value = result.map_err(|error| ToolError::Failed(error.to_string()))?;
        Ok(pretty(&value)?.with_structured(value))
    }
}

/// The diff text for `set_diff`.
///
/// `patch` is the documented argument; `body` stays accepted because shipped
/// skill text and model calls pass the diff there.
fn patch_text(arguments: &Value) -> Result<&str, ToolError> {
    arguments
        .get("patch")
        .and_then(Value::as_str)
        .or_else(|| arguments.get("body").and_then(Value::as_str))
        .ok_or_else(|| ToolError::InvalidArguments("missing patch".to_string()))
}
