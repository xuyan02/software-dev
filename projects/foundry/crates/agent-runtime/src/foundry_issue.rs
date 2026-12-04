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
            description: "List the links attached to a Task, including its clarification Issue."
                .to_string(),
            input_schema: json!({
                "type": "object",
                "required": ["task_id"],
                "properties": {
                    "task_id": { "type": "string", "format": "uuid" }
                }
            }),
        }
    }

    async fn call(
        &self,
        arguments: Value,
        _context: &ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        let task_id = parse_uuid(&arguments, "task_id")?;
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
    Ok(ToolOutput::success(content))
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
                    "severity": { "type": "string", "enum": ["s1", "s2", "s3", "s4"] },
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
            description: "Move an Issue to another status. Agents may start work or resolve an Issue; rejection, duplicate and closure are human dispositions."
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

/// Declares one of the "list the Issues waiting in pool X" tools.
///
/// The eight pools differ only in the pool name they filter on and the sentence a model
/// reads, so each is one declaration instead of a copy of the same `Tool` impl: the
/// definition, the empty input schema and the call all come from here. Adding a pool is
/// one line below plus the matching `IssuePool` variant.
macro_rules! pool_batch_tool {
    ($tool:ident, $name:literal, $pool:literal, $description:literal) => {
        pub struct $tool {
            client: Arc<FoundryClient>,
        }

        impl $tool {
            pub fn new(client: Arc<FoundryClient>) -> Self {
                Self { client }
            }
        }

        #[async_trait]
        impl Tool for $tool {
            fn definition(&self) -> ToolSpec {
                ToolSpec {
                    name: $name.to_string(),
                    description: $description.to_string(),
                    input_schema: json!({ "type": "object", "properties": {} }),
                }
            }

            async fn call(
                &self,
                _arguments: Value,
                _context: &ToolContext,
            ) -> Result<ToolOutput, ToolError> {
                pooled_issues(&self.client, $pool).await
            }
        }
    };
}

// `design` is no longer a pool an Issue can wait in: 0069 retired the iteration that read it and
// 0085 rewrote the rows, so this tool only answers the disabled `design_iteration` path, which is
// kept for tasks pinned to it. It returns an empty array for every current project.
pool_batch_tool!(
    DesignPoolBatchTool,
    "design_pool_batch",
    "design",
    "Return every Issue waiting in the design pool. \
     Call this once when planning a design iteration."
);

pool_batch_tool!(
    ArchitectureDesignPoolBatchTool,
    "architecture_design_pool_batch",
    "architecture_design",
    "Return every Issue waiting in the architecture design pool. \
     Call this once when planning an architecture design iteration."
);

pool_batch_tool!(
    DetailedDesignPoolBatchTool,
    "detailed_design_pool_batch",
    "detailed_design",
    "Return every Issue waiting in the detailed design pool. \
     Call this once when planning a detailed design iteration."
);

pool_batch_tool!(
    InteractionPoolBatchTool,
    "interaction_pool_batch",
    "interaction",
    "Return every Issue waiting in the interaction pool. \
     Call this once when planning an interaction design iteration."
);

pool_batch_tool!(
    VisualPoolBatchTool,
    "visual_pool_batch",
    "visual",
    "Return every Issue waiting in the visual design pool. \
     Call this once when planning a visual design iteration."
);

pool_batch_tool!(
    DevelopmentPoolBatchTool,
    "development_pool_batch",
    "development",
    "Return every Issue waiting in the development pool. \
     Call this once when planning a development iteration."
);

pool_batch_tool!(
    RequirementsPoolBatchTool,
    "requirements_pool_batch",
    "requirements",
    "Return every Issue waiting in the requirements pool."
);

pool_batch_tool!(
    TestsPoolBatchTool,
    "tests_pool_batch",
    "tests",
    "Return every Issue waiting in the tests pool."
);

/// Answers one pool tool: the Issues in `pool` that are still waiting to be picked up.
///
/// The server's issue list is the only query the client has, so the pool filter happens
/// here; when the list grows a `pool`/`status` filter on the server, this is the one place
/// to move it to.
async fn pooled_issues(client: &FoundryClient, pool: &str) -> Result<ToolOutput, ToolError> {
    let issues = client
        .list_issues()
        .await
        .map_err(|error| ToolError::Failed(error.to_string()))?;
    let pooled = issues
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter(|issue| {
                    issue.get("status").and_then(Value::as_str) == Some("pooled")
                        && issue.get("pool").and_then(Value::as_str) == Some(pool)
                })
                .cloned()
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    pretty(Value::Array(pooled))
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

pub struct TriggerCreateTool {
    client: Arc<FoundryClient>,
}

impl TriggerCreateTool {
    pub fn new(client: Arc<FoundryClient>) -> Self {
        Self { client }
    }
}

#[async_trait]
impl Tool for TriggerCreateTool {
    fn definition(&self) -> ToolSpec {
        ToolSpec {
            name: "trigger_create".to_string(),
            description:
                "Create a project trigger that schedules or manually runs a workflow Task."
                    .to_string(),
            input_schema: json!({
                "type": "object",
                "required": ["name", "workflow_id", "schedule"],
                "properties": {
                    "name": { "type": "string" },
                    "description": { "type": "string" },
                    "workflow_id": { "type": "string" },
                    "schedule": { "type": "string" },
                    "input": { "type": "object" },
                    "title_template": { "type": "string" },
                    "description_template": { "type": "string" }
                }
            }),
        }
    }

    async fn call(
        &self,
        arguments: Value,
        _context: &ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        let trigger = self
            .client
            .create_trigger(arguments)
            .await
            .map_err(|error| ToolError::Failed(error.to_string()))?;
        pretty(trigger)
    }
}

pub struct TriggerListTool {
    client: Arc<FoundryClient>,
}

impl TriggerListTool {
    pub fn new(client: Arc<FoundryClient>) -> Self {
        Self { client }
    }
}

#[async_trait]
impl Tool for TriggerListTool {
    fn definition(&self) -> ToolSpec {
        ToolSpec {
            name: "trigger_list".to_string(),
            description: "List project triggers. Use it before creating a default trigger."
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
        let triggers = self
            .client
            .list_triggers()
            .await
            .map_err(|error| ToolError::Failed(error.to_string()))?;
        pretty(triggers)
    }
}
