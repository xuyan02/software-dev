//! The `code` tool: inspect source without cloning and manage review comments.
//!
//! The tool is read-only for code. Reviewers use it instead of a shell checkout
//! so their capsules never spend disk on a clone. Comments are tasks-scoped
//! threads stored in Foundry: reviewers open them, developers resolve them, and
//! the original reviewer closes them.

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
}

#[async_trait]
impl Tool for CodeTool {
    fn definition(&self) -> ToolSpec {
        ToolSpec {
            name: "code".to_string(),
            description: "Inspect the project's source code without cloning it, and manage \
                          code review comments. Read-only: never modifies code. Reviewers \
                          open comments; developers resolve them; the author closes them."
                .to_string(),
            input_schema: json!({
                "type": "object",
                "required": ["action"],
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["tree", "read", "diff", "comments", "comment", "reply", "resolve", "close", "reopen"]
                    },
                    "path": {
                        "type": "string",
                        "description": "Repository-relative path, e.g. src/main.rs"
                    },
                    "ref": {
                        "type": "string",
                        "description": "Optional branch/tag/commit. Defaults to the task's merge request head, else the project branch."
                    },
                    "from": {
                        "type": "string",
                        "description": "For diff: base, head, a revision number, or a commit/ref."
                    },
                    "to": {
                        "type": "string",
                        "description": "For diff: base, head, a revision number, or a commit/ref."
                    },
                    "offset": { "type": "integer", "minimum": 1 },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 2000 },
                    "line": { "type": "integer", "minimum": 1 },
                    "body": { "type": "string" },
                    "state": {
                        "type": "string",
                        "enum": ["open", "resolved", "closed"]
                    },
                    "scope": {
                        "type": "string",
                        "enum": ["all", "mine", "related"],
                        "description": "all (default), mine = comments you wrote, related = comments you wrote, replied to, resolved or closed."
                    },
                    "comment_id": { "type": "string", "format": "uuid" },
                    "include_comments": {
                        "type": "boolean",
                        "description": "For read: embed the file's review comments after their lines (default true)."
                    }
                }
            }),
        }
    }

    async fn call(&self, arguments: Value, context: &ToolContext) -> Result<ToolOutput, ToolError> {
        let task_id = context
            .task_id
            .as_deref()
            .and_then(|id| id.parse::<Uuid>().ok())
            .ok_or_else(|| ToolError::InvalidArguments("missing task context".to_string()))?;
        let action = required(&arguments, "action")?;
        let result = match action {
            "tree" => {
                let path = arguments.get("path").and_then(Value::as_str).unwrap_or("");
                self.client
                    .code_tree(task_id, path, reference(&arguments))
                    .await
            }
            "read" => {
                let path = required(&arguments, "path")?;
                let file = self
                    .client
                    .code_file(
                        task_id,
                        path,
                        reference(&arguments),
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
                    .map_err(|error| ToolError::Failed(error.to_string()))?;
                let include_comments = arguments
                    .get("include_comments")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let comments = if include_comments {
                    self.client
                        .code_comments(task_id, Some(path), None, Some("all"))
                        .await
                        .ok()
                        .and_then(|value| value.as_array().cloned())
                        .unwrap_or_default()
                } else {
                    Vec::new()
                };
                return Ok(ToolOutput::success(render_code(&file, &comments)));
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
                self.client
                    .code_comments(
                        task_id,
                        arguments.get("path").and_then(Value::as_str),
                        arguments.get("state").and_then(Value::as_str),
                        arguments.get("scope").and_then(Value::as_str),
                    )
                    .await
            }
            "comment" => {
                let line = arguments
                    .get("line")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| ToolError::InvalidArguments("missing line".to_string()))?
                    as u32;
                self.client
                    .code_comment(
                        task_id,
                        required(&arguments, "path")?,
                        line,
                        required(&arguments, "body")?,
                        reference(&arguments),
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
            other => {
                return Err(ToolError::InvalidArguments(format!(
                    "unknown action {other}"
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

fn reference(arguments: &Value) -> Option<&str> {
    arguments
        .get("ref")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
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

/// Render a file with its review comments after the lines they are anchored to,
/// so an agent can read code and discussion as one document.
fn render_code(file: &Value, comments: &[Value]) -> String {
    let path = file.get("path").and_then(Value::as_str).unwrap_or("");
    let commit = file.get("commit").and_then(Value::as_str).unwrap_or("");
    let short = commit.get(..12).unwrap_or(commit);
    let start = file.get("start_line").and_then(Value::as_u64).unwrap_or(1);
    let end = file
        .get("end_line")
        .and_then(Value::as_u64)
        .unwrap_or(start);
    let total = file
        .get("total_lines")
        .and_then(Value::as_u64)
        .unwrap_or(end);
    let truncated = file
        .get("truncated")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut by_line: std::collections::HashMap<u64, Vec<&Value>> = std::collections::HashMap::new();
    let mut outside = Vec::new();
    for comment in comments {
        let line = comment.get("line").and_then(Value::as_u64).unwrap_or(0);
        if line >= start && line <= end {
            by_line.entry(line).or_default().push(comment);
        } else {
            outside.push(comment);
        }
    }
    let mut out = format!("{path} @ {short} (lines {start}-{end} of {total})");
    if truncated {
        out.push_str(" [truncated]");
    }
    if let Some(lines) = file.get("lines").and_then(Value::as_array) {
        for line in lines {
            let number = line.get("number").and_then(Value::as_u64).unwrap_or(0);
            let text = line.get("text").and_then(Value::as_str).unwrap_or("");
            out.push_str(&format!("\n{number:>5} | {text}"));
            if let Some(comments) = by_line.get(&number) {
                for comment in comments {
                    out.push_str(&render_comment(comment, "      "));
                }
            }
        }
    }
    if !outside.is_empty() {
        out.push_str("\n\nComments outside the displayed lines:");
        for comment in outside {
            out.push_str(&render_comment(comment, "  "));
        }
    }
    out
}

fn render_comment(comment: &Value, indent: &str) -> String {
    let id = comment.get("id").and_then(Value::as_str).unwrap_or("");
    let state = comment
        .get("state")
        .and_then(Value::as_str)
        .unwrap_or("open");
    let state = if comment
        .get("outdated")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        format!("{state} outdated")
    } else {
        state.to_string()
    };
    let body = comment.get("body").and_then(Value::as_str).unwrap_or("");
    let author = value_text(&comment["author"], "handle");
    let created = comment
        .get("created_at")
        .and_then(Value::as_str)
        .unwrap_or("");
    let mut out = format!(
        "\n{indent}[{state}] {id} {author} ({created}): {}",
        indent_text(body, indent)
    );
    if let Some(replies) = comment.get("replies").and_then(Value::as_array) {
        for reply in replies {
            let who = value_text(&reply["author"], "handle");
            let when = reply
                .get("created_at")
                .and_then(Value::as_str)
                .unwrap_or("");
            let text = reply.get("body").and_then(Value::as_str).unwrap_or("");
            out.push_str(&format!(
                "\n{indent}  ↳ {who} ({when}): {}",
                indent_text(text, indent)
            ));
        }
    }
    out
}

fn value_text(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .or_else(|| value.get("display_name").and_then(Value::as_str))
        .unwrap_or("unknown")
        .to_string()
}

fn indent_text(text: &str, indent: &str) -> String {
    text.replace('\n', &format!("\n{indent}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn file() -> Value {
        json!({
            "commit": "abcdef1234567890",
            "path": "src/main.rs",
            "start_line": 1,
            "end_line": 3,
            "total_lines": 3,
            "truncated": false,
            "lines": [
                {"number": 1, "text": "use std;"},
                {"number": 2, "text": "fn main() {"},
                {"number": 3, "text": "}"}
            ]
        })
    }

    #[test]
    fn embeds_comments_and_replies_after_their_line() {
        let comments = vec![json!({
            "id": "c1",
            "line": 2,
            "state": "open",
            "body": "please explain",
            "author": {"handle": "reviewer"},
            "created_at": "2026-01-01T00:00:00Z",
            "replies": [{
                "author": {"handle": "developer"},
                "body": "fixed",
                "created_at": "2026-01-02T00:00:00Z"
            }]
        })];
        let text = render_code(&file(), &comments);
        let line = text.find("    2 | fn main() {").expect("code line");
        let comment = text.find("[open] c1 reviewer").expect("comment");
        assert!(comment > line, "{text}");
        assert!(text.contains("↳ developer"), "{text}");
        assert!(text.contains("fixed"), "{text}");
    }

    #[test]
    fn lists_comments_outside_the_requested_range() {
        let comments = vec![json!({
            "id": "c2",
            "line": 99,
            "state": "resolved",
            "body": "late",
            "author": {"handle": "reviewer"},
            "created_at": "2026-01-01T00:00:00Z",
            "replies": []
        })];
        let text = render_code(&file(), &comments);
        assert!(
            text.contains("Comments outside the displayed lines"),
            "{text}"
        );
        assert!(text.contains("[resolved] c2"), "{text}");
    }
}
