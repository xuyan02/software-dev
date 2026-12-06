//! Issue and TaskLink tools for the clarification agent.

use async_trait::async_trait;
use serde_json::{Value, json};
use std::sync::Arc;
use uuid::Uuid;

use crate::{FoundryClient, Tool, ToolContext, ToolError, ToolOutput, ToolSpec};

pub struct TaskLinksListTool {
    client: Arc<FoundryClient>,
}

impl TaskLinksListTool {
    pub fn new(client: Arc<FoundryClient>) -> Self {
        Self { client }
    }
}

#[async_trait]
impl Tool for TaskLinksListTool {
    fn definition(&self) -> ToolSpec {
        ToolSpec {
            name: "task_links_list".to_string(),
            description: "List the links attached to a Task, including its clarification Issue. \
                          Falls back to the task the agent is running when task_id is omitted."
                .to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "task_id": { "type": "string", "format": "uuid" }
                }
            }),
        }
    }

    async fn call(&self, arguments: Value, context: &ToolContext) -> Result<ToolOutput, ToolError> {
        let task_id = current_task_id(&arguments, context)?;
        let links = self
            .client
            .list_task_links(task_id)
            .await
            .map_err(|error| ToolError::Failed(error.to_string()))?;
        pretty(links)
    }
}

pub struct IssueGetTool {
    client: Arc<FoundryClient>,
}

impl IssueGetTool {
    pub fn new(client: Arc<FoundryClient>) -> Self {
        Self { client }
    }
}

#[async_trait]
impl Tool for IssueGetTool {
    fn definition(&self) -> ToolSpec {
        ToolSpec {
            name: "issue_get".to_string(),
            description: "Read an Issue and its comments.".to_string(),
            input_schema: json!({
                "type": "object",
                "required": ["issue_id"],
                "properties": { "issue_id": { "type": "string", "format": "uuid" } }
            }),
        }
    }

    async fn call(
        &self,
        arguments: Value,
        _context: &ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        let issue_id = parse_uuid(&arguments, "issue_id")?;
        let issue = self
            .client
            .get_issue(issue_id)
            .await
            .map_err(|error| ToolError::Failed(error.to_string()))?;
        pretty(issue)
    }
}

pub struct IssueCommentTool {
    client: Arc<FoundryClient>,
}

impl IssueCommentTool {
    pub fn new(client: Arc<FoundryClient>) -> Self {
        Self { client }
    }
}

#[async_trait]
impl Tool for IssueCommentTool {
    fn definition(&self) -> ToolSpec {
        ToolSpec {
            name: "issue_comment".to_string(),
            description: "Comment on an Issue. Use it for questions; finish your turn after \
                          posting. A later human comment on the same Issue activates the agent \
                          again."
                .to_string(),
            input_schema: json!({
                "type": "object",
                "required": ["issue_id", "body"],
                "properties": {
                    "issue_id": { "type": "string", "format": "uuid" },
                    "body": { "type": "string" },
                    "internal": { "type": "boolean", "default": false }
                }
            }),
        }
    }

    async fn call(
        &self,
        arguments: Value,
        _context: &ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        let issue_id = parse_uuid(&arguments, "issue_id")?;
        let body = arguments
            .get("body")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidArguments("missing body".to_string()))?;
        let internal = arguments
            .get("internal")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let issue = self
            .client
            .comment_issue(issue_id, body, internal)
            .await
            .map_err(|error| ToolError::Failed(error.to_string()))?;
        pretty(issue)
    }
}

/// The task a "current task" tool applies to.
///
/// Seven shipped skills write `task_links_list` as their first step with no
/// arguments ("find the Issue of the current task"), so `task_id` is optional
/// in the schema: when the call omits it the id comes from the task the agent is
/// running (`ToolContext::task_id`). An explicit `task_id` still wins, so a task
/// that looks at another task can say so; only when neither side names a task is
/// the call invalid, and the error says which one to pass instead of a bare
/// "missing task_id".
fn current_task_id(arguments: &Value, context: &ToolContext) -> Result<Uuid, ToolError> {
    let raw = match arguments.get("task_id") {
        Some(value) => value
            .as_str()
            .ok_or_else(|| ToolError::InvalidArguments("task_id must be a string".to_string()))?,
        None => context.task_id.as_deref().ok_or_else(|| {
            ToolError::InvalidArguments(
                "missing task_id: pass task_id, or call task_links_list from a task".to_string(),
            )
        })?,
    };
    raw.parse()
        .map_err(|_| ToolError::InvalidArguments(format!("invalid task_id: {raw}")))
}

fn parse_uuid(arguments: &Value, key: &str) -> Result<Uuid, ToolError> {
    arguments
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| ToolError::InvalidArguments(format!("missing {key}")))?
        .parse()
        .map_err(|_| ToolError::InvalidArguments(format!("invalid {key}")))
}

fn pretty(value: Value) -> Result<ToolOutput, ToolError> {
    let content = serde_json::to_string_pretty(&value)
        .map_err(|error| ToolError::Failed(error.to_string()))?;
    Ok(ToolOutput::success(content).with_structured(value))
}

pub struct IssueCreateTool {
    client: Arc<FoundryClient>,
}

impl IssueCreateTool {
    pub fn new(client: Arc<FoundryClient>) -> Self {
        Self { client }
    }
}

#[async_trait]
impl Tool for IssueCreateTool {
    fn definition(&self) -> ToolSpec {
        ToolSpec {
            name: "issue_create".to_string(),
            description: "Create a project Issue to report a defect, design problem, requirement problem or other finding."
                .to_string(),
            input_schema: json!({
                "type": "object",
                "required": ["title", "description", "kind"],
                "properties": {
                    "title": { "type": "string" },
                    "description": { "type": "string" },
                    "kind": { "type": "string", "enum": ["feedback", "bug", "question", "idea", "task_request", "incident"] },
                    "severity": { "type": "string", "enum": ["s1", "s2", "s3", "s4"], "description": "数字越小越严重：s1 致命，s2 严重，s3 一般，s4 轻微。Bug 必填。" },
                    "area": { "type": "string" },
                    "labels": { "type": "array", "items": { "type": "string" } },
                    "pool": { "type": "string", "enum": ["architecture_design", "detailed_design", "development", "interaction", "requirements", "tests", "visual"] },
                    "environment": { "type": "string" },
                    "affected_versions": { "type": "array", "items": { "type": "string" } },
                    "reproduction": { "type": "string" },
                    "expected": { "type": "string" },
                    "actual": { "type": "string" },
                    "assignee": { "type": "string", "description": "Account handle that owns the issue." },
                    "impact": { "type": "string" }
                }
            }),
        }
    }

    async fn call(
        &self,
        arguments: Value,
        _context: &ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        let mut body = arguments;
        if let Some(object) = body.as_object_mut() {
            object.retain(|_, value| !value.is_null());
        }
        let issue = self
            .client
            .create_issue(body)
            .await
            .map_err(|error| ToolError::Failed(error.to_string()))?;
        pretty(issue)
    }
}

pub struct IssueTransitionTool {
    client: Arc<FoundryClient>,
}

impl IssueTransitionTool {
    pub fn new(client: Arc<FoundryClient>) -> Self {
        Self { client }
    }
}

#[async_trait]
impl Tool for IssueTransitionTool {
    fn definition(&self) -> ToolSpec {
        ToolSpec {
            name: "issue_transition".to_string(),
            description: "Move an Issue to another status. Agents may start, resolve, close or mark duplicates; rejection and reopening a terminal Issue stay human dispositions."
                .to_string(),
            input_schema: json!({
                "type": "object",
                "required": ["issue_id", "to"],
                "properties": {
                    "issue_id": { "type": "string", "format": "uuid" },
                    "to": { "type": "string", "enum": ["pooled", "in_progress", "resolved", "rejected", "duplicate", "closed", "open"] },
                    "resolution": { "type": "string" },
                    "duplicate_of": { "type": "string", "format": "uuid" },
                    "pool": { "type": "string", "enum": ["architecture_design", "detailed_design", "development", "interaction", "requirements", "tests", "visual"] }
                }
            }),
        }
    }

    async fn call(
        &self,
        arguments: Value,
        _context: &ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        let issue_id = parse_uuid(&arguments, "issue_id")?;
        let to = arguments
            .get("to")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidArguments("missing to".to_string()))?;
        let resolution = arguments.get("resolution").and_then(Value::as_str);
        let duplicate_of = arguments
            .get("duplicate_of")
            .and_then(Value::as_str)
            .map(|value| value.parse::<Uuid>())
            .transpose()
            .map_err(|_| ToolError::InvalidArguments("invalid duplicate_of".to_string()))?;
        let pool = arguments.get("pool").and_then(Value::as_str);
        if to == "pooled" && pool.is_none() {
            return Err(ToolError::InvalidArguments(
                "pool is required for a pooled transition".to_string(),
            ));
        }
        if to == "duplicate" {
            let Some(duplicate_of) = duplicate_of else {
                return Err(ToolError::InvalidArguments(
                    "duplicate_of is required for a duplicate transition".to_string(),
                ));
            };
            let issue = self
                .client
                .get_issue(issue_id)
                .await
                .map_err(|error| ToolError::Failed(error.to_string()))?;
            let target = self
                .client
                .get_issue(duplicate_of)
                .await
                .map_err(|error| ToolError::Failed(error.to_string()))?;
            let created = issue
                .get("created_at")
                .and_then(Value::as_str)
                .unwrap_or("");
            let target_created = target
                .get("created_at")
                .and_then(Value::as_str)
                .unwrap_or("");
            if target_created > created {
                return Err(ToolError::Failed(
                    "duplicate_of must point to an older Issue".to_string(),
                ));
            }
        }
        let issue = self
            .client
            .transition_issue(issue_id, to, resolution, duplicate_of, pool)
            .await
            .map_err(|error| ToolError::Failed(error.to_string()))?;
        pretty(issue)
    }
}

pub struct IssueTriageBatchTool {
    client: Arc<FoundryClient>,
}

impl IssueTriageBatchTool {
    pub fn new(client: Arc<FoundryClient>) -> Self {
        Self { client }
    }
}

#[async_trait]
impl Tool for IssueTriageBatchTool {
    fn definition(&self) -> ToolSpec {
        ToolSpec {
            name: "issue_triage_batch".to_string(),
            description: "Return all Open issues that still need triage and the Open issues \
                          available as duplicate candidates. Call this once per triage task."
                .to_string(),
            input_schema: json!({ "type": "object", "properties": {} }),
        }
    }

    async fn call(
        &self,
        _arguments: Value,
        _context: &ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        let batch = self
            .client
            .issue_triage_batch()
            .await
            .map_err(|error| ToolError::Failed(error.to_string()))?;
        pretty(batch)
    }
}

/// The "list the Issues waiting in the development pool" tool.
///
/// It has an empty input schema and answers with the Issues the server still reports as
/// waiting in that pool. It exists because the development iteration's planner prompt names
/// it as its first call, and it is the only pool tool any shipped instruction names.
pub struct DevelopmentPoolBatchTool {
    client: Arc<FoundryClient>,
}

impl DevelopmentPoolBatchTool {
    pub fn new(client: Arc<FoundryClient>) -> Self {
        Self { client }
    }
}

#[async_trait]
impl Tool for DevelopmentPoolBatchTool {
    fn definition(&self) -> ToolSpec {
        ToolSpec {
            name: "development_pool_batch".to_string(),
            description: "Return every Issue waiting in the development pool. \
                 Call this once when planning a development iteration."
                .to_string(),
            input_schema: json!({ "type": "object", "properties": {} }),
        }
    }

    async fn call(
        &self,
        _arguments: Value,
        _context: &ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        pooled_issues(&self.client, "development").await
    }
}

/// Answers one pool tool: the Issues in `pool` that are still waiting to be picked up.
///
/// The pool filter is the server's query (`FoundryClient::list_pooled_issues`), so one call
/// costs one bounded request instead of downloading the project's whole Issue list and
/// filtering it here. Only the development pool has a tool: its iteration's planner is the
/// only shipped instruction that names one, and no other pool's roles have a graph under
/// `agents/`, so their pool tools were deleted rather than left unreachable.
async fn pooled_issues(client: &FoundryClient, pool: &str) -> Result<ToolOutput, ToolError> {
    let issues = client
        .list_pooled_issues(pool)
        .await
        .map_err(|error| ToolError::Failed(error.to_string()))?;
    pretty(issues)
}

pub struct IssueListTool {
    client: Arc<FoundryClient>,
}

impl IssueListTool {
    pub fn new(client: Arc<FoundryClient>) -> Self {
        Self { client }
    }
}

#[async_trait]
impl Tool for IssueListTool {
    fn definition(&self) -> ToolSpec {
        ToolSpec {
            name: "issue_list".to_string(),
            description:
                "List project Issues. Use it to check for duplicates before creating a new Issue."
                    .to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {}
            }),
        }
    }

    async fn call(
        &self,
        _arguments: Value,
        _context: &ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        let issues = self
            .client
            .list_issues()
            .await
            .map_err(|error| ToolError::Failed(error.to_string()))?;
        pretty(issues)
    }
}

pub struct IssueTriageResultTool {
    client: Arc<FoundryClient>,
}

impl IssueTriageResultTool {
    pub fn new(client: Arc<FoundryClient>) -> Self {
        Self { client }
    }
}

#[async_trait]
impl Tool for IssueTriageResultTool {
    fn definition(&self) -> ToolSpec {
        ToolSpec {
            name: "issue_triage_result".to_string(),
            description:
                "Record the structured triage classification, root cause and decision on an Issue."
                    .to_string(),
            input_schema: json!({
                "type": "object",
                "required": ["issue_id", "classification", "root_cause", "confidence", "decision"],
                "properties": {
                    "issue_id": { "type": "string", "format": "uuid" },
                    "classification": {
                        "type": "string",
                        "enum": ["code_defect", "design_defect", "requirement_defect", "test_defect", "not_a_problem", "duplicate", "needs_info", "enhancement", "incident"]
                    },
                    "root_cause": { "type": "string" },
                    "confidence": { "type": "string", "enum": ["high", "medium", "low"] },
                    "decision": { "type": "string" },
                    "notes": { "type": "string" }
                }
            }),
        }
    }

    async fn call(
        &self,
        arguments: Value,
        _context: &ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        let issue_id = parse_uuid(&arguments, "issue_id")?;
        let mut body = arguments.clone();
        if let Some(object) = body.as_object_mut() {
            object.remove("issue_id");
        }
        let issue = self
            .client
            .set_issue_triage(issue_id, body)
            .await
            .map_err(|error| ToolError::Failed(error.to_string()))?;
        pretty(issue)
    }
}

#[cfg(test)]
mod tests {
    //! `task_links_list` is the first call of seven shipped skills, and they
    //! write it as a bare call ("find the Issue of the current task"). These
    //! tests run that exact argument set against a one-request stub, so a tool
    //! that starts demanding `task_id` (or reads the wrong task) fails here
    //! instead of at the model's first call.
    use super::*;
    use crate::test_http::one_request_stub;

    fn tool(base_url: &str) -> TaskLinksListTool {
        TaskLinksListTool::new(Arc::new(FoundryClient::new(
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

    /// The call the skills write: `task_links_list` with no arguments. It has to
    /// read the task the agent is running, not answer "missing task_id".
    #[tokio::test]
    async fn the_bare_call_reads_the_task_the_agent_is_running() {
        let task_id = Uuid::now_v7();
        let (base_url, stub) = one_request_stub("200 OK", "[]").await;

        let output = tool(&base_url)
            .call(json!({}), &context(Some(task_id)))
            .await
            .expect("task_links_list answers");

        assert!(!output.is_error, "{}", output.content);
        let request = stub.await.expect("stub task");
        assert!(
            request.starts_with(&format!("GET /api/v1/tasks/{task_id}/links ")),
            "{request}"
        );
    }

    /// An explicit `task_id` still wins over the context: a task that reads
    /// another task's links keeps working.
    #[tokio::test]
    async fn an_explicit_task_id_wins_over_the_context_task() {
        let context_task = Uuid::now_v7();
        let requested_task = Uuid::now_v7();
        let (base_url, stub) = one_request_stub("200 OK", "[]").await;

        tool(&base_url)
            .call(
                json!({ "task_id": requested_task }),
                &context(Some(context_task)),
            )
            .await
            .expect("task_links_list answers");

        let request = stub.await.expect("stub task");
        assert!(
            request.starts_with(&format!("GET /api/v1/tasks/{requested_task}/links ")),
            "{request}"
        );
    }

    /// Neither the call nor the context names a task: the one case that is an
    /// argument error, and the message says what to pass.
    #[tokio::test]
    async fn a_call_without_any_task_id_is_an_argument_error() {
        let error = tool("http://127.0.0.1:1")
            .call(json!({}), &context(None))
            .await
            .expect_err("no task anywhere must be rejected");

        assert_eq!(error.code, crate::tool::codes::INVALID_ARGUMENTS);
        assert!(error.message.contains("task_id"), "{}", error.message);
    }

    /// The id has to be a UUID whichever side supplies it; a typo must not be
    /// answered by silently using the other task.
    #[test]
    fn a_malformed_task_id_is_rejected_on_both_sides() {
        let context_task = Uuid::now_v7();
        let error = current_task_id(
            &json!({ "task_id": "not-a-uuid" }),
            &context(Some(context_task)),
        )
        .expect_err("a malformed explicit id must not fall back");
        assert!(error.message.contains("not-a-uuid"), "{}", error.message);

        let error = current_task_id(
            &json!({}),
            &ToolContext {
                task_id: Some("not-a-uuid".to_string()),
                ..context(None)
            },
        )
        .expect_err("a malformed context id must be reported");
        assert!(error.message.contains("not-a-uuid"), "{}", error.message);
    }
}
