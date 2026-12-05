//! The graph run every Foundry agent goes through.
//!
//! The requirement analysis, the requirement definition/content/style reviews, the code
//! summary publish step and every graded quality stage run one `graph_agent` graph the same
//! way: the same context variables, the same hidden stage tools, the same usage log line and
//! the same "a run that did not finish is reported on the task" step. Those rules used to
//! live in `quality_stage`, so every other family reached into that module for machinery that
//! has nothing to do with quality stages. They live here instead; `quality_stage` is one
//! caller among the others.

use crate::{AgentRunRequest, RunError, RunResult};
use graph_agent::{
    Agent, Context, Graph, LlmConfig, LlmParams, LlmRuntime, ModelGateway, ModelProfileRef,
    PromptTemplate, ToolRegistry,
};
use serde_json::{Value, json};
use std::sync::Arc;

/// The platform-level exit that marks a run as failed.
///
/// Both the quality-stage graphs and `run_graph_with` name it, so it is declared once.
pub(crate) const FAILED_EXIT: &str = "failed";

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
