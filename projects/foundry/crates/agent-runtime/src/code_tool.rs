//! The `code` tool: inspect source and manage task-scoped review comments.
//!
//! Code is read through the control plane; reviewers never clone the
//! repository. Comments are independent of Git merge requests and live on the
//! task, at a repository path and line.

use async_trait::async_trait;
use serde_json::{Value, json};
use std::sync::Arc;
use uuid::Uuid;

use crate::{FoundryClient, Tool, ToolContext, ToolError, ToolOutput, ToolSpec};

pub struct CodeTool {
    client: Arc<FoundryClient>,
}

impl CodeTool {
    pub fn new(client: Arc<FoundryClient>) -> Self {
        Self { client }
    }

    async fn task_id(&self, context: &ToolContext) -> Result<Uuid, ToolError> {
        context
            .task_id
            .as_deref()
            .and_then(|id| id.parse::<Uuid>().ok())
            .ok_or_else(|| ToolError::InvalidArguments("missing task context".to_string()))
    }
}

#[async_trait]
impl Tool for CodeTool {
    fn definition(&self) -> ToolSpec {
        ToolSpec {
            name: "code".to_string(),
            description: "Inspect the project's source code without cloning it and manage code \
                          review comments. Read-only for code. Reviewers open comments; \
                          developers resolve them; the author closes them."
                .to_string(),
            input_schema: json!({
                "type": "object",
                "required": ["action"],
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["tree", "read", "diff", "comments", "comment", "reply", "resolve", "close", "reopen", "files", "scores", "prune_scores"]
                    },
                    "path": { "type": "string" },
                    "revision": { "type": "string" },
                    "branch": { "type": "string", "description": "Branch to view or anchor comments on; defaults to the task's MR branch or the project's main branch." },
                    "recursive": { "type": "boolean" },
                    "from": { "type": "string" },
                    "to": { "type": "string" },
                    "offset": { "type": "integer", "minimum": 1 },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 2000 },
                    "line": { "type": "integer", "minimum": 1 },
                    "body": { "type": "string" },
                    "state": { "type": "string", "enum": ["open", "resolved", "closed"] },
                    "scope": { "type": "string", "enum": ["all", "mine", "related"] },
                    "comment_id": { "type": "string", "format": "uuid" },
                    "level": { "type": "integer", "minimum": 1, "maximum": 4 },
                    "files": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "required": ["path", "blob_sha"],
                            "properties": {
                                "path": { "type": "string" },
                                "blob_sha": { "type": "string" }
                            }
                        }
                    }
                }
            }),
        }
    }

    async fn call(&self, arguments: Value, context: &ToolContext) -> Result<ToolOutput, ToolError> {
        let task_id = self.task_id(context).await?;
        let action = required(&arguments, "action")?;
        let result = match action {
            "tree" => {
                self.client
                    .code_tree(
                        task_id,
                        arguments.get("path").and_then(Value::as_str).unwrap_or(""),
                        arguments.get("revision").and_then(Value::as_str),
                        arguments
                            .get("recursive")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                    )
                    .await
            }
            "read" => {
                self.client
                    .code_file(
                        task_id,
                        required(&arguments, "path")?,
                        arguments.get("revision").and_then(Value::as_str),
                        arguments
                            .get("offset")
                            .and_then(Value::as_u64)
                            .map(|value| value as u32),
                        arguments
                            .get("limit")
                            .and_then(Value::as_u64)
                            .map(|value| value as u32),
                    )
                    .await
            }
            "diff" => {
                self.client
                    .code_diff(
                        task_id,
                        arguments.get("from").and_then(Value::as_str),
                        arguments.get("to").and_then(Value::as_str),
                    )
                    .await
            }
            "comments" => {
                // With a branch, comments belong to that branch across the
                // project. Without one, they belong to the current task.
                if let Some(branch) = arguments
                    .get("branch")
                    .and_then(Value::as_str)
                    .filter(|branch| !branch.is_empty())
                {
                    self.client
                        .project_code_comments(
                            branch,
                            arguments.get("state").and_then(Value::as_str),
                        )
                        .await
                } else {
                    self.client
                        .code_comments(
                            task_id,
                            arguments.get("path").and_then(Value::as_str),
                            None,
                            arguments.get("state").and_then(Value::as_str),
                            arguments.get("scope").and_then(Value::as_str),
                        )
                        .await
                }
            }
            "comment" => {
                self.client
                    .code_comment(
                        task_id,
                        required(&arguments, "path")?,
                        arguments
                            .get("line")
                            .and_then(Value::as_u64)
                            .ok_or_else(|| {
                                ToolError::InvalidArguments("missing line".to_string())
                            })? as u32,
                        required(&arguments, "body")?,
                        arguments.get("revision").and_then(Value::as_str),
                        arguments.get("branch").and_then(Value::as_str),
                    )
                    .await
            }
            "reply" => {
                self.client
                    .code_reply(
                        task_id,
                        parse_uuid(&arguments, "comment_id")?,
                        required(&arguments, "body")?,
                    )
                    .await
            }
            "resolve" => {
                self.client
                    .code_resolve(task_id, parse_uuid(&arguments, "comment_id")?)
                    .await
            }
            "close" => {
                self.client
                    .code_close(task_id, parse_uuid(&arguments, "comment_id")?)
                    .await
            }
            "reopen" => {
                self.client
                    .code_reopen(task_id, parse_uuid(&arguments, "comment_id")?)
                    .await
            }
            "files" => {
                let level = arguments
                    .get("level")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| ToolError::InvalidArguments("missing level".to_string()))?
                    as u8;
                self.client
                    .code_files(
                        task_id,
                        level,
                        arguments.get("revision").and_then(Value::as_str),
                    )
                    .await
            }
            "scores" => {
                let level = arguments
                    .get("level")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| ToolError::InvalidArguments("missing level".to_string()))?
                    as u8;
                let files = arguments
                    .get("files")
                    .and_then(Value::as_array)
                    .ok_or_else(|| ToolError::InvalidArguments("missing files".to_string()))?
                    .iter()
                    .map(|file| {
                        let path = file.get("path").and_then(Value::as_str).ok_or_else(|| {
                            ToolError::InvalidArguments("missing path".to_string())
                        })?;
                        let blob_sha =
                            file.get("blob_sha")
                                .and_then(Value::as_str)
                                .ok_or_else(|| {
                                    ToolError::InvalidArguments("missing blob_sha".to_string())
                                })?;
                        Ok((path.to_string(), blob_sha.to_string()))
                    })
                    .collect::<Result<Vec<_>, ToolError>>()?;
                self.client.award_code_scores(task_id, level, &files).await
            }
            "prune_scores" => self.client.prune_code_scores(task_id).await,
            other => {
                return Err(ToolError::InvalidArguments(format!(
                    "unknown code action {other}"
                )));
            }
        };
        result
            .map(|value| ToolOutput::success(value.to_string()).with_structured(value))
            .map_err(|error| ToolError::Failed(error.to_string()))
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
