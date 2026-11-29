//! Code-develop agent graph.
//!
//! The LLM does the implementation, but the workspace is prepared
//! deterministically first: the Arche repository is cloned or fetched, then
//! `arche source fetch` synchronizes the project's Git worktree.

use crate::quality_stage::{is_healthy, project_info, shell_ok, shell_run};
use crate::tool_shell::quote;
use crate::{AgentRunRequest, RunError, RunResult};
use async_trait::async_trait;
use graph_agent::{
    Agent, Context, Graph, LlmConfig, LlmNode, LlmParams, LlmRuntime, ModelGateway,
    ModelProfileRef, Node, NodeError, PromptTemplate, SkillError, SkillRegistry, ToolRegistry,
    TransitionIndex,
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
    let llm = Arc::new(LlmRuntime::new(model, tools, Arc::new(NoSkills)));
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
    let project = project_info(ctx).await.map_err(|error| error.to_string())?;
    let url = project
        .get("arche_url")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let arche_branch = project
        .get("arche_branch")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    if url.trim().is_empty() {
        return Err("project has no Arche design remote".to_owned());
    }

    let workspace = "/home/project".to_owned();
    let arche_workspace = workspace.clone();
    let exists = shell_ok(ctx, format!("test -d {}", quote(&workspace))).await?;
    let healthy = exists && is_healthy(ctx, &arche_workspace, &url).await?;
    if exists && !healthy {
        shell_run(ctx, format!("rm -rf {}", quote(&workspace))).await?;
    }
    if !exists || !healthy {
        shell_run(ctx, format!("mkdir -p {}", quote(&workspace))).await?;
        let clone = if arche_branch.trim().is_empty() {
            format!("arche clone {} {}", quote(&url), quote(&arche_workspace))
        } else {
            format!(
                "arche clone {} {} --branch {}",
                quote(&url),
                quote(&arche_workspace),
                quote(&arche_branch)
            )
        };
        shell_run(ctx, clone).await?;
    } else {
        shell_run(
            ctx,
            format!("cd {} && arche fetch", quote(&arche_workspace)),
        )
        .await?;
    }

    shell_run(
        ctx,
        format!("cd {} && arche source fetch", quote(&arche_workspace)),
    )
    .await?;
    if !shell_ok(
        ctx,
        format!(
            "git -C {} rev-parse --is-inside-work-tree",
            quote(&workspace)
        ),
    )
    .await?
    {
        return Err("arche source fetch did not create a Git worktree".to_owned());
    }

    set_context_vars(ctx, &project)?;
    Ok(json!({
        "failed": false,
        "workspace": workspace,
        "arche_workspace": arche_workspace,
        "arche_branch": arche_branch,
    }))
}

fn set_context_vars(ctx: &mut Context, project: &Value) -> Result<(), String> {
    for (var, field) in [
        ("project_id", "id"),
        ("arche_url", "arche_url"),
        ("arche_branch", "arche_branch"),
        ("git_branch", "git_branch"),
    ] {
        if let Some(value) = project.get(field).and_then(Value::as_str) {
            ctx.set_var(var, value.to_owned())
                .map_err(|error| error.to_string())?;
        }
    }
    ctx.set_var("workspace", "/home/project".to_owned())
        .map_err(|error| error.to_string())?;
    ctx.set_var("arche_workspace", "/home/project".to_owned())
        .map_err(|error| error.to_string())?;
    Ok(())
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
