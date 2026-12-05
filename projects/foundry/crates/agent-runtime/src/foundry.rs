//! Foundry HTTP client.
//!
//! Phase 1 uses Foundry's REST API directly. The runtime still treats these as
//! ordinary tools; the transport can later be replaced by MCP without changing
//! the agent loop.

use serde_json::Value;
use uuid::Uuid;

#[derive(Debug, thiserror::Error)]
pub enum FoundryError {
    #[error("http error: {0}")]
    Http(String),
    #[error("foundry returned {status}: {body}")]
    Status { status: u16, body: String },
    #[error("invalid json: {0}")]
    Json(String),
}

pub struct FoundryClient {
    base_url: String,
    token: String,
    project_id: String,
    http: reqwest::Client,
}

/// How long one Foundry request may take, and how long its connection may take to open.
const HTTP_TIMEOUT_SECONDS: u64 = 60;
const CONNECT_TIMEOUT_SECONDS: u64 = 10;

impl FoundryClient {
    pub fn new(
        base_url: impl Into<String>,
        token: impl Into<String>,
        project_id: impl Into<String>,
    ) -> Self {
        Self {
            base_url: base_url.into(),
            token: token.into(),
            project_id: project_id.into(),
            // A request that never answers used to leave the agent on this task for ever:
            // unlike a shell command (`CapsuleShell` ends one after five idle minutes),
            // `execute_task` awaits `runtime.run` with nothing bounding it, so one stuck
            // `task_comment` stopped the agent from taking any task, while its heartbeat kept
            // the process looking healthy. Both waits are bounded, and a timeout is an error
            // the caller already handles.
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(HTTP_TIMEOUT_SECONDS))
                .connect_timeout(std::time::Duration::from_secs(CONNECT_TIMEOUT_SECONDS))
                .build()
                .unwrap_or_else(|_| reqwest::Client::new()),
        }
    }

    pub async fn get_project(&self) -> Result<Value, FoundryError> {
        self.get(&format!(
            "{}/api/v1/projects/{}",
            self.base_url.trim_end_matches('/'),
            self.project_id
        ))
        .await
    }

    /// Agent definitions visible in this project.
    ///
    /// agentd uses this instead of reading `agent_definitions` itself: the
    /// control plane owns the definition and hands out the agent's copy.
    pub async fn project_agents(&self) -> Result<Value, FoundryError> {
        self.get(&format!(
            "{}/api/v1/agent-dispatch/agents?project_id={}",
            self.base_url.trim_end_matches('/'),
            self.project_id
        ))
        .await
    }

    /// One agent definition by id. An agent account may read its own.
    pub async fn agent_definition(&self, id: Uuid) -> Result<Value, FoundryError> {
        self.get(&format!(
            "{}/api/v1/agent-dispatch/agents/{id}",
            self.base_url.trim_end_matches('/')
        ))
        .await
    }

    /// One pinned workflow definition from the control plane.
    pub async fn workflow_definition(&self, id: &str, version: u32) -> Result<Value, FoundryError> {
        self.get(&format!(
            "{}/api/v1/agent-dispatch/workflows/{}?version={version}",
            self.base_url.trim_end_matches('/'),
            id
        ))
        .await
    }

    pub async fn code_tree(
        &self,
        task_id: Uuid,
        path: &str,
        reference: Option<&str>,
        recursive: bool,
    ) -> Result<Value, FoundryError> {
        let mut url = format!(
            "{}/api/v1/tasks/{task_id}/code/tree?path={}",
            self.base_url.trim_end_matches('/'),
            encode_component(path)
        );
        if let Some(reference) = reference.filter(|value| !value.is_empty()) {
            url.push_str(&format!("&revision={}", encode_component(reference)));
        }
        if recursive {
            url.push_str("&recursive=true");
        }
        self.get(&url).await
    }

    pub async fn code_file(
        &self,
        task_id: Uuid,
        path: &str,
        reference: Option<&str>,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> Result<Value, FoundryError> {
        let mut url = format!(
            "{}/api/v1/tasks/{task_id}/code/file?path={}",
            self.base_url.trim_end_matches('/'),
            encode_component(path)
        );
        if let Some(reference) = reference.filter(|value| !value.is_empty()) {
            url.push_str(&format!("&revision={}", encode_component(reference)));
        }
        if let Some(offset) = offset {
            url.push_str(&format!("&offset={offset}"));
        }
        if let Some(limit) = limit {
            url.push_str(&format!("&limit={limit}"));
        }
        self.get(&url).await
    }

    pub async fn code_files(
        &self,
        task_id: Uuid,
        level: u8,
        revision: Option<&str>,
    ) -> Result<Value, FoundryError> {
        let mut url = format!(
            "{}/api/v1/tasks/{task_id}/code/files?level={level}",
            self.base_url.trim_end_matches('/')
        );
        if let Some(revision) = revision.filter(|value| !value.is_empty()) {
            url.push_str(&format!("&revision={}", encode_component(revision)));
        }
        self.get(&url).await
    }

    pub async fn award_code_scores(
        &self,
        task_id: Uuid,
        level: u8,
        revision: &str,
        files: &[(String, String)],
    ) -> Result<Value, FoundryError> {
        let files: Vec<Value> = files
            .iter()
            .map(|(path, blob_sha)| serde_json::json!({ "path": path, "blob_sha": blob_sha }))
            .collect();
        self.post(
            &format!(
                "{}/api/v1/tasks/{task_id}/code/scores",
                self.base_url.trim_end_matches('/')
            ),
            serde_json::json!({ "level": level, "revision": revision, "files": files }),
            None,
        )
        .await
    }

    pub async fn prune_code_scores(
        &self,
        task_id: Uuid,
        revision: &str,
    ) -> Result<Value, FoundryError> {
        self.post(
            &format!(
                "{}/api/v1/tasks/{task_id}/code/scores/prune?revision={}",
                self.base_url.trim_end_matches('/'),
                encode_component(revision)
            ),
            serde_json::json!({}),
            None,
        )
        .await
    }

    pub async fn code_diff(
        &self,
        task_id: Uuid,
        from: &str,
        to: &str,
    ) -> Result<Value, FoundryError> {
        let url = format!(
            "{}/api/v1/tasks/{task_id}/code/diff?from={}&to={}",
            self.base_url.trim_end_matches('/'),
            encode_component(from),
            encode_component(to)
        );
        self.get(&url).await
    }

    pub async fn code_comments(
        &self,
        task_id: Uuid,
        path: Option<&str>,
        branch: Option<&str>,
        state: Option<&str>,
        scope: Option<&str>,
    ) -> Result<Value, FoundryError> {
        let mut url = format!(
            "{}/api/v1/tasks/{task_id}/code/comments",
            self.base_url.trim_end_matches('/')
        );
        let mut separator = '?';
        if let Some(path) = path.filter(|value| !value.is_empty()) {
            url.push_str(&format!("{separator}path={}", encode_component(path)));
            separator = '&';
        }
        if let Some(branch) = branch.filter(|value| !value.is_empty()) {
            url.push_str(&format!("{separator}branch={}", encode_component(branch)));
            separator = '&';
        }
        if let Some(state) = state.filter(|value| !value.is_empty()) {
            url.push_str(&format!("{separator}state={}", encode_component(state)));
            separator = '&';
        }
        if let Some(scope) = scope.filter(|value| !value.is_empty()) {
            url.push_str(&format!("{separator}scope={}", encode_component(scope)));
        }
        self.get(&url).await
    }

    /// Comments on one branch of the whole project. A comment belongs to a
    /// branch, not to a task.
    pub async fn project_code_comments(
        &self,
        revision: &str,
        path: Option<&str>,
        state: Option<&str>,
        scope: Option<&str>,
    ) -> Result<Value, FoundryError> {
        let mut url = format!(
            "{}/api/v1/projects/{}/code/comments?revision={}",
            self.base_url.trim_end_matches('/'),
            self.project_id,
            encode_component(revision)
        );
        if let Some(path) = path.filter(|value| !value.is_empty()) {
            url.push_str(&format!("&path={}", encode_component(path)));
        }
        if let Some(state) = state.filter(|value| !value.is_empty()) {
            url.push_str(&format!("&state={}", encode_component(state)));
        }
        if let Some(scope) = scope.filter(|value| !value.is_empty()) {
            url.push_str(&format!("&scope={}", encode_component(scope)));
        }
        self.get(&url).await
    }

    pub async fn code_comment(
        &self,
        task_id: Uuid,
        path: &str,
        line: u32,
        body: &str,
        revision: &str,
    ) -> Result<Value, FoundryError> {
        self.post(
            &format!(
                "{}/api/v1/tasks/{task_id}/code/comments",
                self.base_url.trim_end_matches('/')
            ),
            serde_json::json!({
                "path": path,
                "line": line,
                "body": body,
                "revision": revision,
            }),
            None,
        )
        .await
    }

    pub async fn code_reply(
        &self,
        task_id: Uuid,
        comment_id: Uuid,
        body: &str,
    ) -> Result<Value, FoundryError> {
        self.post(
            &format!(
                "{}/api/v1/tasks/{task_id}/code/comments/{comment_id}/replies",
                self.base_url.trim_end_matches('/')
            ),
            serde_json::json!({ "body": body }),
            None,
        )
        .await
    }

    pub async fn code_resolve(
        &self,
        task_id: Uuid,
        comment_id: Uuid,
    ) -> Result<Value, FoundryError> {
        self.post(
            &format!(
                "{}/api/v1/tasks/{task_id}/code/comments/{comment_id}/resolve",
                self.base_url.trim_end_matches('/')
            ),
            serde_json::json!({}),
            None,
        )
        .await
    }

    pub async fn code_close(&self, task_id: Uuid, comment_id: Uuid) -> Result<Value, FoundryError> {
        self.post(
            &format!(
                "{}/api/v1/tasks/{task_id}/code/comments/{comment_id}/close",
                self.base_url.trim_end_matches('/')
            ),
            serde_json::json!({}),
            None,
        )
        .await
    }

    pub async fn code_reopen(
        &self,
        task_id: Uuid,
        comment_id: Uuid,
    ) -> Result<Value, FoundryError> {
        self.post(
            &format!(
                "{}/api/v1/tasks/{task_id}/code/comments/{comment_id}/reopen",
                self.base_url.trim_end_matches('/')
            ),
            serde_json::json!({}),
            None,
        )
        .await
    }

    pub async fn get_project_quality(&self, include_changes: bool) -> Result<Value, FoundryError> {
        self.get(&format!(
            "{}/api/v1/projects/{}/quality?include_changes={include_changes}",
            self.base_url.trim_end_matches('/'),
            self.project_id
        ))
        .await
    }

    pub async fn raise_project_quality(
        &self,
        stage: &str,
        level: u8,
        source: &str,
        evidence: &str,
    ) -> Result<Value, FoundryError> {
        self.post(
            &format!(
                "{}/api/v1/projects/{}/quality",
                self.base_url.trim_end_matches('/'),
                self.project_id
            ),
            serde_json::json!({
                "stage": stage,
                "level": level,
                "source": source,
                "evidence": evidence,
            }),
            None,
        )
        .await
    }

    pub async fn set_project_quality(
        &self,
        stage: &str,
        level: u8,
        source: &str,
        evidence: &str,
    ) -> Result<Value, FoundryError> {
        self.post(
            &format!(
                "{}/api/v1/projects/{}/quality",
                self.base_url.trim_end_matches('/'),
                self.project_id
            ),
            serde_json::json!({
                "stage": stage,
                "level": level,
                "source": source,
                "evidence": evidence,
                "allow_decrease": true,
            }),
            None,
        )
        .await
    }

    pub async fn list_task_links(&self, task_id: Uuid) -> Result<Value, FoundryError> {
        self.get_scoped(
            &format!(
                "{}/api/v1/tasks/{task_id}/links",
                self.base_url.trim_end_matches('/')
            ),
            None,
        )
        .await
    }

    pub async fn list_issues(&self) -> Result<Value, FoundryError> {
        self.get(&format!(
            "{}/api/v1/issues",
            self.base_url.trim_end_matches('/')
        ))
        .await
    }

    /// The Issues waiting in one work pool.
    ///
    /// The filter is the server's (`GET /api/v1/issues?status=pooled&pool=…`), so the answer is
    /// bounded by the pool instead of the project's whole Issue history. `limit` is the server's
    /// maximum list size: a pool larger than that is one page, the same bound every other list
    /// path has.
    pub async fn list_pooled_issues(&self, pool: &str) -> Result<Value, FoundryError> {
        self.get(&format!(
            "{}/api/v1/issues?status=pooled&pool={pool}&limit=200",
            self.base_url.trim_end_matches('/')
        ))
        .await
    }

    pub async fn issue_triage_batch(&self) -> Result<Value, FoundryError> {
        self.get(&format!(
            "{}/api/v1/issues/triage-batch",
            self.base_url.trim_end_matches('/')
        ))
        .await
    }

    pub async fn list_triggers(&self) -> Result<Value, FoundryError> {
        self.get(&format!(
            "{}/api/v1/projects/{}/triggers",
            self.base_url.trim_end_matches('/'),
            self.project_id
        ))
        .await
    }

    pub async fn create_trigger(&self, body: Value) -> Result<Value, FoundryError> {
        self.post(
            &format!(
                "{}/api/v1/projects/{}/triggers",
                self.base_url.trim_end_matches('/'),
                self.project_id
            ),
            body,
            None,
        )
        .await
    }

    pub async fn set_issue_triage(
        &self,
        issue_id: Uuid,
        body: Value,
    ) -> Result<Value, FoundryError> {
        self.post(
            &format!(
                "{}/api/v1/issues/{issue_id}/triage",
                self.base_url.trim_end_matches('/')
            ),
            body,
            None,
        )
        .await
    }

    pub async fn create_issue(&self, body: Value) -> Result<Value, FoundryError> {
        self.post(
            &format!("{}/api/v1/issues", self.base_url.trim_end_matches('/')),
            body,
            None,
        )
        .await
    }

    pub async fn transition_issue(
        &self,
        issue_id: Uuid,
        to: &str,
        resolution: Option<&str>,
        duplicate_of: Option<Uuid>,
        pool: Option<&str>,
    ) -> Result<Value, FoundryError> {
        self.post(
            &format!(
                "{}/api/v1/issues/{issue_id}/transitions",
                self.base_url.trim_end_matches('/')
            ),
            serde_json::json!({
                "to": to,
                "resolution": resolution,
                "duplicate_of": duplicate_of,
                "pool": pool,
            }),
            None,
        )
        .await
    }

    pub async fn get_issue(&self, issue_id: Uuid) -> Result<Value, FoundryError> {
        self.get(&format!(
            "{}/api/v1/issues/{issue_id}",
            self.base_url.trim_end_matches('/')
        ))
        .await
    }

    pub async fn comment_issue(
        &self,
        issue_id: Uuid,
        body: impl Into<String>,
        internal: bool,
    ) -> Result<Value, FoundryError> {
        self.post(
            &format!(
                "{}/api/v1/issues/{issue_id}/comments",
                self.base_url.trim_end_matches('/')
            ),
            serde_json::json!({ "body": body.into(), "internal": internal }),
            None,
        )
        .await
    }

    pub async fn dispatch_agents(&self, project_id: Option<Uuid>) -> Result<Value, FoundryError> {
        let mut url = format!(
            "{}/api/v1/agent-dispatch/agents",
            self.base_url.trim_end_matches('/')
        );
        if let Some(project_id) = project_id {
            url.push_str(&format!("?project_id={project_id}"));
        }
        self.get(&url).await
    }

    pub async fn assign_agent(
        &self,
        task_id: Uuid,
        role: &str,
        agent_definition_id: Uuid,
    ) -> Result<Value, FoundryError> {
        self.post(
            &format!(
                "{}/api/v1/agent-dispatch/assign",
                self.base_url.trim_end_matches('/')
            ),
            serde_json::json!({
                "task_id": task_id,
                "role": role,
                "agent_definition_id": agent_definition_id,
            }),
            None,
        )
        .await
    }

    pub async fn ready_tasks(&self, project_id: Option<Uuid>) -> Result<Value, FoundryError> {
        let mut url = format!(
            "{}/api/v1/agent-dispatch/tasks",
            self.base_url.trim_end_matches('/')
        );
        if let Some(project_id) = project_id {
            url.push_str(&format!("?project_id={project_id}"));
        }
        self.get(&url).await
    }

    pub async fn start_task(&self, task_id: Uuid) -> Result<Value, FoundryError> {
        self.post_scoped(
            &format!(
                "{}/api/v1/tasks/{task_id}/start",
                self.base_url.trim_end_matches('/')
            ),
            serde_json::json!({}),
            None,
            None,
        )
        .await
    }

    pub async fn list_tasks(
        &self,
        project: Option<&str>,
        query: &str,
    ) -> Result<Value, FoundryError> {
        let mut url = format!("{}/api/v1/tasks", self.base_url.trim_end_matches('/'));
        if !query.is_empty() {
            url.push('?');
            url.push_str(query);
        }
        self.get_scoped(&url, project).await
    }

    pub async fn get_task(&self, task_id: Uuid) -> Result<Value, FoundryError> {
        self.get_scoped(
            &format!(
                "{}/api/v1/tasks/{task_id}",
                self.base_url.trim_end_matches('/')
            ),
            None,
        )
        .await
    }

    pub async fn task_relations(&self, task_id: Uuid) -> Result<Value, FoundryError> {
        self.get_scoped(
            &format!(
                "{}/api/v1/tasks/{task_id}/relations",
                self.base_url.trim_end_matches('/')
            ),
            None,
        )
        .await
    }

    pub async fn bind_task_relations(
        &self,
        task_id: Uuid,
        issues: &[Uuid],
        comments: &[Uuid],
    ) -> Result<Value, FoundryError> {
        self.post(
            &format!(
                "{}/api/v1/tasks/{task_id}/bind",
                self.base_url.trim_end_matches('/')
            ),
            serde_json::json!({ "issues": issues, "comments": comments }),
            None,
        )
        .await
    }

    pub async fn unbind_task_relations(
        &self,
        task_id: Uuid,
        issues: &[Uuid],
        comments: &[Uuid],
    ) -> Result<Value, FoundryError> {
        self.post(
            &format!(
                "{}/api/v1/tasks/{task_id}/unbind",
                self.base_url.trim_end_matches('/')
            ),
            serde_json::json!({ "issues": issues, "comments": comments }),
            None,
        )
        .await
    }

    pub async fn task_allowed_operations(&self, task_id: Uuid) -> Result<Value, FoundryError> {
        self.get_scoped(
            &format!(
                "{}/api/v1/tasks/{task_id}/allowed-operations",
                self.base_url.trim_end_matches('/')
            ),
            None,
        )
        .await
    }

    pub async fn agent_credentials(&self, task_id: Uuid) -> Result<Value, FoundryError> {
        self.post_scoped(
            &format!(
                "{}/api/v1/agent/credentials",
                self.base_url.trim_end_matches('/')
            ),
            serde_json::json!({ "task_id": task_id }),
            None,
            None,
        )
        .await
    }

    /// The agent account's Arche SSH key. It belongs to the agent, not to a
    /// task, and is installed once when the shell starts.
    pub async fn agent_arche_credential(&self, definition_id: Uuid) -> Result<Value, FoundryError> {
        self.post_scoped(
            &format!(
                "{}/api/v1/agent/arche-credential",
                self.base_url.trim_end_matches('/')
            ),
            serde_json::json!({ "definition_id": definition_id }),
            None,
            None,
        )
        .await
    }

    pub async fn agent_git_credential(&self, definition_id: Uuid) -> Result<Value, FoundryError> {
        self.post_scoped(
            &format!(
                "{}/api/v1/agent/git-credential",
                self.base_url.trim_end_matches('/')
            ),
            serde_json::json!({ "definition_id": definition_id }),
            None,
            None,
        )
        .await
    }

    pub async fn send_task_operation(
        &self,
        task_id: Uuid,
        operation: &str,
        idempotency_key: &str,
    ) -> Result<Value, FoundryError> {
        self.post_scoped(
            &format!(
                "{}/api/v1/tasks/{task_id}/operations",
                self.base_url.trim_end_matches('/')
            ),
            serde_json::json!({
                "operation": operation,
                "idempotency_key": idempotency_key,
            }),
            None,
            None,
        )
        .await
    }

    pub async fn comment_task(&self, task_id: Uuid, body: &str) -> Result<Value, FoundryError> {
        self.post_scoped(
            &format!(
                "{}/api/v1/tasks/{task_id}/comments",
                self.base_url.trim_end_matches('/')
            ),
            serde_json::json!({ "body": body }),
            None,
            None,
        )
        .await
    }

    pub async fn bind_task_actor(
        &self,
        task_id: Uuid,
        role: &str,
        account_id: Uuid,
    ) -> Result<Value, FoundryError> {
        self.post(
            &format!(
                "{}/api/v1/tasks/{task_id}/actors",
                self.base_url.trim_end_matches('/')
            ),
            serde_json::json!({ "role": role, "account_id": account_id }),
            None,
        )
        .await
    }

    pub async fn spawn_task_children(
        &self,
        task_id: Uuid,
        tasks: Value,
        sequential: bool,
    ) -> Result<Value, FoundryError> {
        self.post(
            &format!(
                "{}/api/v1/tasks/{task_id}/children",
                self.base_url.trim_end_matches('/')
            ),
            serde_json::json!({ "tasks": tasks, "sequential": sequential }),
            None,
        )
        .await
    }

    pub async fn retry_task(&self, task_id: Uuid) -> Result<Value, FoundryError> {
        self.post(
            &format!(
                "{}/api/v1/tasks/{task_id}/retry",
                self.base_url.trim_end_matches('/')
            ),
            serde_json::json!({}),
            None,
        )
        .await
    }

    pub async fn create_follow_up_task(
        &self,
        task_id: Uuid,
        issue_id: Uuid,
        workflow: &str,
        title: &str,
        description: &str,
        input: Value,
    ) -> Result<Value, FoundryError> {
        self.post(
            &format!(
                "{}/api/v1/tasks/{task_id}/follow-up",
                self.base_url.trim_end_matches('/')
            ),
            serde_json::json!({
                "issue_id": issue_id,
                "workflow": workflow,
                "title": title,
                "description": description,
                "input": input,
            }),
            None,
        )
        .await
    }

    pub async fn create_merge_request_for_task(
        &self,
        task_id: Uuid,
        body: Value,
    ) -> Result<Value, FoundryError> {
        self.post(
            &format!(
                "{}/api/v1/tasks/{task_id}/merge-requests",
                self.base_url.trim_end_matches('/')
            ),
            body,
            None,
        )
        .await
    }

    pub async fn get_merge_request_for_task(&self, task_id: Uuid) -> Result<Value, FoundryError> {
        self.get(&format!(
            "{}/api/v1/tasks/{task_id}/merge-request",
            self.base_url.trim_end_matches('/')
        ))
        .await
    }

    pub async fn merge_merge_request(&self, merge_request_id: Uuid) -> Result<Value, FoundryError> {
        self.post(
            &format!(
                "{}/api/v1/projects/{}/merge-requests/{merge_request_id}/merge",
                self.base_url.trim_end_matches('/'),
                self.project_id
            ),
            Value::Object(Default::default()),
            None,
        )
        .await
    }

    pub async fn create_git_merge_request(&self, body: Value) -> Result<Value, FoundryError> {
        self.post(
            &format!(
                "{}/api/v1/projects/{}/git-merge-requests",
                self.base_url.trim_end_matches('/'),
                self.project_id
            ),
            body,
            None,
        )
        .await
    }

    pub async fn get_git_merge_request(&self, id: Uuid) -> Result<Value, FoundryError> {
        self.get(&format!(
            "{}/api/v1/projects/{}/git-merge-requests/{id}",
            self.base_url.trim_end_matches('/'),
            self.project_id
        ))
        .await
    }

    pub async fn git_merge_request_revisions(&self, id: Uuid) -> Result<Value, FoundryError> {
        self.get(&format!(
            "{}/api/v1/projects/{}/git-merge-requests/{id}/revisions",
            self.base_url.trim_end_matches('/'),
            self.project_id
        ))
        .await
    }

    pub async fn list_git_merge_requests(&self) -> Result<Value, FoundryError> {
        self.get(&format!(
            "{}/api/v1/projects/{}/git-merge-requests",
            self.base_url.trim_end_matches('/'),
            self.project_id
        ))
        .await
    }

    /// The open merge request of one task, answered by the server.
    ///
    /// `get_for_task` used to download the project's whole list and search it for `task_id`
    /// in memory, on every review round. The list only grows (a task keeps its merged
    /// requests), so the cost of starting a review was the project's delivery history.
    pub async fn find_git_merge_request_for_task(
        &self,
        task_id: Uuid,
    ) -> Result<Value, FoundryError> {
        self.get(&format!(
            "{}/api/v1/projects/{}/git-merge-requests?task_id={task_id}",
            self.base_url.trim_end_matches('/'),
            self.project_id
        ))
        .await
    }

    pub async fn update_git_merge_request_head(
        &self,
        id: Uuid,
        body: Value,
    ) -> Result<Value, FoundryError> {
        self.post(
            &format!(
                "{}/api/v1/projects/{}/git-merge-requests/{id}/head",
                self.base_url.trim_end_matches('/'),
                self.project_id
            ),
            body,
            None,
        )
        .await
    }

    pub async fn create_git_merge_request_check(
        &self,
        id: Uuid,
        body: Value,
    ) -> Result<Value, FoundryError> {
        self.post(
            &format!(
                "{}/api/v1/projects/{}/git-merge-requests/{id}/checks",
                self.base_url.trim_end_matches('/'),
                self.project_id
            ),
            body,
            None,
        )
        .await
    }

    pub async fn set_git_merge_request_diff(
        &self,
        id: Uuid,
        body: Value,
    ) -> Result<Value, FoundryError> {
        self.post(
            &format!(
                "{}/api/v1/projects/{}/git-merge-requests/{id}/diff",
                self.base_url.trim_end_matches('/'),
                self.project_id
            ),
            body,
            None,
        )
        .await
    }

    pub async fn approve_git_merge_request(&self, id: Uuid) -> Result<Value, FoundryError> {
        self.post(
            &format!(
                "{}/api/v1/projects/{}/git-merge-requests/{id}/approve",
                self.base_url.trim_end_matches('/'),
                self.project_id
            ),
            Value::Object(Default::default()),
            None,
        )
        .await
    }

    pub async fn merge_git_merge_request(
        &self,
        id: Uuid,
        body: Value,
    ) -> Result<Value, FoundryError> {
        self.post(
            &format!(
                "{}/api/v1/projects/{}/git-merge-requests/{id}/merge",
                self.base_url.trim_end_matches('/'),
                self.project_id
            ),
            body,
            None,
        )
        .await
    }

    pub async fn list_git_review_threads(&self, id: Uuid) -> Result<Value, FoundryError> {
        self.get(&format!(
            "{}/api/v1/projects/{}/git-merge-requests/{id}/threads",
            self.base_url.trim_end_matches('/'),
            self.project_id
        ))
        .await
    }

    pub async fn create_git_review_thread(
        &self,
        id: Uuid,
        body: Value,
    ) -> Result<Value, FoundryError> {
        self.post(
            &format!(
                "{}/api/v1/projects/{}/git-merge-requests/{id}/threads",
                self.base_url.trim_end_matches('/'),
                self.project_id
            ),
            body,
            None,
        )
        .await
    }

    pub async fn reply_git_review_thread(
        &self,
        id: Uuid,
        thread_id: Uuid,
        body: Value,
    ) -> Result<Value, FoundryError> {
        self.post(
            &format!(
                "{}/api/v1/projects/{}/git-merge-requests/{id}/threads/{thread_id}/comments",
                self.base_url.trim_end_matches('/'),
                self.project_id
            ),
            body,
            None,
        )
        .await
    }

    pub async fn resolve_git_review_thread(
        &self,
        id: Uuid,
        thread_id: Uuid,
        body: Value,
    ) -> Result<Value, FoundryError> {
        self.post(
            &format!(
                "{}/api/v1/projects/{}/git-merge-requests/{id}/threads/{thread_id}/resolve",
                self.base_url.trim_end_matches('/'),
                self.project_id
            ),
            body,
            None,
        )
        .await
    }

    pub async fn delete_arche_branch(&self, branch: &str) -> Result<Value, FoundryError> {
        self.post(
            &format!(
                "{}/api/v1/projects/{}/arche/branches/delete",
                self.base_url.trim_end_matches('/'),
                self.project_id
            ),
            serde_json::json!({ "branch": branch }),
            None,
        )
        .await
    }

    pub async fn task_history(&self, task_id: Uuid) -> Result<Value, FoundryError> {
        self.get_scoped(
            &format!(
                "{}/api/v1/tasks/{task_id}/history",
                self.base_url.trim_end_matches('/')
            ),
            None,
        )
        .await
    }

    pub async fn add_task_link(&self, task_id: Uuid, body: Value) -> Result<Value, FoundryError> {
        self.post_scoped(
            &format!(
                "{}/api/v1/tasks/{task_id}/links",
                self.base_url.trim_end_matches('/')
            ),
            body,
            None,
            None,
        )
        .await
    }

    pub async fn remove_task_link(
        &self,
        task_id: Uuid,
        link_id: Uuid,
    ) -> Result<Value, FoundryError> {
        self.delete_scoped(
            &format!(
                "{}/api/v1/tasks/{task_id}/links/{link_id}",
                self.base_url.trim_end_matches('/')
            ),
            None,
        )
        .await
    }

    async fn get(&self, url: &str) -> Result<Value, FoundryError> {
        self.get_scoped(url, None).await
    }

    async fn get_scoped(&self, url: &str, project: Option<&str>) -> Result<Value, FoundryError> {
        let mut request = self.http.get(url).bearer_auth(&self.token);
        let project = project.unwrap_or(self.project_id.as_str());
        if !project.is_empty() {
            request = request.header("X-Foundry-Project", project);
        }
        let response = request
            .send()
            .await
            .map_err(|error| FoundryError::Http(error.to_string()))?;
        parse_response(response).await
    }

    async fn post(
        &self,
        url: &str,
        body: Value,
        expected_revision: Option<u64>,
    ) -> Result<Value, FoundryError> {
        self.post_scoped(url, body, expected_revision, None).await
    }

    async fn post_scoped(
        &self,
        url: &str,
        body: Value,
        expected_revision: Option<u64>,
        project: Option<&str>,
    ) -> Result<Value, FoundryError> {
        let mut request = self.http.post(url).bearer_auth(&self.token).json(&body);
        let project = project.unwrap_or(self.project_id.as_str());
        if !project.is_empty() {
            request = request.header("X-Foundry-Project", project);
        }
        if let Some(revision) = expected_revision {
            request = request.header("If-Match", format!("\"{revision}\""));
        }
        let response = request
            .send()
            .await
            .map_err(|error| FoundryError::Http(error.to_string()))?;
        parse_response(response).await
    }

    async fn delete_scoped(&self, url: &str, project: Option<&str>) -> Result<Value, FoundryError> {
        let mut request = self.http.delete(url).bearer_auth(&self.token);
        let project = project.unwrap_or(self.project_id.as_str());
        if !project.is_empty() {
            request = request.header("X-Foundry-Project", project);
        }
        let response = request
            .send()
            .await
            .map_err(|error| FoundryError::Http(error.to_string()))?;
        parse_response(response).await
    }
}

fn encode_component(value: &str) -> String {
    let mut encoded = String::new();
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                encoded.push(byte as char)
            }
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    encoded
}

async fn parse_response(response: reqwest::Response) -> Result<Value, FoundryError> {
    let status = response.status();
    let text = response
        .text()
        .await
        .map_err(|error| FoundryError::Http(error.to_string()))?;
    if !status.is_success() {
        return Err(FoundryError::Status {
            status: status.as_u16(),
            body: text,
        });
    }
    if text.trim().is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_str(&text).map_err(|error| FoundryError::Json(error.to_string()))
}
