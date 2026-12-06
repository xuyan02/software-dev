//! Full task tools for agents.
//!
//! Agents discover and operate the task pool through these tools. A task
//! belongs to exactly one project; task endpoints resolve that project from the
//! task id, so the tools never take a project id.

use async_trait::async_trait;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use uuid::Uuid;

use crate::{FoundryClient, Tool, ToolContext, ToolError, ToolOutput, ToolSpec};

pub struct TaskGetTool {
    client: Arc<FoundryClient>,
}

impl TaskGetTool {
    pub fn new(client: Arc<FoundryClient>) -> Self {
        Self { client }
    }
}

#[async_trait]
impl Tool for TaskGetTool {
    fn definition(&self) -> ToolSpec {
        ToolSpec {
            name: "task_get".to_string(),
            description: "Read one task with actors, role specs, operations, comments and \
                          relations (the Issues and code comments bound to it)."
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
        let mut task = self
            .client
            .get_task(task_id)
            .await
            .map_err(|error| ToolError::Failed(error.to_string()))?;
        // Associations are a separate query; merge them into the task view so
        // `task get` is the single read for "what is this task handling".
        if let Ok(relations) = self.client.task_relations(task_id).await
            && let Value::Object(map) = &mut task
        {
            map.insert("relations".to_string(), relations);
        }
        pretty(task)
    }
}

/// One tool for every task action. The planner and the verifier use the
/// `bind_*`/`unbind_*` actions to relate a task to the Issues and code comments
/// it handles; the rest dispatch to the action-specific implementations below.
pub struct TaskTool {
    client: Arc<FoundryClient>,
    single_child_only: bool,
    created_child: AtomicBool,
}

impl TaskTool {
    pub fn new(client: Arc<FoundryClient>) -> Self {
        Self {
            client,
            single_child_only: false,
            created_child: AtomicBool::new(false),
        }
    }

    /// The planner creates exactly one child per run. Expose `create_child`
    /// instead of the batch action so the tool schema itself cannot offer a
    /// multi-task call.
    pub fn single_child_only(mut self) -> Self {
        self.single_child_only = true;
        self
    }

    fn delegated(&self, action: &str) -> Option<Arc<dyn Tool>> {
        let client = Arc::clone(&self.client);
        let tool: Arc<dyn Tool> = match action {
            "ready_list" => Arc::new(TasksReadyListTool::new(client)),
            "start" => Arc::new(TaskStartTool::new(client)),
            "list" => Arc::new(TasksListTool::new(client)),
            "get" => Arc::new(TaskGetTool::new(client)),
            "allowed_operations" => Arc::new(TaskAllowedOperationsTool::new(client)),
            "operation" => Arc::new(TaskOperationTool::new(client)),
            "comment" => Arc::new(TaskCommentTool::new(client)),
            "history" => Arc::new(TaskHistoryTool::new(client)),
            "assign_agent" => Arc::new(TaskAssignAgentTool::new(client)),
            "spawn_children" => Arc::new(TaskSpawnChildrenTool::new(client)),
            "children" => Arc::new(TaskChildrenTool::new(client)),
            "create_follow_up" => Arc::new(TaskCreateFollowUpTool::new(client)),
            "bind_actor" => Arc::new(TaskBindActorTool::new(client)),
            _ => return None,
        };
        Some(tool)
    }

    fn ids(arguments: &Value, plural: &str, singular: &str) -> Vec<Uuid> {
        let mut ids = Vec::new();
        if let Some(list) = arguments.get(plural).and_then(Value::as_array) {
            for value in list {
                if let Some(id) = value.as_str().and_then(|id| id.parse().ok()) {
                    ids.push(id);
                }
            }
        }
        if let Some(id) = arguments
            .get(singular)
            .and_then(Value::as_str)
            .and_then(|id| id.parse().ok())
        {
            ids.push(id);
        }
        ids
    }
}

#[async_trait]
impl Tool for TaskTool {
    fn definition(&self) -> ToolSpec {
        let mut actions = vec![
            "ready_list",
            "start",
            "list",
            "get",
            "allowed_operations",
            "operation",
            "comment",
            "history",
            "assign_agent",
            "children",
            "create_follow_up",
            "bind_actor",
            "bind_issue",
            "unbind_issue",
            "bind_comment",
            "unbind_comment",
        ];
        actions.push(if self.single_child_only {
            "create_child"
        } else {
            "spawn_children"
        });
        ToolSpec {
            name: "task".to_string(),
            description: if self.single_child_only {
                "Read and operate a task: get/children/history/operations/comments, create \
                 one child, and bind or unbind the Issues and code comments it is handling."
                    .to_string()
            } else {
                "Read and operate a task: get/children/history/operations/comments, spawn \
                 children, and bind or unbind the Issues and code comments the task is handling."
                    .to_string()
            },
            input_schema: json!({
                "type": "object",
                "required": ["action"],
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": actions
                    },
                    "task_id": { "type": "string", "format": "uuid" },
                    "issue_ids": { "type": "array", "items": { "type": "string", "format": "uuid" } },
                    "comment_ids": { "type": "array", "items": { "type": "string", "format": "uuid" } },
                    "issue_id": { "type": "string", "format": "uuid" },
                    "comment_id": { "type": "string", "format": "uuid" },
                    "operation": { "type": "string", "description": "Stage-qualified operation for action=operation, e.g. plan:done." },
                    "body": { "type": "string" },
                    "role": { "type": "string" },
                    "account_id": { "type": "string", "format": "uuid" },
                    "agent_definition_id": { "type": "string", "format": "uuid" },
                    "workflow": { "type": "string" },
                    "title": { "type": "string" },
                    "description": { "type": "string" },
                    "input": { "type": "object" },
                    "sequential": { "type": "boolean" },
                    "tasks": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "required": ["workflow", "title", "description"],
                            "properties": {
                                "workflow": { "type": "string" },
                                "title": { "type": "string" },
                                "description": { "type": "string" },
                                "depends_on": {
                                    "type": "array",
                                    "items": { "type": "integer", "minimum": 0 }
                                }
                            }
                        }
                    }
                }
            }),
        }
    }

    async fn call(&self, arguments: Value, context: &ToolContext) -> Result<ToolOutput, ToolError> {
        let action = arguments
            .get("action")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidArguments("missing action".to_string()))?;
        if self.single_child_only && action == "spawn_children" {
            return Err(ToolError::InvalidArguments(
                "use create_child; this task creates one child per run".to_string(),
            ));
        }
        if self.single_child_only
            && action == "create_child"
            && self.created_child.load(Ordering::SeqCst)
        {
            return Err(ToolError::InvalidArguments(
                "create_child already created the one child for this planning run".to_string(),
            ));
        }
        if let Some(tool) = self.delegated(action) {
            return tool.call(arguments, context).await;
        }
        let task_id = match arguments.get("task_id").and_then(Value::as_str) {
            Some(id) => id
                .parse::<Uuid>()
                .map_err(|_| ToolError::InvalidArguments("invalid task_id".to_string()))?,
            None => context
                .task_id
                .as_deref()
                .ok_or_else(|| ToolError::InvalidArguments("missing task_id".to_string()))?
                .parse::<Uuid>()
                .map_err(|_| ToolError::InvalidArguments("invalid current task_id".to_string()))?,
        };
        match action {
            "create_child" => {
                let task = json!({
                    "workflow": parse_string(&arguments, "workflow")?,
                    "title": parse_string(&arguments, "title")?,
                    "description": parse_string(&arguments, "description")?,
                });
                let created = self
                    .client
                    .spawn_task_children(task_id, json!([task]), false)
                    .await
                    .map_err(|error| ToolError::Failed(error.to_string()))?;
                if self.single_child_only {
                    self.created_child.store(true, Ordering::SeqCst);
                }
                pretty(created)
            }
            "bind_issue" | "unbind_issue" => {
                let issues = Self::ids(&arguments, "issue_ids", "issue_id");
                let value = if action == "bind_issue" {
                    self.client.bind_task_relations(task_id, &issues, &[]).await
                } else {
                    self.client
                        .unbind_task_relations(task_id, &issues, &[])
                        .await
                }
                .map_err(|error| ToolError::Failed(error.to_string()))?;
                pretty(value)
            }
            "bind_comment" | "unbind_comment" => {
                let comments = Self::ids(&arguments, "comment_ids", "comment_id");
                let value = if action == "bind_comment" {
                    self.client
                        .bind_task_relations(task_id, &[], &comments)
                        .await
                } else {
                    self.client
                        .unbind_task_relations(task_id, &[], &comments)
                        .await
                }
                .map_err(|error| ToolError::Failed(error.to_string()))?;
                pretty(value)
            }
            other => Err(ToolError::InvalidArguments(format!(
                "unknown task action `{other}`"
            ))),
        }
    }
}

pub struct TaskAllowedOperationsTool {
    client: Arc<FoundryClient>,
}

impl TaskAllowedOperationsTool {
    pub fn new(client: Arc<FoundryClient>) -> Self {
        Self { client }
    }
}

#[async_trait]
impl Tool for TaskAllowedOperationsTool {
    fn definition(&self) -> ToolSpec {
        ToolSpec {
            name: "task_allowed_operations".to_string(),
            description: "List the operations the current account may send on a task.".to_string(),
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
        let operations = self
            .client
            .task_allowed_operations(task_id)
            .await
            .map_err(|error| ToolError::Failed(error.to_string()))?;
        pretty(operations)
    }
}

pub struct TaskOperationTool {
    client: Arc<FoundryClient>,
}

impl TaskOperationTool {
    pub fn new(client: Arc<FoundryClient>) -> Self {
        Self { client }
    }
}

#[async_trait]
impl Tool for TaskOperationTool {
    fn definition(&self) -> ToolSpec {
        ToolSpec {
            name: "task_operation".to_string(),
            description: "Send a stage-qualified task operation such as clarification:completed or content_review:approved.".to_string(),
            input_schema: json!({
                "type": "object",
                "required": ["task_id", "operation"],
                "properties": {
                    "task_id": { "type": "string", "format": "uuid" },
                    "operation": { "type": "string", "description": "Use the name returned by task_allowed_operations; it is already stage-qualified. The bare platform failure operation `failed` is qualified with the task stage for you." }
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
        let mut operation = parse_string(&arguments, "operation")?;
        if !operation.contains(':') {
            // The bare `failed` this tool accepted (and advertised in its error text) never
            // reached the domain: the HTTP entry answers 400 `invalid_operation` for an
            // operation without `stage:`, so a caller that sent `failed` - the issue-triage
            // prompt does exactly that - left the task untouched in `in_progress`. The stage is
            // read from the task and the platform failure operation is sent in its qualified
            // form, which is the only one the API accepts.
            if operation != "failed" {
                return Err(ToolError::InvalidArguments(
                    "operation must use the stage:operation form (see task_allowed_operations)"
                        .to_string(),
                ));
            }
            let stage = self
                .client
                .get_task(task_id)
                .await
                .map_err(|error| ToolError::Failed(error.to_string()))?
                .get("stage")
                .and_then(Value::as_str)
                .filter(|stage| !stage.is_empty())
                .map(str::to_string)
                .ok_or_else(|| {
                    ToolError::Failed(format!(
                        "task {task_id} has no stage; send the qualified operation instead"
                    ))
                })?;
            operation = format!("{stage}:failed");
        }
        // The model must not invent reusable keys: a repeated key from an
        // earlier visit to the same stage is treated as an idempotent no-op
        // and silently leaves the task stuck. Every attempt gets a fresh key.
        let key = Uuid::now_v7().to_string();
        self.client
            .send_task_operation(task_id, &operation, &key)
            .await
            .map_err(|error| ToolError::Failed(error.to_string()))?;
        Ok(ToolOutput::success(
            json!({
                "ok": true,
                "task_id": task_id,
                "operation": operation,
            })
            .to_string(),
        ))
    }
}

pub struct TaskCommentTool {
    client: Arc<FoundryClient>,
}

impl TaskCommentTool {
    pub fn new(client: Arc<FoundryClient>) -> Self {
        Self { client }
    }
}

#[async_trait]
impl Tool for TaskCommentTool {
    fn definition(&self) -> ToolSpec {
        ToolSpec {
            name: "task_comment".to_string(),
            description: "Add a comment to a task.".to_string(),
            input_schema: json!({
                "type": "object",
                "required": ["task_id", "body"],
                "properties": {
                    "task_id": { "type": "string", "format": "uuid" },
                    "body": { "type": "string" }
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
        let body = parse_string(&arguments, "body")?;
        let task = self
            .client
            .comment_task(task_id, &body)
            .await
            .map_err(|error| ToolError::Failed(error.to_string()))?;
        let comment_id = task
            .get("comments")
            .and_then(Value::as_array)
            .and_then(|comments| comments.last())
            .and_then(|comment| comment.get("id"))
            .cloned()
            .unwrap_or(Value::Null);
        Ok(ToolOutput::success(
            json!({
                "ok": true,
                "task_id": task_id,
                "comment_id": comment_id,
            })
            .to_string(),
        ))
    }
}

pub struct TaskHistoryTool {
    client: Arc<FoundryClient>,
}

impl TaskHistoryTool {
    pub fn new(client: Arc<FoundryClient>) -> Self {
        Self { client }
    }
}

#[async_trait]
impl Tool for TaskHistoryTool {
    fn definition(&self) -> ToolSpec {
        ToolSpec {
            name: "task_history".to_string(),
            description: "Read a task's operation history.".to_string(),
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
        let history = self
            .client
            .task_history(task_id)
            .await
            .map_err(|error| ToolError::Failed(error.to_string()))?;
        pretty(history)
    }
}

pub struct TaskAssignAgentTool {
    client: Arc<FoundryClient>,
}

impl TaskAssignAgentTool {
    pub fn new(client: Arc<FoundryClient>) -> Self {
        Self { client }
    }
}

#[async_trait]
impl Tool for TaskAssignAgentTool {
    fn definition(&self) -> ToolSpec {
        ToolSpec {
            name: "task_assign_agent".to_string(),
            description: "Assign an agent to a task role.".to_string(),
            input_schema: json!({
                "type": "object",
                "required": ["task_id", "role", "agent_definition_id"],
                "properties": {
                    "task_id": { "type": "string", "format": "uuid" },
                    "role": { "type": "string" },
                    "agent_definition_id": { "type": "string", "format": "uuid" }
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
        let role = parse_string(&arguments, "role")?;
        let agent_definition_id = parse_uuid(&arguments, "agent_definition_id")?;
        let result = self
            .client
            .assign_agent(task_id, &role, agent_definition_id)
            .await
            .map_err(|error| ToolError::Failed(error.to_string()))?;
        pretty(result)
    }
}

pub struct TaskAddLinkTool {
    client: Arc<FoundryClient>,
}

impl TaskAddLinkTool {
    pub fn new(client: Arc<FoundryClient>) -> Self {
        Self { client }
    }
}

#[async_trait]
impl Tool for TaskAddLinkTool {
    fn definition(&self) -> ToolSpec {
        ToolSpec {
            name: "task_add_link".to_string(),
            description: "Add a link from a task to an Issue, document or URL.".to_string(),
            input_schema: json!({
                "type": "object",
                "required": ["task_id", "kind", "title", "relation"],
                "properties": {
                    "task_id": { "type": "string", "format": "uuid" },
                    "kind": { "type": "string" },
                    "target_id": { "type": "string", "format": "uuid" },
                    "url": { "type": "string" },
                    "title": { "type": "string" },
                    "relation": { "type": "string" },
                    "active": { "type": "boolean", "description": "Make this Issue link the current handling task; previous handlers become history." },
                    "metadata": { "type": "object" }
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
        let mut body = arguments.clone();
        if let Some(object) = body.as_object_mut() {
            object.remove("task_id");
        }
        let link = self
            .client
            .add_task_link(task_id, body)
            .await
            .map_err(|error| ToolError::Failed(error.to_string()))?;
        pretty(link)
    }
}

fn optional_string(arguments: &Value, key: &str) -> Option<String> {
    arguments
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
}

fn parse_string(arguments: &Value, key: &str) -> Result<String, ToolError> {
    optional_string(arguments, key)
        .ok_or_else(|| ToolError::InvalidArguments(format!("missing {key}")))
}

fn parse_uuid(arguments: &Value, key: &str) -> Result<Uuid, ToolError> {
    parse_string(arguments, key)?
        .parse()
        .map_err(|_| ToolError::InvalidArguments(format!("invalid {key}")))
}

fn encode(value: &str) -> String {
    value
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
                (byte as char).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect()
}

fn pretty(value: Value) -> Result<ToolOutput, ToolError> {
    let content = serde_json::to_string_pretty(&value)
        .map_err(|error| ToolError::Failed(error.to_string()))?;
    // Lua fixed nodes read the structured value; the LLM still gets `content`.
    Ok(ToolOutput::success(content).with_structured(value))
}

pub struct TaskSpawnChildrenTool {
    client: Arc<FoundryClient>,
}

impl TaskSpawnChildrenTool {
    pub fn new(client: Arc<FoundryClient>) -> Self {
        Self { client }
    }
}

#[async_trait]
impl Tool for TaskSpawnChildrenTool {
    fn definition(&self) -> ToolSpec {
        ToolSpec {
            name: "task_spawn_children".to_string(),
            description: "Create child tasks under the current task. Set sequential=true to chain dependencies and run one child at a time."
                .to_string(),
            input_schema: json!({
                "type": "object",
                "required": ["task_id", "tasks"],
                "properties": {
                    "task_id": { "type": "string", "format": "uuid" },
                    "sequential": { "type": "boolean", "default": false },
                    "tasks": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "required": ["workflow", "title", "description"],
                            "properties": {
                                "workflow": { "type": "string" },
                                "title": { "type": "string" },
                                "description": { "type": "string" },
                                "depends_on": {
                                    "type": "array",
                                    "items": { "type": "integer", "minimum": 0 }
                                }
                            }
                        }
                    }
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
        let tasks = arguments
            .get("tasks")
            .cloned()
            .ok_or_else(|| ToolError::InvalidArguments("missing tasks".to_string()))?;
        let sequential = arguments
            .get("sequential")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let created = self
            .client
            .spawn_task_children(task_id, tasks, sequential)
            .await
            .map_err(|error| ToolError::Failed(error.to_string()))?;
        pretty(created)
    }
}

pub struct TaskChildrenTool {
    client: Arc<FoundryClient>,
}

impl TaskChildrenTool {
    pub fn new(client: Arc<FoundryClient>) -> Self {
        Self { client }
    }
}

#[async_trait]
impl Tool for TaskChildrenTool {
    fn definition(&self) -> ToolSpec {
        ToolSpec {
            name: "task_children".to_string(),
            description: "List the direct child tasks of a task, including each child's comments \
                          and relations (bound Issues and code comments). Set unfinished=true to \
                          return only pending/in_progress children. Defaults to the current task."
                .to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "task_id": { "type": "string", "format": "uuid" },
                    "unfinished": { "type": "boolean", "default": false }
                }
            }),
        }
    }

    async fn call(&self, arguments: Value, context: &ToolContext) -> Result<ToolOutput, ToolError> {
        let task_id = match arguments.get("task_id").and_then(Value::as_str) {
            Some(value) => value
                .parse::<Uuid>()
                .map_err(|_| ToolError::InvalidArguments("invalid task_id".to_string()))?,
            None => context
                .task_id
                .as_deref()
                .ok_or_else(|| ToolError::InvalidArguments("missing current task_id".to_string()))?
                .parse::<Uuid>()
                .map_err(|_| ToolError::InvalidArguments("invalid current task_id".to_string()))?,
        };
        // The task list is ordered oldest-first (`order by t.created_at`), so a page
        // limit truncates the *newest* children - exactly the round a verifier asks
        // about. The tool therefore asks for the complete list: every consumer
        // (`development_verifier`, `design_verifier`, `batch_verifier`) decides "is this
        // round done" from this answer, and a silently shortened list made them answer
        // about old, already-completed rounds. When the children do not fit one page the
        // tool fails instead of answering about a shortened list.
        let listed = self
            .client
            .list_tasks(
                None,
                &format!("parent_id={task_id}&limit={TASK_LIST_LIMIT}"),
            )
            .await
            .map_err(|error| ToolError::Failed(error.to_string()))?;
        if listed
            .as_array()
            .is_some_and(|rows| rows.len() as i64 >= TASK_LIST_LIMIT)
        {
            return Err(ToolError::Failed(format!(
                "task {task_id} has at least {TASK_LIST_LIMIT} children, which is more than \
                 one page; the list is oldest-first, so the newest ones may be missing"
            )));
        }
        let unfinished = arguments
            .get("unfinished")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mut children = Vec::new();
        for child in listed.as_array().cloned().unwrap_or_default() {
            if unfinished
                && !matches!(
                    child.get("state").and_then(Value::as_str),
                    Some("pending" | "in_progress")
                )
            {
                continue;
            }
            let Some(id) = child.get("id").and_then(Value::as_str) else {
                continue;
            };
            let id = id
                .parse::<Uuid>()
                .map_err(|_| ToolError::Failed(format!("invalid child task id {id}")))?;
            let mut task = self
                .client
                .get_task(id)
                .await
                .map_err(|error| ToolError::Failed(error.to_string()))?;
            // The same association read `task_get` performs; a planner that
            // lists unfinished children should not need one extra request per
            // child just to learn what those children already handle.
            if let Ok(relations) = self.client.task_relations(id).await
                && let Value::Object(map) = &mut task
            {
                map.insert("relations".to_string(), relations);
            }
            children.push(task);
        }
        pretty(Value::Array(children))
    }
}

/// How many tasks `task_children` asks for: one page, the largest the API serves
/// (`dto::TASK_LIST_MAX_LIMIT`). The list endpoint used to accept `i64::MAX` and read the
/// whole table; it now bounds `limit`. A parent with more children than one page is
/// reported as an error instead of being returned half-way, because every caller of this
/// tool takes `all(...)` over the answer.
const TASK_LIST_LIMIT: i64 = 1000;

pub struct TaskCreateFollowUpTool {
    client: Arc<FoundryClient>,
}

impl TaskCreateFollowUpTool {
    pub fn new(client: Arc<FoundryClient>) -> Self {
        Self { client }
    }
}

#[async_trait]
impl Tool for TaskCreateFollowUpTool {
    fn definition(&self) -> ToolSpec {
        ToolSpec {
            name: "task_create_follow_up".to_string(),
            description: "Create a design follow-up task under the project root and make it \
                          the Issue's active task."
                .to_string(),
            input_schema: json!({
                "type": "object",
                "required": ["task_id", "issue_id", "workflow", "title", "description"],
                "properties": {
                    "task_id": { "type": "string", "format": "uuid" },
                    "issue_id": { "type": "string", "format": "uuid" },
                    "workflow": {
                        "type": "string",
                        "enum": ["design_baseline", "design_correction", "design"]
                    },
                    "title": { "type": "string" },
                    "description": { "type": "string" },
                    "input": { "type": "object" }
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
        let issue_id = parse_uuid(&arguments, "issue_id")?;
        let workflow = parse_string(&arguments, "workflow")?;
        let title = parse_string(&arguments, "title")?;
        let description = parse_string(&arguments, "description")?;
        let input = arguments
            .get("input")
            .cloned()
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({}));
        let created = self
            .client
            .create_follow_up_task(task_id, issue_id, &workflow, &title, &description, input)
            .await
            .map_err(|error| ToolError::Failed(error.to_string()))?;
        pretty(created)
    }
}

pub struct TasksReadyListTool {
    client: Arc<FoundryClient>,
}

impl TasksReadyListTool {
    pub fn new(client: Arc<FoundryClient>) -> Self {
        Self { client }
    }
}

#[async_trait]
impl Tool for TasksReadyListTool {
    fn definition(&self) -> ToolSpec {
        ToolSpec {
            name: "tasks_ready_list".to_string(),
            description:
                "List Ready tasks with their active roles and the agent assigned to each role."
                    .to_string(),
            input_schema: json!({ "type": "object", "properties": {} }),
        }
    }

    async fn call(
        &self,
        _arguments: Value,
        context: &ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        let project_id = context
            .project_id
            .as_deref()
            .ok_or_else(|| ToolError::Failed("tasks_ready_list requires a project".to_string()))?
            .parse::<Uuid>()
            .map_err(|error| ToolError::Failed(error.to_string()))?;
        let tasks = self
            .client
            .ready_tasks(Some(project_id))
            .await
            .map_err(|error| ToolError::Failed(error.to_string()))?;
        pretty(tasks)
    }
}

pub struct TaskStartTool {
    client: Arc<FoundryClient>,
}

impl TaskStartTool {
    pub fn new(client: Arc<FoundryClient>) -> Self {
        Self { client }
    }
}

#[async_trait]
impl Tool for TaskStartTool {
    fn definition(&self) -> ToolSpec {
        ToolSpec {
            name: "task_start".to_string(),
            description:
                "Start a Ready task after its agent roles are assigned: Pending becomes InProgress."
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
        self.client
            .start_task(task_id)
            .await
            .map_err(|error| ToolError::Failed(error.to_string()))?;
        Ok(ToolOutput::success(format!("task {task_id} started")))
    }
}

pub struct TasksListTool {
    client: Arc<FoundryClient>,
}

impl TasksListTool {
    pub fn new(client: Arc<FoundryClient>) -> Self {
        Self { client }
    }
}

#[async_trait]
impl Tool for TasksListTool {
    fn definition(&self) -> ToolSpec {
        ToolSpec {
            name: "tasks_list".to_string(),
            description: "List tasks in the current project, optionally filtered.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "state": { "type": "string" },
                    "stage": { "type": "string" },
                    "dispatch_state": { "type": "string" },
                    "role": { "type": "string" },
                    "text": { "type": "string" },
                    "limit": { "type": "integer" }
                }
            }),
        }
    }

    async fn call(
        &self,
        arguments: Value,
        _context: &ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        let mut pairs = Vec::new();
        for key in ["state", "stage", "dispatch_state", "role", "text"] {
            if let Some(value) = optional_string(&arguments, key) {
                pairs.push(format!("{key}={}", encode(&value)));
            }
        }
        if let Some(limit) = arguments.get("limit").and_then(Value::as_u64) {
            pairs.push(format!("limit={limit}"));
        }
        let tasks = self
            .client
            .list_tasks(None, &pairs.join("&"))
            .await
            .map_err(|error| ToolError::Failed(error.to_string()))?;
        pretty(tasks)
    }
}

pub struct TaskBindActorTool {
    client: Arc<FoundryClient>,
}

impl TaskBindActorTool {
    pub fn new(client: Arc<FoundryClient>) -> Self {
        Self { client }
    }
}

#[async_trait]
impl Tool for TaskBindActorTool {
    fn definition(&self) -> ToolSpec {
        ToolSpec {
            name: "task_bind_actor".to_string(),
            description: "Bind an active human project member to a human task role. \
                          Agent accounts are rejected; use task_assign_agent for agent roles."
                .to_string(),
            input_schema: json!({
                "type": "object",
                "required": ["task_id", "role", "account_id"],
                "properties": {
                    "task_id": { "type": "string", "format": "uuid" },
                    "role": { "type": "string" },
                    "account_id": { "type": "string", "format": "uuid" }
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
        let role = parse_string(&arguments, "role")?;
        let account_id = parse_uuid(&arguments, "account_id")?;
        let result = self
            .client
            .bind_task_actor(task_id, &role, account_id)
            .await
            .map_err(|error| ToolError::Failed(error.to_string()))?;
        pretty(result)
    }
}
