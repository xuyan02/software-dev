//! Agent tool for Git merge requests and anchored review threads.
//!
//! This is deliberately separate from the arche `merge_request` tool.

use async_trait::async_trait;
use serde_json::{Value, json};
use std::sync::Arc;
use uuid::Uuid;

use crate::{FoundryClient, Tool, ToolContext, ToolError, ToolOutput, ToolSpec};

pub struct GitMergeRequestTool {
    client: Arc<FoundryClient>,
}

impl GitMergeRequestTool {
    pub fn new(client: Arc<FoundryClient>) -> Self {
        Self { client }
    }
}

#[async_trait]
impl Tool for GitMergeRequestTool {
    fn definition(&self) -> ToolSpec {
        ToolSpec {
            name: "git_merge_request".to_string(),
            description: "Create and review a Git merge request. Threads support \
                          general and file/line anchors; comments are stored in Foundry, \
                          not in Arche."
                .to_string(),
            input_schema: json!({
                "type": "object",
                "required": ["action"],
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["create", "get", "get_for_task", "list", "revisions", "diff", "update_head", "check", "set_diff", "threads", "comment", "reply", "resolve", "approve", "merge", "delete"]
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
                    "body": { "type": "string" },
                    "kind": { "type": "string" },
                    "command": { "type": "string" },
                    "exit_code": { "type": "integer" },
                    "summary": { "type": "string" },
                    "log": { "type": "string" },
                    "commit": { "type": "string" },
                    "merge_commit": { "type": "string" },
                    "blocking": { "type": "boolean" },
                    "resolution": { "type": "string" },
                    "from": {
                        "type": "string",
                        "description": "For diff: base, head, a revision number, or a commit/ref."
                    },
                    "to": {
                        "type": "string",
                        "description": "For diff: base, head, a revision number, or a commit/ref."
                    }
                }
            }),
        }
    }

    async fn call(&self, arguments: Value, context: &ToolContext) -> Result<ToolOutput, ToolError> {
        let action = required(&arguments, "action")?;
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
                        "title": required(&arguments, "title")?,
                        "description": arguments.get("description").and_then(Value::as_str).unwrap_or(""),
                        // Omitted branches make Foundry use the platform
                        // contract for code-optimization tasks.
                        "source_branch": arguments.get("source_branch").and_then(Value::as_str).unwrap_or(""),
                        "target_branch": arguments.get("target_branch").and_then(Value::as_str).unwrap_or(""),
                        // Omitted commits make Foundry create the source branch
                        // at the target branch head.
                        "base_commit": arguments.get("base_commit").and_then(Value::as_str).unwrap_or(""),
                        "head_commit": arguments.get("head_commit").and_then(Value::as_str).unwrap_or(""),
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
                let list = self
                    .client
                    .list_git_merge_requests()
                    .await
                    .map_err(|error| ToolError::Failed(error.to_string()))?;
                let request = list
                    .as_array()
                    .and_then(|requests| {
                        requests.iter().find(|request| {
                            request.get("task_id").and_then(Value::as_str) == Some(task_id)
                        })
                    })
                    .ok_or_else(|| {
                        ToolError::Failed(format!("task {task_id} has no git merge request"))
                    })?;
                return pretty(request.clone());
            }
            "list" => self.client.list_git_merge_requests().await,
            "revisions" => {
                let id = merge_request_id(&self.client, &arguments, context).await?;
                self.client.git_merge_request_revisions(id).await
            }
            "diff" => {
                let id = merge_request_id(&self.client, &arguments, context).await?;
                self.client
                    .git_merge_request_revision_diff(
                        id,
                        arguments.get("from").and_then(Value::as_str),
                        arguments.get("to").and_then(Value::as_str),
                    )
                    .await
            }
            "update_head" => {
                self.client
                    .update_git_merge_request_head(
                        parse_uuid(&arguments, "merge_request_id")?,
                        json!({
                            "base_commit": required(&arguments, "base_commit")?,
                            "head_commit": required(&arguments, "head_commit")?,
                        }),
                    )
                    .await
            }
            "check" => self
                .client
                .create_git_merge_request_check(
                    parse_uuid(&arguments, "merge_request_id")?,
                    json!({
                        "kind": required(&arguments, "kind")?,
                        "command": required(&arguments, "command")?,
                        "exit_code": arguments.get("exit_code").and_then(Value::as_i64),
                        "summary": arguments.get("summary").and_then(Value::as_str).unwrap_or(""),
                        "log": arguments.get("log").and_then(Value::as_str).unwrap_or(""),
                        "commit": required(&arguments, "commit")?,
                    }),
                )
                .await,
            "set_diff" => {
                self.client
                    .set_git_merge_request_diff(
                        parse_uuid(&arguments, "merge_request_id")?,
                        json!({
                            "base_commit": required(&arguments, "base_commit")?,
                            "head_commit": required(&arguments, "head_commit")?,
                            "patch": required(&arguments, "body")?,
                        }),
                    )
                    .await
            }
            "threads" => {
                self.client
                    .list_git_review_threads(parse_uuid(&arguments, "merge_request_id")?)
                    .await
            }
            "comment" => {
                // A merge-request comment defaults to a general conversation;
                // file_line anchors are optional.
                let anchor = arguments
                    .get("anchor")
                    .cloned()
                    .unwrap_or_else(|| json!({ "kind": "general" }));
                self.client
                    .create_git_review_thread(
                        parse_uuid(&arguments, "merge_request_id")?,
                        json!({
                            "anchor": anchor,
                            "body": required(&arguments, "body")?,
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
                        json!({ "body": required(&arguments, "body")? }),
                    )
                    .await
            }
            "resolve" => {
                self.client
                    .resolve_git_review_thread(
                        parse_uuid(&arguments, "merge_request_id")?,
                        parse_uuid(&arguments, "thread_id")?,
                        json!({ "resolution": required(&arguments, "resolution")? }),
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
            "delete" => {
                self.client
                    .delete_git_merge_request(parse_uuid(&arguments, "merge_request_id")?)
                    .await
            }
            other => {
                return Err(ToolError::InvalidArguments(format!(
                    "unknown git_merge_request action: {other}"
                )));
            }
        };
        let value = result.map_err(|error| ToolError::Failed(error.to_string()))?;
        pretty(value)
    }
}

async fn merge_request_id(
    client: &FoundryClient,
    arguments: &Value,
    context: &ToolContext,
) -> Result<Uuid, ToolError> {
    if let Some(id) = arguments
        .get("merge_request_id")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
    {
        return id
            .parse()
            .map_err(|_| ToolError::InvalidArguments("invalid merge_request_id".to_string()));
    }
    let task_id = context
        .task_id
        .as_deref()
        .ok_or_else(|| ToolError::InvalidArguments("missing task context".to_string()))?;
    let list = client
        .list_git_merge_requests()
        .await
        .map_err(|error| ToolError::Failed(error.to_string()))?;
    list.as_array()
        .and_then(|requests| {
            requests
                .iter()
                .find(|request| request.get("task_id").and_then(Value::as_str) == Some(task_id))
        })
        .and_then(|request| request.get("id").and_then(Value::as_str))
        .and_then(|id| id.parse().ok())
        .ok_or_else(|| ToolError::Failed(format!("task {task_id} has no git merge request")))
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
