//! Code quality reviewer agents.
//!
//! Each reviewer reads the task's Git merge request, writes anchored comments
//! through the `git_merge_request` tool, and lets a deterministic gate decide
//! whether the round is rejected or continues.

use crate::quality_gate::{QualityGate, QualityReviewOutcome};
use crate::quality_stage::{StageSpec, review_stage};
use crate::{AgentRunRequest, RunError, RunResult};
use async_trait::async_trait;
use graph_agent::{
    Agent, Context, Graph, GraphError, LlmConfig, LlmNode, LlmParams, LlmRuntime, ModelGateway,
    ModelProfileRef, Node, NodeError, PromptTemplate, SkillError, SkillRegistry, ToolRegistry,
    TransitionIndex,
};
use serde_json::{Value, json};
use std::sync::Arc;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

const PREPARE_NODE: &str = "code_mr_prepare";
const SNAPSHOT_NODE: &str = "code_threads_snapshot";
const REVIEW_NODE: &str = "code_review";
const GATE_NODE: &str = "code_quality_gate";
const DONE_EXIT: &str = "done";
const FAILED_EXIT: &str = "failed";

pub const SPEC: StageSpec = StageSpec {
    workflow: "code_develop",
    quality_stage: "code",
    branch_prefix: "code/",
    checks: &[],
    comment_target: None,
    pool: "development",
    next_pool: Some("tests"),
    label: "代码开发",
    next_label: "集成测试",
    next_description: "代码开发已经提交，请开始集成测试。",
};

pub async fn run_finalize(
    tools: Arc<ToolRegistry>,
    request: AgentRunRequest,
) -> Result<RunResult, RunError> {
    crate::quality_stage::run_finalize(&SPEC, tools, request).await
}

pub struct CodeReviewAgent {
    graph: Graph,
}

impl CodeReviewAgent {
    pub fn new(
        level: u8,
        system: PromptTemplate,
        user: PromptTemplate,
    ) -> Result<Self, GraphError> {
        let graph = Graph::builder(format!("code-develop-{}", review_stage(level)))
            .entry(PREPARE_NODE)
            .exit(DONE_EXIT)
            .exit(FAILED_EXIT)
            .node(PREPARE_NODE, CodeMergeRequestPrepareNode)
            .node(SNAPSHOT_NODE, ThreadSnapshotNode)
            .llm_node(REVIEW_NODE, PromptNode { system, user })
            .node(
                GATE_NODE,
                CodeQualityGateNode {
                    stage: review_stage(level),
                    reviewer_index: level,
                },
            )
            .edge(PREPARE_NODE, 0, SNAPSHOT_NODE)
            .edge(PREPARE_NODE, 1, FAILED_EXIT)
            .edge(SNAPSHOT_NODE, 0, REVIEW_NODE)
            .edge(SNAPSHOT_NODE, 1, FAILED_EXIT)
            .edge(REVIEW_NODE, 0, GATE_NODE)
            .edge(GATE_NODE, 0, DONE_EXIT)
            .edge(GATE_NODE, 1, FAILED_EXIT)
            .build()?;
        Ok(Self { graph })
    }

    pub fn graph(&self) -> &Graph {
        &self.graph
    }
}

/// Run one review round, and make a round that could not run visible.
///
/// Every failure of the graph - no merge request for the task yet, a thread snapshot that
/// cannot be read, a quality level the gate cannot fetch - ends as `Err`, and the caller only
/// logged it (`services/agentd`). Nothing else looked at the task: it stayed `in_progress` in
/// its `review_lN` stage, no comment was written, no `{stage}:failed` was sent, and the scan
/// that decides what to run next de-duplicates on stage/state/comments - all unchanged - so
/// the round was never retried and nobody saw why. The failure is reported on the task and as
/// the platform-level `failed` operation, the way `quality_stage::run_finalize` and
/// `requirements_analysis` report theirs.
pub async fn run_review(
    level: u8,
    model: Arc<dyn ModelGateway>,
    tools: Arc<ToolRegistry>,
    request: AgentRunRequest,
    system_prompt: &str,
    user_prompt: &str,
) -> Result<RunResult, RunError> {
    let context = graph_agent::ToolContext {
        run_id: request.task_id.clone(),
        agent_id: Some(request.agent_id.clone()),
        task_id: Some(request.task_id.clone()),
        project_id: request.project_id.clone(),
    };
    match run_review_graph(
        level,
        model,
        Arc::clone(&tools),
        request,
        system_prompt,
        user_prompt,
    )
    .await
    {
        Ok(result) => Ok(result),
        Err(error) => {
            let RunError::Graph(reason) = &error;
            let _ = crate::quality_stage::tool_json(
                &tools,
                &context,
                "task_comment",
                json!({
                    "task_id": context.task_id.clone().unwrap_or_default(),
                    "body": format!("{} 评审无法执行：{reason}", review_stage(level)),
                }),
            )
            .await;
            let _ = crate::quality_stage::tool_json(
                &tools,
                &context,
                "task_operation",
                json!({
                    "task_id": context.task_id.clone().unwrap_or_default(),
                    "operation": "failed",
                }),
            )
            .await;
            Err(error)
        }
    }
}

async fn run_review_graph(
    level: u8,
    model: Arc<dyn ModelGateway>,
    tools: Arc<ToolRegistry>,
    request: AgentRunRequest,
    system_prompt: &str,
    user_prompt: &str,
) -> Result<RunResult, RunError> {
    let system =
        PromptTemplate::parse(system_prompt).map_err(|error| RunError::Graph(error.to_string()))?;
    let user =
        PromptTemplate::parse(user_prompt).map_err(|error| RunError::Graph(error.to_string()))?;
    let agent = CodeReviewAgent::new(level, system, user)
        .map_err(|error| RunError::Graph(error.to_string()))?;

    let rendered_context = request.context.render();
    let input = if rendered_context.is_empty() {
        request.user_message.clone()
    } else {
        format!("{rendered_context}\n\n{}", request.user_message)
    };
    let mut tool_names = tools.names();
    tool_names
        .retain(|name| !matches!(name.as_str(), "task_operation" | "task_allowed_operations"));
    let llm = Arc::new(LlmRuntime::new(model, tools, Arc::new(NoSkills)));
    let mut context = Context::new();
    for (name, value) in [
        ("task_id", request.task_id.clone()),
        ("task_input", request.task_input.to_string()),
        ("stage", request.stage.clone().unwrap_or_default()),
        ("review_input", input),
    ] {
        context
            .set_var(name, value)
            .map_err(|error| RunError::Graph(error.to_string()))?;
    }
    if let Some(project_id) = &request.project_id {
        context
            .set_var("project_id", project_id.clone())
            .map_err(|error| RunError::Graph(error.to_string()))?;
    }
    context.set_llm_config(
        REVIEW_NODE,
        LlmConfig {
            model: ModelProfileRef::new(""),
            shared_system: PromptTemplate::literal(""),
            tools: tool_names,
            params: LlmParams::default(),
        },
    );
    context.set_tool_context(graph_agent::ToolContext {
        run_id: request.task_id.clone(),
        agent_id: Some(request.agent_id.clone()),
        task_id: Some(request.task_id.clone()),
        project_id: request.project_id.clone(),
    });
    let agent = Agent::new(
        format!("code-develop-{}", review_stage(level)),
        agent.graph,
        llm,
    );
    let output = agent
        .run(context, Value::Null)
        .await
        .map_err(|error| RunError::Graph(error.to_string()))?;
    let text = output.output.to_string();
    if output.exit.as_str() == FAILED_EXIT {
        return Err(RunError::Graph(text));
    }
    Ok(RunResult {
        final_message: Some(text),
    })
}

struct CodeMergeRequestPrepareNode;

#[async_trait]
impl Node for CodeMergeRequestPrepareNode {
    async fn run(&self, _input: Value, ctx: &mut Context) -> Result<Value, NodeError> {
        let registry = ctx.tool_registry()?.clone();
        let output = match registry
            .call(
                "git_merge_request",
                json!({ "action": "get_for_task" }),
                ctx.tool_context(),
            )
            .await
        {
            Ok(output) if !output.is_error => output,
            Ok(output) => return Ok(json!({ "ok": false, "error": output.content })),
            Err(error) => return Ok(json!({ "ok": false, "error": error.message })),
        };
        let merge_request: Value = match serde_json::from_str(&output.content) {
            Ok(value) => value,
            Err(error) => {
                return Ok(json!({
                    "ok": false,
                    "error": format!("git merge request returned invalid JSON: {error}"),
                }));
            }
        };
        let Some(id) = merge_request.get("id").and_then(Value::as_str) else {
            return Ok(json!({ "ok": false, "error": "git merge request has no id" }));
        };
        ctx.set_var("git_merge_request_id", id.to_owned())?;
        Ok(json!({
            "ok": true,
            "merge_request": merge_request,
        }))
    }

    fn to(&self, output: &Value, _ctx: &Context) -> Result<TransitionIndex, NodeError> {
        Ok(TransitionIndex(
            if output.get("ok").and_then(Value::as_bool) == Some(true) {
                0
            } else {
                1
            },
        ))
    }

    fn transition_count(&self) -> usize {
        2
    }
}

struct ThreadSnapshotNode;

#[async_trait]
impl Node for ThreadSnapshotNode {
    async fn run(&self, _input: Value, ctx: &mut Context) -> Result<Value, NodeError> {
        let merge_request_id = ctx.var::<String>("git_merge_request_id")?;
        let registry = ctx.tool_registry()?.clone();
        let output = match registry
            .call(
                "git_merge_request",
                json!({
                    "action": "threads",
                    "merge_request_id": merge_request_id,
                }),
                ctx.tool_context(),
            )
            .await
        {
            Ok(output) if !output.is_error => output,
            Ok(output) => return Ok(json!({ "ok": false, "error": output.content })),
            Err(error) => return Ok(json!({ "ok": false, "error": error.message })),
        };
        let threads: Value = match serde_json::from_str(&output.content) {
            Ok(value) => value,
            Err(error) => {
                return Ok(json!({
                    "ok": false,
                    "error": format!("git review threads returned invalid JSON: {error}"),
                }));
            }
        };
        let ids = threads
            .as_array()
            .map(|threads| {
                threads
                    .iter()
                    .filter_map(|thread| thread.get("id").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join(",")
            })
            .unwrap_or_default();
        ctx.set_var("code_review_threads_before", ids)?;
        Ok(json!({ "ok": true, "threads": threads }))
    }

    fn to(&self, output: &Value, _ctx: &Context) -> Result<TransitionIndex, NodeError> {
        Ok(TransitionIndex(
            if output.get("ok").and_then(Value::as_bool) == Some(true) {
                0
            } else {
                1
            },
        ))
    }

    fn transition_count(&self) -> usize {
        2
    }
}

/// When the task entered `stage`, from its own event log.
///
/// `TaskStageChanged` is appended on every stage entry and carries the target stage, so the
/// newest one for this stage is when this round began. `None` (an older task, a missing tool)
/// keeps the caller on the per-run snapshot.
async fn stage_started_at(
    registry: &graph_agent::ToolRegistry,
    ctx: &graph_agent::Context,
    stage: &str,
) -> Option<OffsetDateTime> {
    let task_id = ctx.var::<String>("task_id").ok()?;
    let output = registry
        .call(
            "task_get",
            json!({ "task_id": task_id }),
            ctx.tool_context(),
        )
        .await
        .ok()?;
    if output.is_error {
        return None;
    }
    let task: Value = serde_json::from_str(&output.content).ok()?;
    task.get("operations")?
        .as_array()?
        .iter()
        .filter(|operation| {
            operation.get("kind").and_then(Value::as_str) == Some("task_stage_changed")
                && operation
                    .get("payload")
                    .and_then(|payload| payload.get("to"))
                    .and_then(Value::as_str)
                    == Some(stage)
        })
        .filter_map(|operation| {
            operation
                .get("occurred_at")
                .and_then(Value::as_str)
                .and_then(|at| OffsetDateTime::parse(at, &Rfc3339).ok())
        })
        .max()
}

struct CodeQualityGateNode {
    stage: String,
    reviewer_index: u8,
}

#[async_trait]
impl Node for CodeQualityGateNode {
    async fn run(&self, _input: Value, ctx: &mut Context) -> Result<Value, NodeError> {
        let merge_request_id = ctx.var::<String>("git_merge_request_id")?;
        let before = ctx
            .var::<String>("code_review_threads_before")
            .unwrap_or_default();
        let before = before
            .split(',')
            .filter(|id| !id.is_empty())
            .collect::<Vec<_>>();
        let registry = ctx.tool_registry()?.clone();
        let output = match registry
            .call(
                "git_merge_request",
                json!({
                    "action": "threads",
                    "merge_request_id": merge_request_id,
                }),
                ctx.tool_context(),
            )
            .await
        {
            Ok(output) if !output.is_error => output,
            Ok(output) => return Ok(json!({ "ok": false, "error": output.content })),
            Err(error) => return Ok(json!({ "ok": false, "error": error.message })),
        };
        let threads: Value = match serde_json::from_str(&output.content) {
            Ok(value) => value,
            Err(error) => {
                return Ok(json!({
                    "ok": false,
                    "error": format!("git review threads returned invalid JSON: {error}"),
                }));
            }
        };
        // The reviewer wrote a comment in this stage, not just since this run started: a run
        // that wrote its comments and then failed (a provider error, a tool error) is retried
        // into the same stage, and its `open` threads are exactly the ones this stage has to
        // answer. The per-run snapshot says "not mine", so the retry approved a level whose
        // blocking comments were still open.
        let stage_started = stage_started_at(&registry, ctx, &self.stage).await;
        let has_comments = threads
            .as_array()
            .map(|threads| {
                threads.iter().any(|thread| {
                    if thread.get("status").and_then(Value::as_str) != Some("open") {
                        return false;
                    }
                    let created_after_stage = thread
                        .get("created_at")
                        .and_then(Value::as_str)
                        .and_then(|created| OffsetDateTime::parse(created, &Rfc3339).ok())
                        .zip(stage_started)
                        .is_some_and(|(created, started)| created >= started);
                    let created_this_run = thread
                        .get("id")
                        .and_then(Value::as_str)
                        .is_some_and(|id| !before.contains(&id));
                    created_after_stage || created_this_run
                })
            })
            .unwrap_or(false);

        let project = match registry
            .call(
                "project",
                json!({ "action": "quality_get" }),
                ctx.tool_context(),
            )
            .await
        {
            Ok(output) if !output.is_error => {
                match serde_json::from_str::<Value>(&output.content) {
                    Ok(value) => value,
                    Err(error) => {
                        return Ok(json!({
                            "ok": false,
                            "error": format!("project quality_get returned invalid JSON: {error}"),
                        }));
                    }
                }
            }
            Ok(output) => return Ok(json!({ "ok": false, "error": output.content })),
            Err(error) => return Ok(json!({ "ok": false, "error": error.message })),
        };
        let Some(current_level) = project
            .get("quality")
            .and_then(|quality| quality.get("code"))
            .and_then(Value::as_u64)
        else {
            return Ok(json!({
                "ok": false,
                "error": "project quality has no code level",
            }));
        };
        let mut gate = QualityGate::new(current_level as u8);
        let outcome = gate.review(self.reviewer_index, has_comments);
        let operation = format!(
            "{}:{}",
            self.stage,
            match outcome {
                QualityReviewOutcome::Approved => "approved",
                QualityReviewOutcome::ApprovedWithComments => "approved_with_comments",
                QualityReviewOutcome::Rejected => "rejected",
            }
        );
        let task_id = ctx.var::<String>("task_id")?;
        match registry
            .call(
                "task_operation",
                json!({ "task_id": task_id, "operation": operation }),
                ctx.tool_context(),
            )
            .await
        {
            Ok(output) if !output.is_error => Ok(json!({
                "ok": true,
                "operation": operation,
                "outcome": format!("{outcome:?}"),
                "current_level": current_level,
                "has_comments": has_comments,
            })),
            Ok(output) => Ok(json!({
                "ok": false,
                "operation": operation,
                "error": output.content,
            })),
            Err(error) => Ok(json!({
                "ok": false,
                "operation": operation,
                "error": error.message,
            })),
        }
    }

    fn to(&self, output: &Value, _ctx: &Context) -> Result<TransitionIndex, NodeError> {
        Ok(TransitionIndex(
            if output.get("ok").and_then(Value::as_bool) == Some(true) {
                0
            } else {
                1
            },
        ))
    }

    fn transition_count(&self) -> usize {
        2
    }
}

struct PromptNode {
    system: PromptTemplate,
    user: PromptTemplate,
}

impl LlmNode for PromptNode {
    fn system(&self) -> &PromptTemplate {
        &self.system
    }
    fn user(&self) -> &PromptTemplate {
        &self.user
    }
    fn to(&self, _output: &Value, _ctx: &Context) -> Result<TransitionIndex, NodeError> {
        Ok(TransitionIndex(0))
    }
    fn transition_count(&self) -> usize {
        1
    }
}

struct NoSkills;

impl SkillRegistry for NoSkills {
    fn prompt(&self, _id: &str) -> Result<Option<String>, SkillError> {
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_review_graph() {
        let agent = CodeReviewAgent::new(
            1,
            PromptTemplate::literal("system"),
            PromptTemplate::literal("user"),
        )
        .unwrap();
        assert_eq!(agent.graph().id(), "code-develop-review_l2");
    }
}
