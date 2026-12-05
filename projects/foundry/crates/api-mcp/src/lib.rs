//! MCP (Model Context Protocol) endpoint.
//!
//! Implements the JSON-RPC subset needed for tool use over streamable HTTP:
//! `initialize`, `tools/list`, `tools/call` and `ping`. Authentication is the
//! transport layer's job: the HTTP adapter resolves the bearer token to an
//! account and a project, then hands the derived actor and role capabilities to
//! this module. Tool arguments never carry an actor.
//!
//! Tools deliberately mirror the human API. An agent can do exactly what a
//! human with the same role can do — no more.

#![recursion_limit = "512"]

use foundry_app::{
    AddTaskLink, CommentIssue, CreateIssue, IssueFilter, IssueUseCases, RemoveTaskLink,
    TaskLinkUseCases, TaskUseCases, TransitionIssue, WorkflowUseCases,
};
use foundry_domain::{
    Actor, IssueKind, IssuePool, IssueSeverity, IssueSource, IssueSourceKind, IssueStatus,
    TaskLinkKind, TaskLinkRelation, WorkflowId,
};
use serde::Deserialize;
use serde_json::{Value, json};

/// Default page size of the list tools.
const DEFAULT_LIST_LIMIT: u32 = 50;
/// Largest page a list tool answers with.
const MAX_LIST_LIMIT: u32 = 200;

pub const PROTOCOL_VERSION: &str = "2025-06-18";

pub struct Caller<'a> {
    pub actor: &'a Actor,
    pub project_id: uuid::Uuid,
    pub can_contribute: bool,
    pub can_dispose: bool,
}

/// The use cases exposed over MCP. Passing them as one value keeps the tool
/// dispatcher readable as more domains are added.
pub struct Services<'a> {
    pub issues: &'a dyn IssueUseCases,
    pub workflows: &'a dyn WorkflowUseCases,
    pub task_links: &'a dyn TaskLinkUseCases,
    /// Used to keep task ids inside the connection's project: the task link use
    /// cases only check that the caller is a member of the task's own project.
    pub tasks: &'a dyn TaskUseCases,
}

pub async fn handle(services: &Services<'_>, caller: &Caller<'_>, request: Value) -> Value {
    let id = request.get("id").cloned().unwrap_or(Value::Null);
    let method = request
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default();

    // Notifications have no id and expect no response body.
    if id.is_null() && method.starts_with("notifications/") {
        return Value::Null;
    }

    match method {
        "initialize" => success(
            id,
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": { "tools": { "listChanged": false } },
                "serverInfo": {
                    "name": "foundry",
                    "version": env!("CARGO_PKG_VERSION")
                },
                "instructions": "Foundry is a software engineering control plane. \
                    This connection is scoped to one project and authenticated as the \
                    account owning the bearer token. Issues are the problem space: create and \
                    discuss them before deciding what becomes a requirement. \
                    Requirements are executable contracts: describe the problem, users and \
                    acceptance scenarios before moving them forward. Agents may not approve \
                    requirements or close issues; ask a human to decide."
            }),
        ),
        "ping" => success(id, json!({})),
        "tools/list" => success(id, json!({ "tools": tool_definitions() })),
        "tools/call" => {
            let params = request.get("params").cloned().unwrap_or(Value::Null);
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let arguments = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            match call_tool(services, caller, name, arguments).await {
                Ok(value) => success(
                    id,
                    json!({
                        "content": [{ "type": "text", "text": value.to_string() }],
                        "structuredContent": value,
                        "isError": false
                    }),
                ),
                Err(message) => success(
                    id,
                    json!({
                        "content": [{ "type": "text", "text": message }],
                        "isError": true
                    }),
                ),
            }
        }
        _ => error(id, -32601, format!("method not found: {method}")),
    }
}

/// Reject a task id that belongs to another project: this connection is scoped
/// to `caller.project_id`, and `TaskLinkService` only checks membership of the
/// task's own project.
async fn require_task_in_project(
    services: &Services<'_>,
    caller: &Caller<'_>,
    task_id: uuid::Uuid,
) -> Result<(), String> {
    let project_id = services
        .tasks
        .project_id(task_id)
        .await
        .map_err(|error| error.to_string())?;
    if project_id != caller.project_id {
        return Err(format!("task {task_id} is not in this project"));
    }
    Ok(())
}

async fn call_tool(
    services: &Services<'_>,
    caller: &Caller<'_>,
    name: &str,
    arguments: Value,
) -> Result<Value, String> {
    let issues = services.issues;
    let workflows = services.workflows;
    let task_links = services.task_links;
    match name {
        "create_issue" => {
            require_contribute(caller)?;
            let args: CreateIssueArgs =
                serde_json::from_value(arguments).map_err(|error| error.to_string())?;
            let issue = issues
                .create(
                    caller.actor.clone(),
                    CreateIssue {
                        project_id: caller.project_id,
                        title: args.title,
                        description: args.description,
                        kind: args.kind,
                        source: args.source,
                        severity: args.severity,
                        area: args.area,
                        labels: args.labels,
                        environment: args.environment,
                        affected_versions: args.affected_versions,
                        reproduction: args.reproduction,
                        expected: args.expected,
                        actual: args.actual,
                        pool: args.pool,
                        assignee: args.assignee.map(foundry_domain::Actor::human),
                        impact: args.impact,
                    },
                )
                .await
                .map_err(|error| error.to_string())?;
            serde_json::to_value(issue).map_err(|error| error.to_string())
        }
        "get_issue" => {
            let args: GetArgs =
                serde_json::from_value(arguments).map_err(|error| error.to_string())?;
            let issue = issues
                .get(caller.project_id, args.id)
                .await
                .map_err(|error| error.to_string())?;
            serde_json::to_value(issue).map_err(|error| error.to_string())
        }
        "list_issues" => {
            let args: ListIssuesArgs =
                serde_json::from_value(arguments).map_err(|error| error.to_string())?;
            let limit = args
                .limit
                .unwrap_or(DEFAULT_LIST_LIMIT)
                .clamp(1, MAX_LIST_LIMIT) as usize;
            // The page size goes into the query, not onto the answer: asking the port for
            // every matching issue and then keeping `limit` of them sized the request by the
            // project's history. One extra row is asked for so "there are more" is still
            // visible without a second count.
            let items = issues
                .list(
                    caller.project_id,
                    IssueFilter {
                        status: args.status,
                        kind: args.kind,
                        source: args.source,
                        assignee: args.assignee,
                        pool: None,
                        text: args.text,
                        limit: Some(limit + 1),
                        ..Default::default()
                    },
                )
                .await
                .map_err(|error| error.to_string())?;
            let truncated = items.len() > limit;
            let items = items.into_iter().take(limit).collect::<Vec<_>>();
            // The reply says whether the list it carries is the whole answer: a silently
            // shortened list makes a caller believe it has seen every matching issue.
            serde_json::to_value(serde_json::json!({
                "returned": items.len(),
                "truncated": truncated,
                "issues": items,
            }))
            .map_err(|error| error.to_string())
        }
        "comment_issue" => {
            require_contribute(caller)?;
            let args: CommentIssueArgs =
                serde_json::from_value(arguments).map_err(|error| error.to_string())?;
            let issue = issues
                .comment(CommentIssue {
                    project_id: caller.project_id,
                    id: args.id,
                    actor: caller.actor.clone(),
                    body: args.body,
                    internal: args.internal,
                    expected_version: args.expected_version,
                })
                .await
                .map_err(|error| error.to_string())?;
            serde_json::to_value(issue).map_err(|error| error.to_string())
        }
        "transition_issue" => {
            let args: IssueTransitionArgs =
                serde_json::from_value(arguments).map_err(|error| error.to_string())?;
            require_transition(caller, args.to)?;
            let issue = issues
                .transition(TransitionIssue {
                    project_id: caller.project_id,
                    id: args.id,
                    actor: caller.actor.clone(),
                    to: args.to,
                    expected_version: args.expected_version,
                    resolution: args.resolution,
                    duplicate_of: args.duplicate_of,
                    pool: args.pool,
                })
                .await
                .map_err(|error| error.to_string())?;
            serde_json::to_value(issue).map_err(|error| error.to_string())
        }
        "list_task_links" => {
            let args: TaskIdArgs =
                serde_json::from_value(arguments).map_err(|error| error.to_string())?;
            require_task_in_project(services, caller, args.task_id).await?;
            let links = task_links
                .list(caller.actor.clone(), args.task_id)
                .await
                .map_err(|error| error.to_string())?;
            serde_json::to_value(links).map_err(|error| error.to_string())
        }
        "add_task_link" => {
            require_contribute(caller)?;
            let args: AddTaskLinkArgs =
                serde_json::from_value(arguments).map_err(|error| error.to_string())?;
            let kind = TaskLinkKind::parse(&args.kind)
                .ok_or_else(|| format!("unknown task link kind {}", args.kind))?;
            let relation = TaskLinkRelation::parse(&args.relation)
                .ok_or_else(|| format!("unknown task link relation {}", args.relation))?;
            require_task_in_project(services, caller, args.task_id).await?;
            let link = task_links
                .add(
                    caller.actor.clone(),
                    AddTaskLink {
                        task_id: args.task_id,
                        kind,
                        target_id: args.target_id,
                        url: args.url,
                        title: args.title,
                        relation,
                        active: args.active,
                        metadata: args.metadata,
                    },
                )
                .await
                .map_err(|error| error.to_string())?;
            serde_json::to_value(link).map_err(|error| error.to_string())
        }
        "remove_task_link" => {
            require_contribute(caller)?;
            let args: RemoveTaskLinkArgs =
                serde_json::from_value(arguments).map_err(|error| error.to_string())?;
            require_task_in_project(services, caller, args.task_id).await?;
            task_links
                .remove(
                    caller.actor.clone(),
                    RemoveTaskLink {
                        task_id: args.task_id,
                        link_id: args.link_id,
                    },
                )
                .await
                .map_err(|error| error.to_string())?;
            Ok(json!({ "removed": true }))
        }
        "list_workflows" => {
            let items = workflows
                .list(caller.actor.clone())
                .await
                .map_err(|error| error.to_string())?;
            serde_json::to_value(items).map_err(|error| error.to_string())
        }
        "get_workflow" => {
            let args: GetWorkflowArgs =
                serde_json::from_value(arguments).map_err(|error| error.to_string())?;
            let id = WorkflowId::new(args.id);
            let value = match args.version {
                Some(version) => serde_json::to_value(
                    workflows
                        .version(caller.actor.clone(), id, version)
                        .await
                        .map_err(|error| error.to_string())?,
                ),
                None => serde_json::to_value(
                    workflows
                        .get(caller.actor.clone(), id)
                        .await
                        .map_err(|error| error.to_string())?,
                ),
            }
            .map_err(|error| error.to_string())?;
            Ok(value)
        }
        other => Err(format!("unknown tool: {other}")),
    }
}

fn require_contribute(caller: &Caller<'_>) -> Result<(), String> {
    if caller.can_contribute {
        Ok(())
    } else {
        Err("project role does not allow contributions".to_string())
    }
}

/// Who may move an issue over MCP.
///
/// The HTTP endpoint (`POST /api/v1/issues/{id}/triage`, and the transition
/// route) admits `admin || can_dispose() || (account is an agent and a project
/// member)` and the policy layer allows an agent every transition except the
/// terminal dispositions. This connection used to require `can_dispose` alone,
/// so an agent - always a non-disposing project member - could not move an
/// issue at all, although its tool description says only closing and rejecting
/// are reserved. `Caller` carries the two permission bits instead of the account
/// kind, and they collapse to the same rule: a contributor may transition,
/// `closed` and `rejected` stay with a disposing role.
fn require_transition(caller: &Caller<'_>, to: IssueStatus) -> Result<(), String> {
    if caller.can_dispose {
        return Ok(());
    }
    require_contribute(caller)?;
    if matches!(to, IssueStatus::Closed | IssueStatus::Rejected) {
        return Err(
            "only a project maintainer, administrator or owner can close or reject an issue"
                .to_string(),
        );
    }
    Ok(())
}

fn tool_definitions() -> Value {
    json!([
        {
            "name": "create_issue",
            "description": "Record a problem-space issue: feedback, bug, question, idea, task \
                            request or incident. Classify it at creation; bug issues require \
                            a severity.",
            "inputSchema": {
                "type": "object",
                "required": ["title", "description"],
                "properties": {
                    "title": { "type": "string" },
                    "description": { "type": "string" },
                    "kind": {
                        "type": "string",
                        "enum": ["feedback", "bug", "question", "idea", "task_request", "incident"]
                    },
                    "source": {
                        "type": "object",
                        "properties": {
                            "kind": {
                                "type": "string",
                                "enum": ["internal", "customer", "support", "monitoring", "analytics", "incident", "other"]
                            },
                            "reference": { "type": "string" }
                        }
                    },
                    "severity": { "type": "string", "enum": ["s1", "s2", "s3", "s4"] },
                    "area": { "type": "string" },
                    "labels": { "type": "array", "items": { "type": "string" } },
                    "environment": { "type": "string" },
                    "affected_versions": { "type": "array", "items": { "type": "string" } },
                    "reproduction": { "type": "string" },
                    "expected": { "type": "string" },
                    "actual": { "type": "string" },
                    "assignee": { "type": "string", "description": "Account handle that owns the issue." },
                    "impact": { "type": "string" },
                    "pool": {
                        "type": "string",
                        "enum": ["requirements", "architecture_design", "detailed_design", "interaction", "visual", "development", "tests"],
                        "description": "Create the issue directly in this work pool (`status = pooled`)."
                    }
                }
            }
        },
        {
            "name": "get_issue",
            "description": "Fetch one issue in the current project, including its discussion and status history.",
            "inputSchema": {
                "type": "object",
                "required": ["id"],
                "properties": { "id": { "type": "string", "format": "uuid" } }
            }
        },
        {
            "name": "list_issues",
            "description": "List issues in the current project, optionally filtered by status, kind, source, assignee or free text. Returns at most `limit` issues (default 50, max 200) and reports whether the list was truncated.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "limit": { "type": "integer", "minimum": 1, "maximum": 200 },
                    "status": { "type": "string" },
                    "kind": { "type": "string" },
                    "source": { "type": "string" },
                    "assignee": { "type": "string" },
                    "text": { "type": "string" }
                }
            }
        },
        {
            "name": "comment_issue",
            "description": "Add a comment to an issue. Use internal=true for notes that should \
                            not be shown to external reporters.",
            "inputSchema": {
                "type": "object",
                "required": ["id", "body"],
                "properties": {
                    "id": { "type": "string", "format": "uuid" },
                    "body": { "type": "string" },
                    "internal": { "type": "boolean" },
                    "expected_version": { "type": "integer" }
                }
            }
        },
        {
            "name": "transition_issue",
            "description": "Request an issue state transition. Resolved/Rejected need a \
                            resolution; Duplicate needs duplicate_of. Agents cannot close or \
                            reject issues.",
            "inputSchema": {
                "type": "object",
                "required": ["id", "to"],
                "properties": {
                    "id": { "type": "string", "format": "uuid" },
                    "to": {
                        "type": "string",
                        "enum": ["open", "in_progress", "pooled", "resolved", "closed", "rejected", "duplicate"]
                    },
                    "pool": {
                        "type": "string",
                        "enum": ["requirements", "architecture_design", "detailed_design", "interaction", "visual", "development", "tests"],
                        "description": "Required when `to` is `pooled`; moves the issue between pools."
                    },
                    "resolution": { "type": "string" },
                    "duplicate_of": { "type": "string", "format": "uuid" },
                    "expected_version": { "type": "integer" }
                }
            }
        },
        {
            "name": "list_workflows",
            "description": "List workflow definitions visible to the authenticated account: \
                            platform workflows and the account's own private workflows.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "get_workflow",
            "description": "Fetch one workflow definition, or one immutable published version \
                            when version is given.",
            "inputSchema": {
                "type": "object",
                "required": ["id"],
                "properties": {
                    "id": { "type": "string" },
                    "version": { "type": "integer" }
                }
            }
        },
        {
            "name": "list_task_links",
            "description": "List links attached to a Task: Issues, documents, artifacts or URLs.",
            "inputSchema": {
                "type": "object",
                "required": ["task_id"],
                "properties": { "task_id": { "type": "string", "format": "uuid" } }
            }
        },
        {
            "name": "add_task_link",
            "description": "Attach a link to a Task. Use kind=url with url for external links, \
                            or kind=issue/requirement/design/adr/contract/decision/task/artifact \
                            with target_id for internal links.",
            "inputSchema": {
                "type": "object",
                "required": ["task_id", "kind", "title", "relation"],
                "properties": {
                    "task_id": { "type": "string", "format": "uuid" },
                    "kind": { "type": "string" },
                    "target_id": { "type": "string", "format": "uuid" },
                    "url": { "type": "string" },
                    "title": { "type": "string" },
                    "relation": { "type": "string" },
                    "active": { "type": "boolean" },
                    "metadata": { "type": "object" }
                }
            }
        },
        {
            "name": "remove_task_link",
            "description": "Remove a link from a Task.",
            "inputSchema": {
                "type": "object",
                "required": ["task_id", "link_id"],
                "properties": {
                    "task_id": { "type": "string", "format": "uuid" },
                    "link_id": { "type": "string", "format": "uuid" }
                }
            }
        },
    ])
}

#[derive(Debug, Deserialize)]
struct TaskIdArgs {
    task_id: uuid::Uuid,
}

#[derive(Debug, Deserialize)]
struct AddTaskLinkArgs {
    task_id: uuid::Uuid,
    kind: String,
    #[serde(default)]
    target_id: Option<uuid::Uuid>,
    #[serde(default)]
    url: Option<String>,
    title: String,
    relation: String,
    #[serde(default)]
    active: bool,
    #[serde(default)]
    metadata: Value,
}

#[derive(Debug, Deserialize)]
struct RemoveTaskLinkArgs {
    task_id: uuid::Uuid,
    link_id: uuid::Uuid,
}

#[derive(Debug, Deserialize)]
struct GetArgs {
    id: uuid::Uuid,
}

#[derive(Debug, Deserialize)]
struct GetWorkflowArgs {
    id: String,
    #[serde(default)]
    version: Option<u32>,
}

#[derive(Debug, Deserialize)]
struct CreateIssueArgs {
    title: String,
    description: String,
    #[serde(default)]
    kind: IssueKind,
    #[serde(default)]
    source: IssueSource,
    #[serde(default)]
    severity: Option<IssueSeverity>,
    #[serde(default)]
    area: Option<String>,
    #[serde(default)]
    labels: Vec<String>,
    #[serde(default)]
    environment: Option<String>,
    #[serde(default)]
    affected_versions: Vec<String>,
    #[serde(default)]
    reproduction: Option<String>,
    #[serde(default)]
    expected: Option<String>,
    #[serde(default)]
    actual: Option<String>,
    #[serde(default)]
    pool: Option<IssuePool>,
    #[serde(default)]
    assignee: Option<String>,
    #[serde(default)]
    impact: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ListIssuesArgs {
    /// How many issues to return. Defaults to [`DEFAULT_LIST_LIMIT`] and is capped at
    /// [`MAX_LIST_LIMIT`]: the tool result is serialised twice into the reply and lands in the
    /// agent's context, so an unbounded list would make one call produce a reply sized by the
    /// project's whole history.
    #[serde(default)]
    limit: Option<u32>,
    #[serde(default)]
    status: Option<IssueStatus>,
    #[serde(default)]
    kind: Option<IssueKind>,
    #[serde(default)]
    source: Option<IssueSourceKind>,
    #[serde(default)]
    assignee: Option<String>,
    #[serde(default)]
    text: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CommentIssueArgs {
    id: uuid::Uuid,
    body: String,
    #[serde(default)]
    internal: bool,
    #[serde(default)]
    expected_version: Option<u32>,
}

#[derive(Debug, Deserialize)]
struct IssueTransitionArgs {
    id: uuid::Uuid,
    to: IssueStatus,
    #[serde(default)]
    resolution: Option<String>,
    #[serde(default)]
    duplicate_of: Option<uuid::Uuid>,
    #[serde(default)]
    pool: Option<foundry_domain::IssuePool>,
    #[serde(default)]
    expected_version: Option<u32>,
}

fn success(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn error(id: Value, code: i64, message: String) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message }
    })
}
