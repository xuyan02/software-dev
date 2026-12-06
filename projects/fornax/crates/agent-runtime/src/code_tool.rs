//! The `code` tool: inspect source and manage review comments.
//!
//! Code is read through the control plane; reviewers never clone the
//! repository. Comments are independent of Git merge requests and are scoped
//! by branch, at a repository path and line: `revision` must be a branch name,
//! never a commit, so a comment stays reachable while the branch moves.

use async_trait::async_trait;
use serde_json::{Value, json};
use std::sync::Arc;
use uuid::Uuid;

use crate::tool::{parse_str, parse_uuid};
use crate::{FornaxClient, Tool, ToolContext, ToolError, ToolOutput, ToolSpec};

pub struct CodeTool {
    client: Arc<FornaxClient>,
}

impl CodeTool {
    pub fn new(client: Arc<FornaxClient>) -> Self {
        Self { client }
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
                    "revision": { "type": "string", "description": "Required for tree/read/files/scores/prune_scores/comments/comment. A commit, branch or tag for code reads; for comments and prune_scores it must be a branch name (comments are scoped by branch, and prune_scores prunes one branch's scores)." },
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
        let task_id = require_task_id(context)?;
        let action = parse_str(&arguments, "action")?;
        let result = match action {
            "tree" => {
                self.client
                    .code_tree(
                        task_id,
                        arguments.get("path").and_then(Value::as_str).unwrap_or(""),
                        Some(parse_str(&arguments, "revision")?),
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
                        parse_str(&arguments, "path")?,
                        Some(parse_str(&arguments, "revision")?),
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
                        parse_str(&arguments, "from")?,
                        parse_str(&arguments, "to")?,
                    )
                    .await
            }
            "comments" => {
                let revision = branch_revision(&arguments)?;
                self.client
                    .project_code_comments(
                        revision,
                        arguments.get("path").and_then(Value::as_str),
                        arguments.get("state").and_then(Value::as_str),
                        arguments.get("scope").and_then(Value::as_str),
                    )
                    .await
                    .map(|value| {
                        // The project endpoint has no page parameters, so a
                        // model that asks for `limit=25` used to get every
                        // comment on the branch: one full-review turn received
                        // 3.3 MB of comments and then could not fit its next
                        // prompt in the context window. Honour the advertised
                        // limit/offset here; without `limit` keep the old
                        // whole-list answer for callers that need all
                        // candidates.
                        match arguments.get("limit").and_then(Value::as_u64) {
                            Some(limit) => {
                                let offset = arguments
                                    .get("offset")
                                    .and_then(Value::as_u64)
                                    .unwrap_or(1)
                                    .max(1) as usize
                                    - 1;
                                let page = value
                                    .as_array()
                                    .map(|items| {
                                        items
                                            .iter()
                                            .skip(offset)
                                            .take(limit as usize)
                                            .cloned()
                                            .collect()
                                    })
                                    .unwrap_or_default();
                                Value::Array(page)
                            }
                            None => value,
                        }
                    })
            }
            "comment" => {
                self.client
                    .code_comment(
                        task_id,
                        parse_str(&arguments, "path")?,
                        required_u32(&arguments, "line")?,
                        parse_str(&arguments, "body")?,
                        branch_revision(&arguments)?,
                    )
                    .await
            }
            "reply" => {
                self.client
                    .code_reply(
                        task_id,
                        parse_uuid(&arguments, "comment_id")?,
                        parse_str(&arguments, "body")?,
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
                let level = required_u8(&arguments, "level")?;
                self.client
                    .code_files(task_id, level, Some(parse_str(&arguments, "revision")?))
                    .await
            }
            "scores" => {
                let level = required_u8(&arguments, "level")?;
                let files = arguments
                    .get("files")
                    .and_then(Value::as_array)
                    .ok_or_else(|| ToolError::InvalidArguments("missing files".to_string()))?
                    .iter()
                    .map(|file| {
                        let path = parse_str(file, "path")?;
                        let blob_sha = parse_str(file, "blob_sha")?;
                        Ok((path.to_string(), blob_sha.to_string()))
                    })
                    .collect::<Result<Vec<_>, ToolError>>()?;
                self.client
                    .award_code_scores(task_id, level, parse_str(&arguments, "revision")?, &files)
                    .await
            }
            "prune_scores" => {
                self.client
                    .prune_code_scores(task_id, parse_str(&arguments, "revision")?)
                    .await
            }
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

/// Comments are scoped by branch, never by commit: a commit revision would
/// make the comment disappear as soon as the branch moves.
fn branch_revision(arguments: &Value) -> Result<&str, ToolError> {
    let revision = parse_str(arguments, "revision")?;
    let full_sha = revision.len() == 40 && revision.bytes().all(|byte| byte.is_ascii_hexdigit());
    if revision.trim().is_empty() || full_sha {
        return Err(ToolError::InvalidArguments(
            "comments are scoped by branch; pass a branch name as revision".to_string(),
        ));
    }
    Ok(revision)
}

/// The task a `code` call applies to: `ToolContext::task_id`, as a UUID.
fn require_task_id(context: &ToolContext) -> Result<Uuid, ToolError> {
    context
        .task_id
        .as_deref()
        .and_then(|id| id.parse::<Uuid>().ok())
        .ok_or_else(|| ToolError::InvalidArguments("missing task context".to_string()))
}

/// Read one required integer argument as `u64`.
fn required_u64(arguments: &Value, key: &str) -> Result<u64, ToolError> {
    arguments
        .get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| ToolError::InvalidArguments(format!("missing {key}")))
}

/// Read one required integer argument as `u32` (line numbers, page limits).
fn required_u32(arguments: &Value, key: &str) -> Result<u32, ToolError> {
    u32::try_from(required_u64(arguments, key)?)
        .map_err(|_| ToolError::InvalidArguments(format!("{key} is too large")))
}

/// Read one required integer argument as `u8` (review levels are 1..=4).
fn required_u8(arguments: &Value, key: &str) -> Result<u8, ToolError> {
    u8::try_from(required_u64(arguments, key)?)
        .map_err(|_| ToolError::InvalidArguments(format!("{key} is too large")))
}
