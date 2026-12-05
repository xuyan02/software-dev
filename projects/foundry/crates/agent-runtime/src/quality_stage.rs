//! Shared deterministic machinery for one graded quality stage.
//!
//! Each stage still owns its workflow, agents, prompts and review standards.
//! This module only implements the mechanical steps that are identical across
//! stages:
//!
//! ```text
//! prepare -> LLM design -> verify -> upload -> complete
//! prepare -> LLM review -> upload -> gate
//! finalize -> quality level -> downstream issues -> MR
//! ```
//!
//! Nodes never hold a shell. Every command goes through the `shell` tool.

use crate::arche_upload::ArcheUploadNode;
use crate::quality_gate::QualityGate;
use crate::quality_review::{CommentSnapshotNode, QualityGateNode};
use crate::tool_shell::{call_shell, command_error, quote};
use crate::workspace::{self, Project, Target, ToolCommands};
use crate::{AgentRunRequest, RunError, RunResult, TaskCompleteNode};
use async_trait::async_trait;
use graph_agent::{
    Agent, Context, Graph, GraphError, LlmConfig, LlmNode, LlmParams, LlmRuntime, ModelGateway,
    ModelProfileRef, Node, NodeError, PromptTemplate, ToolRegistry, TransitionIndex,
};
use serde_json::{Value, json};
use std::sync::Arc;

const PREPARE_NODE: &str = "quality_prepare";
const DESIGN_NODE: &str = "quality_design";
const SNAPSHOT_NODE: &str = "quality_comment_snapshot";
const REVIEW_NODE: &str = "quality_review";
const VERIFY_NODE: &str = "quality_verify";
const UPLOAD_NODE: &str = "quality_upload";
const GATE_NODE: &str = "quality_gate";
const COMPLETE_NODE: &str = "task_complete";
const DONE_EXIT: &str = "done";
const FAILED_EXIT: &str = "failed";

/// Reviewer index 1..=4 guards workflow stage `review_l2`..=`review_l5`.
pub(crate) fn review_stage(level: u8) -> String {
    format!("review_l{}", level + 1)
}

/// The `arche comment` command that lists this stage's open comments.
///
/// The gate, the comment snapshot and the prompt all have to name the same
/// scope; they derive it from `StageSpec::comment_target` through this one
/// function.
fn comment_command(spec: &StageSpec) -> String {
    match spec.comment_target {
        Some(target) => format!("comment list {target} --subtree --open"),
        None => "comment list --open".to_owned(),
    }
}

/// Rules that hold for every quality stage, in one authoritative text.
///
/// Each `*-quality/{design,review}.user.md` used to repeat them; the copies had
/// already drifted (only `interaction-quality` asked for no duplicate open
/// reviews, and `requirement-quality` had lost the workspace/task-branch
/// lines, so its agents were never told where the workspace is). The stage
/// files now only say what is specific to their own space, and the parts that
/// differ between stages are filled in from `StageSpec` here.
const DESIGN_RULES: &str = include_str!("../prompts/quality/design.rules.md");
const REVIEW_RULES: &str = include_str!("../prompts/quality/review.rules.md");

/// Fill the `StageSpec`-derived placeholders of a shared rules text.
///
/// `{{workspace}}`, `{{task_branch}}`, `{{design_input}}` and
/// `{{review_input}}` are left untouched: they are context variables that the
/// graph run fills in.
fn stage_rules(rules: &str, spec: &StageSpec) -> String {
    let checks = spec
        .checks
        .iter()
        .map(|check| format!("`{}`", check.command))
        .collect::<Vec<_>>()
        .join("、");
    rules
        .replace("{{stage_label}}", spec.label)
        .replace("{{comment_command}}", &comment_command(spec))
        .replace("{{check_commands}}", &checks)
        .trim_end()
        .to_owned()
}

/// One shell check run before upload.
#[derive(Clone, Copy)]
pub struct CheckSpec {
    pub command: &'static str,
    /// `arche check ...` reports each problem on stdout and exits non-zero when
    /// there is at least one. Commands such as `arche structure check` signal
    /// success through the exit status and may print a success line, so their
    /// bound is the exit status (`empty_output: false`).
    pub empty_output: bool,
}

/// The checks a code-summary group branch must pass before it is submitted.
///
/// Declared next to `StageVerifyNode`, which owns "what counts as passing", so the
/// list has one owner. `codesummary`'s `VerifyNode` runs this same list; before,
/// both spelled the two commands and their pass rule out separately.
pub const CODE_SUMMARY_CHECKS: &[CheckSpec] = &[
    CheckSpec {
        command: "arche check",
        empty_output: true,
    },
    CheckSpec {
        command: "arche structure check",
        empty_output: false,
    },
];

/// Immutable per-stage configuration. The workflow, prompts and standards are
/// still hardcoded by each stage; this only names the deterministic parts.
#[derive(Clone)]
pub struct StageSpec {
    pub workflow: &'static str,
    pub quality_stage: &'static str,
    /// Prefix of the design branch this stage pushes, without the task id.
    pub branch_prefix: &'static str,
    /// Prefix of the merge-request title created for this stage's branch.
    pub title_prefix: &'static str,
    pub checks: &'static [CheckSpec],
    pub comment_target: Option<&'static str>,
    pub pool: &'static str,
    pub next_pool: Option<&'static str>,
    pub label: &'static str,
    pub next_label: &'static str,
    pub next_description: &'static str,
}

pub struct StageDesignAgent {
    graph: Graph,
}

impl StageDesignAgent {
    pub fn new(
        spec: &StageSpec,
        system: PromptTemplate,
        user: PromptTemplate,
    ) -> Result<Self, GraphError> {
        let graph = Graph::builder(format!("{}-work", spec.workflow))
            .entry(PREPARE_NODE)
            .exit(DONE_EXIT)
            .exit(FAILED_EXIT)
            .node(
                PREPARE_NODE,
                StagePrepareNode {
                    spec: spec.clone(),
                    create_branch: true,
                },
            )
            .llm_node(DESIGN_NODE, PromptNode { system, user })
            .node(VERIFY_NODE, StageVerifyNode { spec: spec.clone() })
            .node(UPLOAD_NODE, ArcheUploadNode::new()?)
            .node(COMPLETE_NODE, TaskCompleteNode)
            .edge(PREPARE_NODE, 0, DESIGN_NODE)
            .edge(PREPARE_NODE, 1, FAILED_EXIT)
            .edge(DESIGN_NODE, 0, VERIFY_NODE)
            .edge(VERIFY_NODE, 0, UPLOAD_NODE)
            .edge(VERIFY_NODE, 1, FAILED_EXIT)
            .edge(UPLOAD_NODE, 0, COMPLETE_NODE)
            .edge(UPLOAD_NODE, 1, FAILED_EXIT)
            .edge(COMPLETE_NODE, 0, DONE_EXIT)
            .edge(COMPLETE_NODE, 1, FAILED_EXIT)
            .build()?;
        Ok(Self { graph })
    }

    pub fn graph(&self) -> &Graph {
        &self.graph
    }
}

pub struct StageReviewAgent {
    graph: Graph,
}

impl StageReviewAgent {
    pub fn new(
        spec: &StageSpec,
        level: u8,
        system: PromptTemplate,
        user: PromptTemplate,
    ) -> Result<Self, GraphError> {
        let stage = review_stage(level);
        let comment_command = comment_command(spec);
        let graph = Graph::builder(format!("{}-{}", spec.workflow, stage))
            .entry(PREPARE_NODE)
            .exit(DONE_EXIT)
            .exit(FAILED_EXIT)
            .node(
                PREPARE_NODE,
                StagePrepareNode {
                    spec: spec.clone(),
                    create_branch: false,
                },
            )
            .node(
                SNAPSHOT_NODE,
                CommentSnapshotNode::new(comment_command.clone()),
            )
            .llm_node(REVIEW_NODE, PromptNode { system, user })
            .node(UPLOAD_NODE, ArcheUploadNode::new()?)
            .node(
                GATE_NODE,
                QualityGateNode::new(stage, spec.quality_stage, level, comment_command),
            )
            .edge(PREPARE_NODE, 0, SNAPSHOT_NODE)
            .edge(PREPARE_NODE, 1, FAILED_EXIT)
            .edge(SNAPSHOT_NODE, 0, REVIEW_NODE)
            .edge(SNAPSHOT_NODE, 1, FAILED_EXIT)
            .edge(REVIEW_NODE, 0, UPLOAD_NODE)
            .edge(UPLOAD_NODE, 0, GATE_NODE)
            .edge(UPLOAD_NODE, 1, FAILED_EXIT)
            .edge(GATE_NODE, 0, DONE_EXIT)
            .edge(GATE_NODE, 1, FAILED_EXIT)
            .build()?;
        Ok(Self { graph })
    }

    pub fn graph(&self) -> &Graph {
        &self.graph
    }
}

pub async fn run_design(
    spec: &StageSpec,
    model: Arc<dyn ModelGateway>,
    tools: Arc<ToolRegistry>,
    request: AgentRunRequest,
    system_prompt: &str,
    user_prompt: &str,
) -> Result<RunResult, RunError> {
    let system =
        PromptTemplate::parse(system_prompt).map_err(|error| RunError::Graph(error.to_string()))?;
    let user = PromptTemplate::parse(format!(
        "{}\n\n{user_prompt}",
        stage_rules(DESIGN_RULES, spec)
    ))
    .map_err(|error| RunError::Graph(error.to_string()))?;
    let agent = StageDesignAgent::new(spec, system, user)
        .map_err(|error| RunError::Graph(error.to_string()))?;
    run_graph(
        agent.graph,
        &format!("{}-work", spec.workflow),
        model,
        tools,
        request,
    )
    .await
}

pub async fn run_review(
    spec: &StageSpec,
    level: u8,
    model: Arc<dyn ModelGateway>,
    tools: Arc<ToolRegistry>,
    request: AgentRunRequest,
    system_prompt: &str,
    user_prompt: &str,
) -> Result<RunResult, RunError> {
    let system =
        PromptTemplate::parse(system_prompt).map_err(|error| RunError::Graph(error.to_string()))?;
    let user = PromptTemplate::parse(format!(
        "{}\n\n{user_prompt}",
        stage_rules(REVIEW_RULES, spec)
    ))
    .map_err(|error| RunError::Graph(error.to_string()))?;
    let agent = StageReviewAgent::new(spec, level, system, user)
        .map_err(|error| RunError::Graph(error.to_string()))?;
    run_graph(
        agent.graph,
        &format!("{}-{}", spec.workflow, review_stage(level)),
        model,
        tools,
        request,
    )
    .await
}

/// Deterministically finalize one quality round.
///
/// - replay the four review decisions;
/// - raise the project stage level to the clean-prefix candidate;
/// - create one downstream work Issue;
/// - create one comment-handling Issue when reviewers wrote comments;
/// - complete the `finalize` stage.
pub async fn run_finalize(
    spec: &StageSpec,
    tools: Arc<ToolRegistry>,
    request: AgentRunRequest,
) -> Result<RunResult, RunError> {
    let context = graph_agent::ToolContext {
        run_id: request.task_id.clone(),
        agent_id: Some(request.agent_id.clone()),
        task_id: Some(request.task_id.clone()),
        project_id: request.project_id.clone(),
    };
    match run_finalize_steps(spec, Arc::clone(&tools), request, context.clone()).await {
        Ok(result) => Ok(result),
        Err(error) => {
            // `finalize` declares only `done`, so a failed step would leave the
            // task parked in the stage forever. Report the failure on the task
            // and use the platform-level `failed` operation so it becomes
            // visible and retryable.
            let RunError::Graph(reason) = &error;
            let _ = crate::tool_shell::tool_json(
                &tools,
                &context,
                "task_comment",
                json!({
                    "task_id": context.task_id.clone().unwrap_or_default(),
                    "body": format!("finalize 失败：{reason}"),
                }),
            )
            .await;
            let _ = crate::tool_shell::tool_json(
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

async fn run_finalize_steps(
    spec: &StageSpec,
    tools: Arc<ToolRegistry>,
    request: AgentRunRequest,
    context: graph_agent::ToolContext,
) -> Result<RunResult, RunError> {
    let task = crate::tool_shell::tool_json(
        &tools,
        &context,
        "task_get",
        json!({ "task_id": request.task_id }),
    )
    .await?;
    let current = crate::tool_shell::tool_json(
        &tools,
        &context,
        "project",
        json!({ "action": "quality_get" }),
    )
    .await?;
    let current = current
        .get("quality")
        .and_then(|quality| quality.get(spec.quality_stage))
        .and_then(Value::as_u64)
        .ok_or_else(|| {
            RunError::Graph(format!(
                "project quality has no {} level",
                spec.quality_stage
            ))
        })? as u8;
    let mut gate = QualityGate::new(current);
    let mut has_comments = false;
    for level in 1..=4u8 {
        let operation = find_operation(&task, &format!("{}:", review_stage(level)));
        let reviewed = operation
            .as_deref()
            .is_some_and(|operation| operation.ends_with("_with_comments"));
        has_comments |= reviewed;
        gate.review(level, reviewed);
    }
    let candidate = gate.candidate_level();
    let quality = crate::tool_shell::tool_json(
        &tools,
        &context,
        "project",
        json!({
            "action": "quality_set",
            "stage": spec.quality_stage,
            "level": candidate,
            "source": format!("{}_finalize", spec.quality_stage),
            "evidence": format!("clean prefix reached L{}", candidate + 1),
        }),
    )
    .await?;
    let downstream = match spec.next_pool {
        Some(pool) => Some(
            crate::tool_shell::tool_json(
                &tools,
                &context,
                "issue_create",
                json!({
                    "kind": "task_request",
                    "title": spec.next_label,
                    "description": spec.next_description,
                    "pool": pool,
                }),
            )
            .await?,
        ),
        None => None,
    };
    let comment_issue = if has_comments {
        Some(
            crate::tool_shell::tool_json(
                &tools,
                &context,
                "issue_create",
                json!({
                    "kind": "task_request",
                    "title": "处理审查评论",
                    // The branch is part of the issue, not just of its prose: the child
                    // `code_develop` task derives its working branch from **its own** task id
                    // (`prepare_arche`: `branch_prefix` + task id) unless the issue names one,
                    // so an issue without this line sent the follow-up work to an empty
                    // branch - the comments it was created for were never read, and the
                    // resulting merge request merged nothing. `code_branch=<branch>` is the
                    // same key the child workflow already accepts, and the dispatcher
                    // forwards it (`deterministic::issue_code_branch`).
                    "description": format!(
                        "本轮{}存在审查评论，请处理任务 {} 分支上的 open 评论。\ncode_branch={}{}\n",
                        spec.label, request.task_id, spec.branch_prefix, request.task_id
                    ),
                    "pool": spec.pool,
                }),
            )
            .await?,
        )
    } else {
        None
    };
    let operation = "finalize:done";
    crate::tool_shell::tool_json(
        &tools,
        &context,
        "task_operation",
        json!({ "task_id": request.task_id, "operation": operation }),
    )
    .await?;
    Ok(RunResult {
        final_message: Some(
            json!({
                "candidate_level": candidate,
                "quality": quality,
                "downstream_issue": downstream,
                "comment_issue": comment_issue,
                "operation": operation,
            })
            .to_string(),
        ),
    })
}

struct StagePrepareNode {
    spec: StageSpec,
    create_branch: bool,
}

#[async_trait]
impl Node for StagePrepareNode {
    async fn run(&self, _input: Value, ctx: &mut Context) -> Result<Value, NodeError> {
        let task_id = ctx.var::<String>("task_id")?;
        let project = Project::read(ctx).await?;
        // Only the conflict round needs the target branch in this branch: every other
        // stage starts from it and its own commits are the design work. `--onto` walks
        // the same three-way object merge as `pull --rebase`, so an object both sides
        // changed still ends the round with a named conflict instead of a merge request
        // that can never be fast-forwarded.
        let stage = ctx.var::<String>("stage").unwrap_or_default();
        let onto = (stage.trim() == "conflict_resolution").then_some(project.arche_branch.as_str());
        let target = Target {
            branch_prefix: self.spec.branch_prefix,
            create_branch: self.create_branch,
            onto,
        };
        let prepared =
            match workspace::prepare(&mut ToolCommands(ctx), &project, &task_id, &target).await {
                Ok(prepared) => prepared,
                Err(error) => return Ok(json!({ "failed": true, "error": error })),
            };
        workspace::publish(ctx, &project, Some(&prepared))?;
        Ok(json!({
            "failed": false,
            "workspace": workspace::WORKSPACE,
            "arche_workspace": workspace::WORKSPACE,
            "branch": prepared.branch,
            "created": prepared.created,
            "remote_branch": prepared.remote_branch,
        }))
    }

    fn to(&self, output: &Value, _ctx: &Context) -> Result<TransitionIndex, NodeError> {
        Ok(TransitionIndex(
            if output.get("failed").and_then(Value::as_bool) == Some(true) {
                1
            } else {
                0
            },
        ))
    }

    fn transition_count(&self) -> usize {
        2
    }
}

struct StageVerifyNode {
    spec: StageSpec,
}

#[async_trait]
impl Node for StageVerifyNode {
    async fn run(&self, _input: Value, ctx: &mut Context) -> Result<Value, NodeError> {
        let workspace = workspace(ctx)?;
        let mut problems = Vec::new();
        for check in self.spec.checks {
            let command = format!("cd {} && {}", quote(&workspace), check.command);
            match call_shell(ctx, &command).await {
                Ok(output)
                    if output.exit_code == Some(0)
                        && (!check.empty_output
                            || (output.stdout.trim().is_empty()
                                && output.stderr.trim().is_empty())) => {}
                Ok(output) => problems.push(command_error(check.command, &output)),
                Err(error) => problems.push(format!("{} failed: {error}", check.command)),
            }
        }
        Ok(json!({
            "passed": problems.is_empty(),
            "problems": problems,
        }))
    }

    fn to(&self, output: &Value, _ctx: &Context) -> Result<TransitionIndex, NodeError> {
        Ok(TransitionIndex(
            if output.get("passed").and_then(Value::as_bool) == Some(true) {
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

fn workspace(ctx: &Context) -> Result<String, NodeError> {
    ctx.var::<String>("arche_workspace")
        .or_else(|_| ctx.var::<String>("workspace"))
        .map_err(Into::into)
}

fn find_operation(task: &Value, prefix: &str) -> Option<String> {
    task.get("operations")
        .and_then(Value::as_array)?
        .iter()
        .filter_map(|operation| {
            operation
                .get("payload")
                .and_then(|payload| find_string(payload, prefix))
        })
        .next()
}

fn find_string(value: &Value, prefix: &str) -> Option<String> {
    match value {
        Value::String(text) if text.starts_with(prefix) => Some(text.clone()),
        Value::Array(items) => items.iter().find_map(|item| find_string(item, prefix)),
        Value::Object(map) => map.values().find_map(|item| find_string(item, prefix)),
        _ => None,
    }
}

/// Everything one graph run needs besides the model, the tools and the request.
///
/// Every agent that runs a Foundry graph goes through `run_graph_with`, so the
/// rules that hold for all of them are written once instead of once per agent
/// family: the stage tools are hidden from the model, the run gets
/// `task_id`/`stage`/`project_id` and the rendered input, token usage is logged,
/// and a run that cannot finish is reported on the task. The fields below are
/// what actually differs between families.
pub(crate) struct GraphRun<'a> {
    pub(crate) graph: Graph,
    /// Name this run is logged and reported under.
    pub(crate) agent_id: &'a str,
    /// LLM nodes the graph runs; each one needs an `LlmConfig`.
    pub(crate) llm_nodes: &'a [&'a str],
    /// Context variables that carry the rendered task input. The prompt
    /// families name it differently (`design_input`, `review_input`,
    /// `analysis_input`), so the caller states which ones to fill.
    pub(crate) input_vars: &'a [&'a str],
    /// Reported when the graph itself fails (shell, clone, transport).
    pub(crate) unrunnable_label: &'a str,
    /// Reported when the graph reaches its `failed` exit (a rejected check).
    pub(crate) failed_label: &'a str,
}

pub(crate) async fn run_graph_with(
    run: GraphRun<'_>,
    model: Arc<dyn ModelGateway>,
    tools: Arc<ToolRegistry>,
    request: AgentRunRequest,
) -> Result<RunResult, RunError> {
    let GraphRun {
        graph,
        agent_id,
        llm_nodes,
        input_vars,
        unrunnable_label,
        failed_label,
    } = run;
    let rendered_context = request.context.render();
    let input = if rendered_context.is_empty() {
        request.user_message.clone()
    } else {
        format!("{rendered_context}\n\n{}", request.user_message)
    };
    // The model may inspect the task, but the stage's own operation belongs to a
    // deterministic node; handing it the tool only invites it to complete a
    // stage whose checks have not run.
    let mut tool_names = tools.names();
    tool_names
        .retain(|name| !matches!(name.as_str(), "task_operation" | "task_allowed_operations"));
    let llm = Arc::new(LlmRuntime::new(
        model,
        Arc::clone(&tools),
        Arc::new(crate::skills::NoSkills),
    ));
    let mut context = Context::new();
    for (name, value) in [
        ("task_id", request.task_id.clone()),
        ("task_input", request.task_input.to_string()),
        ("stage", request.stage.clone().unwrap_or_default()),
    ] {
        context
            .set_var(name, value)
            .map_err(|error| RunError::Graph(error.to_string()))?;
    }
    for name in input_vars {
        context
            .set_var(*name, input.clone())
            .map_err(|error| RunError::Graph(error.to_string()))?;
    }
    if let Some(project_id) = &request.project_id {
        context
            .set_var("project_id", project_id.clone())
            .map_err(|error| RunError::Graph(error.to_string()))?;
    }
    for node in llm_nodes {
        context.set_llm_config(
            *node,
            LlmConfig {
                model: ModelProfileRef::new(""),
                shared_system: PromptTemplate::literal(""),
                tools: tool_names.clone(),
                params: LlmParams::default(),
            },
        );
    }
    context.set_tool_context(graph_agent::ToolContext {
        run_id: request.task_id.clone(),
        agent_id: Some(request.agent_id.clone()),
        task_id: Some(request.task_id.clone()),
        project_id: request.project_id.clone(),
    });
    let agent = Agent::new(agent_id, graph, llm);
    // `run_mut` borrows the context instead of consuming it, so the failure
    // path still has this run's history and usage. `run` would need a clone of
    // the whole context (task input plus history) just to report a failure.
    let output = match agent.run_mut(&mut context, Value::Null).await {
        Ok(output) => output,
        Err(error) => {
            let message = error.to_string();
            report_unrunnable(&tools, &context, &request, unrunnable_label, &message).await;
            return Err(RunError::Graph(message));
        }
    };
    // Token usage used to stop at the provider response; without a consumer a
    // run's cost was unobservable.
    tracing::info!(
        agent = agent_id,
        task_id = %request.task_id,
        input_tokens = context.usage().input_tokens,
        output_tokens = context.usage().output_tokens,
        "agent run token usage"
    );
    let text = output.output.to_string();
    if output.exit.as_str() == FAILED_EXIT {
        report_unrunnable(&tools, &context, &request, failed_label, &text).await;
        return Err(RunError::Graph(text));
    }
    Ok(RunResult {
        final_message: Some(text),
    })
}

async fn run_graph(
    graph: Graph,
    agent_id: &str,
    model: Arc<dyn ModelGateway>,
    tools: Arc<ToolRegistry>,
    request: AgentRunRequest,
) -> Result<RunResult, RunError> {
    run_graph_with(
        GraphRun {
            graph,
            agent_id,
            llm_nodes: &[DESIGN_NODE, REVIEW_NODE],
            input_vars: &["design_input", "review_input"],
            unrunnable_label: "本轮无法完成",
            failed_label: "本轮无法完成",
        },
        model,
        tools,
        request,
    )
    .await
}

/// Make a run that could not finish visible on the task.
///
/// The design and review graphs route prepare/snapshot/upload/gate failures to `failed`, and
/// `run_graph` turned that exit (and any graph error) into a bare `RunError`. agentd only
/// logs the error for these roles, and `scan_assigned_tasks` skips a task whose stage,
/// state and timestamp did not change, so one 5xx or one missing remote branch left the task
/// parked in `review_l2`..`review_l5` (or in a design stage) with no comment, no
/// `{stage}:failed`, and nothing that would retry it. `run_finalize` already reports its
/// failures this way.
async fn report_unrunnable(
    tools: &ToolRegistry,
    context: &graph_agent::Context,
    request: &AgentRunRequest,
    label: &str,
    reason: &str,
) {
    // The run is over, so its usage is the only record of what the failed
    // attempt cost; the task comment cannot carry it, so log it here.
    tracing::warn!(
        task_id = %request.task_id,
        input_tokens = context.usage().input_tokens,
        output_tokens = context.usage().output_tokens,
        "agent run did not finish"
    );
    let tool_context = graph_agent::ToolContext {
        run_id: request.task_id.clone(),
        agent_id: Some(request.agent_id.clone()),
        task_id: Some(request.task_id.clone()),
        project_id: request.project_id.clone(),
    };
    let task_id = request.task_id.clone();
    let _ = crate::tool_shell::tool_json(
        tools,
        &tool_context,
        "task_comment",
        json!({ "task_id": task_id, "body": format!("{label}：{reason}") }),
    )
    .await;
    let _ = crate::tool_shell::tool_json(
        tools,
        &tool_context,
        "task_operation",
        json!({ "task_id": task_id, "operation": "failed" }),
    )
    .await;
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

#[cfg(test)]
mod tests {
    use super::{DESIGN_RULES, REVIEW_RULES, StageSpec, review_stage, stage_rules};
    use crate::{
        architecture_quality, detail_quality, interaction_quality, requirement_quality,
        visual_quality,
    };
    use graph_agent::PromptTemplate;

    fn specs() -> Vec<(&'static str, &'static StageSpec)> {
        vec![
            ("architecture", &architecture_quality::SPEC),
            ("detail", &detail_quality::SPEC),
            ("interaction", &interaction_quality::SPEC),
            ("visual", &visual_quality::SPEC),
            ("requirement", &requirement_quality::SPEC),
        ]
    }

    #[test]
    fn reviewer_indices_map_to_workflow_stages() {
        assert_eq!(review_stage(1), "review_l2");
        assert_eq!(review_stage(4), "review_l5");
    }

    /// The rules every stage shares are written once; a stage only supplies its
    /// own checks, comment scope and label. A placeholder that is not filled in
    /// would reach the model as a literal `{{...}}`, and a stage that lost one
    /// of its checks would silently stop being told to run it.
    #[test]
    fn the_shared_rules_are_filled_in_from_the_stage_spec() {
        for (name, spec) in specs() {
            let design = stage_rules(DESIGN_RULES, spec);
            for placeholder in [
                "{{stage_label}}",
                "{{comment_command}}",
                "{{check_commands}}",
            ] {
                assert!(
                    !design.contains(placeholder),
                    "{name} design rules left {placeholder}"
                );
            }
            // Context variables stay as template variables for the run.
            assert!(design.contains("{{workspace}}"));
            assert!(design.contains("{{task_branch}}"));
            for check in spec.checks {
                assert!(
                    design.contains(check.command),
                    "{name} design rules lost `{}`",
                    check.command
                );
            }
            PromptTemplate::parse(format!("{design}\n\n{{{{design_input}}}}")).expect(name);

            let review = stage_rules(REVIEW_RULES, spec);
            assert!(
                review.contains(spec.label),
                "{name} review rules lost its label"
            );
            assert!(
                review.contains(&format!(
                    "comment list {}",
                    spec.comment_target.unwrap_or("")
                )),
                "{name} review rules lost the comment command"
            );
            PromptTemplate::parse(format!("{review}\n\n{{{{review_input}}}}")).expect(name);
        }
    }
}
