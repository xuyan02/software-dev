//! CodeSummary agent graph.
//!
//! The agent reads a source checkout through its persistent shell, creates and
//! updates Arche design objects, reviews each summary, and verifies the staged
//! result before committing and pushing.

mod model;
mod prepare;
mod publish;
mod stages;
mod support;
#[cfg(test)]
mod tests;

pub use model::Round;

pub(crate) use self::model::*;
pub(crate) use self::prepare::*;
pub(crate) use self::publish::*;
pub(crate) use self::stages::*;
pub(crate) use self::support::*;

use crate::{AgentRunRequest, RunError, RunResult, Shell};
use graph_agent::{
    Agent, Context, Graph, LlmConfig, LlmParams, LlmRuntime, ModelGateway, ModelProfileRef,
    PromptTemplate, ToolRegistry,
};
use serde_json::Value;
use std::sync::Arc;

pub async fn run(
    model: Arc<dyn ModelGateway>,
    tools: Arc<ToolRegistry>,
    shell: Option<Arc<dyn Shell>>,
    round: Round,
    request: AgentRunRequest,
) -> Result<RunResult, RunError> {
    let shell =
        shell.ok_or_else(|| RunError::Graph("CodeSummary requires an agent shell".to_owned()))?;
    let graph = build_graph(Arc::clone(&shell), round)?;
    let llm = Arc::new(LlmRuntime::new(
        model,
        tools,
        Arc::new(crate::skills::NoSkills),
    ));
    let agent = Agent::new("codesummary", graph, llm);

    let mut context = Context::new();
    context
        .set_var("task_id", request.task_id.clone())
        .map_err(|error| RunError::Graph(error.to_string()))?;
    if let Some(project_id) = &request.project_id {
        context
            .set_var("project_id", project_id.clone())
            .map_err(|error| RunError::Graph(error.to_string()))?;
    }
    context
        .set_var("task_input", request.task_input.clone())
        .map_err(|error| RunError::Graph(error.to_string()))?;
    // The agent definition carries the shared skills (arche, design-writing,
    // code-summary). CodeSummary has no per-node skill loading, so every LLM node
    // receives the same skill prompt plus its own stage prompt.
    let summary_system =
        PromptTemplate::parse(stage_system(&request.system_prompt, SUMMARY_SYSTEM_PROMPT))
            .map_err(|error| RunError::Graph(error.to_string()))?;
    let fix_system = PromptTemplate::parse(stage_system(&request.system_prompt, FIX_SYSTEM_PROMPT))
        .map_err(|error| RunError::Graph(error.to_string()))?;
    let review_system =
        PromptTemplate::parse(stage_system(&request.system_prompt, REVIEW_SYSTEM_PROMPT))
            .map_err(|error| RunError::Graph(error.to_string()))?;
    for (node, system) in [
        ("summarize", &summary_system),
        ("fix", &fix_system),
        ("review_file", &review_system),
        ("review_dir", &review_system),
        ("review_all", &review_system),
    ] {
        context.set_llm_config(
            node,
            LlmConfig {
                model: ModelProfileRef::new(""),
                shared_system: system.clone(),
                tools: vec![
                    "project".to_owned(),
                    "shell".to_owned(),
                    "read_file".to_owned(),
                    "write_file".to_owned(),
                    "edit_file".to_owned(),
                ],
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

    // Project and task ids are built-in context variables, not graph input.
    let output = agent
        .run(context, Value::Null)
        .await
        .map_err(|error| RunError::Graph(error.to_string()))?;
    let text = match &output.output {
        Value::String(text) => text.clone(),
        value => value.to_string(),
    };
    if output.exit.as_str() == "failed" {
        return Err(RunError::Graph(text));
    }
    Ok(RunResult {
        final_message: Some(text),
    })
}

fn build_graph(shell: Arc<dyn Shell>, round: Round) -> Result<Graph, RunError> {
    let builder = Graph::builder("codesummary")
        .entry("prepare")
        .exit("done")
        .exit("failed")
        .node(
            "prepare",
            PrepareNode {
                shell: Arc::clone(&shell),
                round,
            },
        )
        .node(
            "select_item",
            SelectItemNode {
                shell: Arc::clone(&shell),
            },
        )
        .llm_node("summarize", SummaryNode)
        .llm_node("fix", FixNode)
        .llm_node("review_file", ReviewFileNode)
        .node(
            "apply_file",
            ApplyFileNode {
                shell: Arc::clone(&shell),
            },
        )
        .llm_node("review_dir", ReviewDirNode)
        .node(
            "apply_dir",
            ApplyDirNode {
                shell: Arc::clone(&shell),
            },
        )
        .llm_node("review_all", ReviewAllNode)
        .node(
            "apply_all",
            ApplyAllNode {
                shell: Arc::clone(&shell),
            },
        )
        .node("verify", VerifyNode { shell, round })
        .edge("prepare", 0, "select_item")
        .edge("select_item", 0, "summarize")
        .edge("select_item", 1, "fix")
        .edge("select_item", 2, "review_all")
        .edge("summarize", 0, "review_file")
        .edge("summarize", 1, "review_dir")
        .edge("fix", 0, "review_file")
        .edge("fix", 1, "review_dir")
        .edge("review_file", 0, "apply_file")
        .edge("apply_file", 0, "select_item")
        .edge("apply_file", 1, "fix")
        .edge("apply_file", 2, "failed")
        .edge("review_dir", 0, "apply_dir")
        .edge("apply_dir", 0, "select_item")
        .edge("apply_dir", 1, "fix")
        .edge("apply_dir", 2, "failed")
        .edge("review_all", 0, "verify")
        .edge("review_all", 1, "apply_all")
        .edge("apply_all", 0, "select_item")
        .edge("apply_all", 1, "failed")
        .edge("verify", 0, "done")
        .edge("verify", 1, "failed");
    builder
        .build()
        .map_err(|error| RunError::Graph(error.to_string()))
}
