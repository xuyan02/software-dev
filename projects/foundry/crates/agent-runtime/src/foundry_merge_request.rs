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
            description: "Create, read, merge or clean up an Arche merge request. create_for_task attaches the MR to the current task and reuses the existing MR on retry. get_for_task answers {\"merge_request\": null} when the task has none. Both fall back to the task the agent is running when task_id is omitted."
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
                let task_id = action_task_id(&arguments, context)?;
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
                let task_id = action_task_id(&arguments, context)?;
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

/// The task a `create_for_task`/`get_for_task` call applies to.
///
/// The tool's description calls it "the current task", and the skills that use
/// these actions (`skills/design-consistency.md`) pass only the action and the
/// branches, so `task_id` is optional in the schema: when the call omits it the
/// id comes from the task the agent is running (`ToolContext::task_id`). An
/// explicit `task_id` still wins, so a task that acts on another task can say
/// so; only when neither is present is the call invalid, and the error says
/// which of the two was missing rather than a bare "missing task_id".
fn action_task_id(arguments: &Value, context: &ToolContext) -> Result<Uuid, ToolError> {
    let raw = match arguments.get("task_id") {
        Some(value) => value
            .as_str()
            .ok_or_else(|| ToolError::InvalidArguments("task_id must be a string".to_string()))?,
        None => context.task_id.as_deref().ok_or_else(|| {
            ToolError::InvalidArguments(
                "missing task_id: pass task_id, or call merge_request from a task".to_string(),
            )
        })?,
    };
    raw.parse()
        .map_err(|_| ToolError::InvalidArguments(format!("invalid task_id: {raw}")))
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

#[cfg(test)]
mod tests {
    //! The `merge_request` tool is registered for every role, and the skills call
    //! `get_for_task` / `create_for_task` with only the action and the branches.
    //! These tests run the call path against a one-request HTTP stub, so a
    //! required-but-never-passed `task_id` (or a wrong route) fails here instead
    //! of at the model's first call.
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    /// One request: read it, answer `status`/`body`, and hand the raw request
    /// back so a test can assert the method and path the tool used.
    async fn one_request_stub(
        status: &'static str,
        body: &'static str,
    ) -> (String, tokio::task::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind the stub listener");
        let address = listener.local_addr().expect("stub address");
        let handle = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept the request");
            let request = read_request(&mut socket).await;
            let response = format!(
                "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            socket
                .write_all(response.as_bytes())
                .await
                .expect("write the stub response");
            let _ = socket.shutdown().await;
            request
        });
        (format!("http://{address}"), handle)
    }

    /// Reads one HTTP request: the headers, then as many body bytes as
    /// `content-length` announces.
    async fn read_request(socket: &mut TcpStream) -> String {
        let mut data = Vec::new();
        let mut buffer = [0u8; 4096];
        loop {
            let read = socket.read(&mut buffer).await.expect("read the request");
            if read == 0 {
                break;
            }
            data.extend_from_slice(&buffer[..read]);
            let text = String::from_utf8_lossy(&data).to_string();
            let Some(headers_end) = text.find("\r\n\r\n") else {
                continue;
            };
            let content_length = text[..headers_end]
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().ok())?
                })
                .unwrap_or(0);
            if data.len() >= headers_end + 4 + content_length {
                break;
            }
        }
        String::from_utf8_lossy(&data).to_string()
    }

    fn tool(base_url: &str) -> MergeRequestTool {
        MergeRequestTool::new(Arc::new(FoundryClient::new(
            base_url,
            "test-token",
            "project-1",
        )))
    }

    fn context(task_id: Option<Uuid>) -> ToolContext {
        ToolContext {
            run_id: "run-1".to_string(),
            agent_id: Some("agent-1".to_string()),
            task_id: task_id.map(|id| id.to_string()),
            project_id: Some("project-1".to_string()),
        }
    }

    /// The call the skill writes: `get_for_task` with no `task_id`. It has to
    /// read the task the agent is running, not answer "missing task_id".
    #[tokio::test]
    async fn get_for_task_falls_back_to_the_task_the_agent_is_running() {
        let task_id = Uuid::now_v7();
        let (base_url, stub) = one_request_stub("200 OK", r#"{"merge_request": null}"#).await;

        let output = tool(&base_url)
            .call(json!({ "action": "get_for_task" }), &context(Some(task_id)))
            .await
            .expect("get_for_task answers");

        assert!(!output.is_error);
        assert!(
            output.content.contains("merge_request"),
            "{}",
            output.content
        );
        let request = stub.await.expect("stub task");
        assert!(
            request.starts_with(&format!("GET /api/v1/tasks/{task_id}/merge-request ")),
            "{request}"
        );
    }

    /// An explicit `task_id` still wins over the context: a task that acts on
    /// another task keeps working.
    #[tokio::test]
    async fn an_explicit_task_id_wins_over_the_context_task() {
        let context_task = Uuid::now_v7();
        let requested_task = Uuid::now_v7();
        let (base_url, stub) = one_request_stub("200 OK", r#"{"merge_request": null}"#).await;

        let output = tool(&base_url)
            .call(
                json!({ "action": "get_for_task", "task_id": requested_task }),
                &context(Some(context_task)),
            )
            .await
            .expect("get_for_task answers");

        assert!(!output.is_error);
        let request = stub.await.expect("stub task");
        assert!(
            request.starts_with(&format!(
                "GET /api/v1/tasks/{requested_task}/merge-request "
            )),
            "{request}"
        );
    }

    /// `merge` is the action the skills use to land the MR. It has to post to
    /// the merge route with the id it was given, not fail before the request.
    #[tokio::test]
    async fn merge_posts_to_the_merge_request_route() {
        let merge_request_id = Uuid::now_v7();
        let (base_url, stub) =
            one_request_stub("200 OK", r#"{"status": "merged", "merge_request_id": "x"}"#).await;

        let output = tool(&base_url)
            .call(
                json!({ "action": "merge", "merge_request_id": merge_request_id }),
                &context(None),
            )
            .await
            .expect("merge answers");

        assert!(!output.is_error, "{}", output.content);
        assert!(output.content.contains("merged"), "{}", output.content);
        let request = stub.await.expect("stub task");
        assert!(
            request.starts_with(&format!(
                "POST /api/v1/projects/project-1/merge-requests/{merge_request_id}/merge "
            )),
            "{request}"
        );
    }

    /// The call the skill writes: `create_for_task` with a title, the source
    /// branch and the target branch, and no `task_id`. `title` was required by
    /// the tool while `skills/design-consistency.md` never passed it, so the
    /// model's first call failed with `missing title` even after the action and
    /// the task fallback were fixed. Running that exact argument set against the
    /// stub pins both the route and the body a skill-written call produces.
    #[tokio::test]
    async fn create_for_task_posts_the_fields_the_skill_passes() {
        let task_id = Uuid::now_v7();
        let (base_url, stub) =
            one_request_stub("200 OK", r#"{"merge_request": {"id": "mr-1"}}"#).await;

        let output = tool(&base_url)
            .call(
                json!({
                    "action": "create_for_task",
                    "title": "Design consistency: root-task",
                    "source_branch": "design-consistency/root-task",
                    "target_branch": "main",
                }),
                &context(Some(task_id)),
            )
            .await
            .expect("create_for_task answers");

        assert!(!output.is_error, "{}", output.content);
        let request = stub.await.expect("stub task");
        assert!(
            request.starts_with(&format!("POST /api/v1/tasks/{task_id}/merge-requests ")),
            "{request}"
        );
        let body = request
            .split_once("\r\n\r\n")
            .map(|(_, body)| body)
            .unwrap_or_default();
        assert!(body.contains("Design consistency: root-task"), "{body}");
        assert!(body.contains("design-consistency/root-task"), "{body}");
        assert!(body.contains(r#""target_branch":"main""#), "{body}");
    }

    /// Neither the call nor the context names a task: that is the one case that
    /// is an argument error, and the message says what to pass.
    #[tokio::test]
    async fn a_for_task_action_without_any_task_id_is_an_argument_error() {
        let error = tool("http://127.0.0.1:1")
            .call(json!({ "action": "get_for_task" }), &context(None))
            .await
            .expect_err("no task anywhere must be rejected");

        assert_eq!(error.code, crate::tool::codes::INVALID_ARGUMENTS);
        assert!(error.message.contains("task_id"), "{}", error.message);

        let error = action_task_id(&json!({}), &context(None)).expect_err("helper agrees");
        assert!(error.message.contains("task_id"), "{}", error.message);
    }

    /// The id has to be a UUID whichever side supplies it; a typo must not be
    /// answered by silently using the other task.
    #[test]
    fn a_malformed_task_id_is_rejected_on_both_sides() {
        let context_task = Uuid::now_v7();
        let error = action_task_id(
            &json!({ "task_id": "not-a-uuid" }),
            &context(Some(context_task)),
        )
        .expect_err("a malformed explicit id must not fall back");
        assert!(error.message.contains("not-a-uuid"), "{}", error.message);

        let error = action_task_id(
            &json!({}),
            &ToolContext {
                task_id: Some("not-a-uuid".to_string()),
                ..context(None)
            },
        )
        .expect_err("a malformed context id must be reported");
        assert!(error.message.contains("not-a-uuid"), "{}", error.message);

        assert_eq!(
            action_task_id(&json!({}), &context(Some(context_task))).expect("context id"),
            context_task
        );
    }
}
