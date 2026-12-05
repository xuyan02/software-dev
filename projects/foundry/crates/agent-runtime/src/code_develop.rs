//! Code-develop agent graph.
//!
//! The LLM does the implementation, but the workspace is prepared
//! deterministically first: the Arche repository is cloned or fetched, then
//! `arche source fetch` synchronizes the project's Git worktree.

use crate::tool_shell::quote;
use crate::workspace::{self, Commands, Project, ToolCommands};
use crate::{AgentRunRequest, RunError, RunResult};
use async_trait::async_trait;
use graph_agent::{
    Agent, Context, Graph, LlmConfig, LlmNode, LlmParams, LlmRuntime, ModelGateway,
    ModelProfileRef, Node, NodeError, PromptTemplate, ToolRegistry, TransitionIndex,
};
use serde_json::{Value, json};
use std::sync::Arc;

const PREPARE_NODE: &str = "code_prepare";
const AGENT_NODE: &str = "agent";
const DONE_EXIT: &str = "done";
const FAILED_EXIT: &str = "failed";

pub async fn run(
    model: Arc<dyn ModelGateway>,
    tools: Arc<ToolRegistry>,
    request: AgentRunRequest,
) -> Result<RunResult, RunError> {
    let system = PromptTemplate::literal(request.system_prompt.clone());
    let user = PromptTemplate::parse(include_str!("../prompts/generic/llm.user.md"))
        .map_err(|error| RunError::Graph(error.to_string()))?;
    let graph = Graph::builder("code-develop")
        .entry(PREPARE_NODE)
        .exit(DONE_EXIT)
        .exit(FAILED_EXIT)
        .node(PREPARE_NODE, CodePrepareNode)
        .llm_node(AGENT_NODE, PromptNode { system, user })
        .edge(PREPARE_NODE, 0, AGENT_NODE)
        .edge(PREPARE_NODE, 1, FAILED_EXIT)
        .edge(AGENT_NODE, 0, DONE_EXIT)
        .build()
        .map_err(|error| RunError::Graph(error.to_string()))?;

    let rendered_context = request.context.render();
    let user_input = if rendered_context.is_empty() {
        request.user_message.clone()
    } else {
        format!("{rendered_context}\n\n{}", request.user_message)
    };
    let mut context = Context::new();
    context
        .set_var("task_id", request.task_id.clone())
        .map_err(|error| RunError::Graph(error.to_string()))?;
    if let Some(project_id) = &request.project_id {
        context
            .set_var("project_id", project_id.clone())
            .map_err(|error| RunError::Graph(error.to_string()))?;
    }
    context.set_llm_config(
        AGENT_NODE,
        LlmConfig {
            model: ModelProfileRef::new(""),
            shared_system: PromptTemplate::literal(""),
            tools: tools.names(),
            params: LlmParams::default(),
        },
    );
    context.set_tool_context(graph_agent::ToolContext {
        run_id: request.task_id.clone(),
        agent_id: Some(request.agent_id.clone()),
        task_id: Some(request.task_id.clone()),
        project_id: request.project_id.clone(),
    });
    let llm = Arc::new(LlmRuntime::new(
        model,
        tools,
        Arc::new(crate::skills::NoSkills),
    ));
    let agent = Agent::new("code-develop", graph, llm);
    let output = agent
        .run(context, Value::String(user_input))
        .await
        .map_err(|error| RunError::Graph(error.to_string()))?;
    if output.exit.as_str() == FAILED_EXIT {
        return Err(RunError::Graph(output.output.to_string()));
    }
    let final_message = output
        .output
        .get("message")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| output.output.as_str().map(str::to_owned))
        .unwrap_or_else(|| output.output.to_string());
    Ok(RunResult {
        final_message: Some(final_message),
    })
}

struct CodePrepareNode;

#[async_trait]
impl Node for CodePrepareNode {
    async fn run(&self, _input: Value, ctx: &mut Context) -> Result<Value, NodeError> {
        match prepare(ctx).await {
            Ok(result) => Ok(result),
            Err(error) => Ok(json!({ "failed": true, "error": error })),
        }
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

async fn prepare(ctx: &mut Context) -> Result<Value, String> {
    let project = Project::read(ctx)
        .await
        .map_err(|error| error.to_string())?;
    // The design checkout and the Git worktree are prepared by the shared
    // workspace rules, not by this stage: the same `/home/project` is handed to
    // every later node.
    let mut commands = ToolCommands(ctx);
    workspace::ensure_cloned(&mut commands, &project, None).await?;
    workspace::align_source(&mut commands, &project).await?;
    let worktree = commands
        .run(&format!(
            "git -C {} rev-parse --is-inside-work-tree",
            quote(workspace::WORKSPACE)
        ))
        .await?;
    if !worktree.ok() {
        return Err("arche source fetch did not create a Git worktree".to_owned());
    }
    workspace::publish(ctx, &project, None).map_err(|error| error.to_string())?;
    Ok(json!({
        "failed": false,
        "workspace": workspace::WORKSPACE,
        "arche_workspace": workspace::WORKSPACE,
        "arche_branch": project.arche_branch,
    }))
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
