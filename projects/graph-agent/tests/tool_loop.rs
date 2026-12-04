mod common;

use async_trait::async_trait;
use common::{EchoTool, NoSkills};
use graph_agent::{
    Agent, Context, Graph, LlmConfig, LlmMessage, LlmNode, LlmParams, LlmResponse, LlmRole,
    LlmRuntime, LlmToolCall, ModelProfileRef, NodeError, PromptTemplate, ScriptedModel, Tool,
    ToolContext, ToolDefinition, ToolError, ToolOutput, ToolRegistry, TransitionIndex,
};
use serde_json::{Value, json};
use std::sync::Arc;

struct FailingTool;

#[async_trait]
impl Tool for FailingTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "fail".to_owned(),
            description: "Fail.".to_owned(),
            input_schema: json!({ "type": "object" }),
        }
    }

    async fn call(
        &self,
        _arguments: Value,
        _context: &ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        Err(ToolError::new(2000, "boom"))
    }
}

struct SummarizeNode {
    system: PromptTemplate,
    user: PromptTemplate,
}

impl LlmNode for SummarizeNode {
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

fn runtime(responses: Vec<LlmResponse>, tools: ToolRegistry) -> (Agent, Arc<ScriptedModel>) {
    let model = Arc::new(ScriptedModel::new(responses));
    let llm = Arc::new(LlmRuntime::new(
        model.clone(),
        Arc::new(tools),
        Arc::new(NoSkills),
    ));
    let graph = Graph::builder("tool-loop")
        .entry("summarize")
        .exit("done")
        .llm_node(
            "summarize",
            SummarizeNode {
                system: PromptTemplate::parse("system").unwrap(),
                user: PromptTemplate::parse("user").unwrap(),
            },
        )
        .edge("summarize", 0, "done")
        .build()
        .unwrap();
    (Agent::new("agent", graph, llm), model)
}

fn context() -> Context {
    let mut context = Context::new();
    context.set_llm_config(
        "summarize",
        LlmConfig {
            model: ModelProfileRef::new("test"),
            shared_system: PromptTemplate::parse("").unwrap(),
            tools: vec!["echo".to_owned()],
            params: LlmParams::default(),
        },
    );
    context
}

fn call(id: &str, name: &str, arguments: Value) -> LlmToolCall {
    LlmToolCall {
        id: id.to_owned(),
        name: name.to_owned(),
        arguments,
        argument_error: None,
    }
}

fn malformed_call(id: &str, name: &str, error: &str) -> LlmToolCall {
    LlmToolCall {
        id: id.to_owned(),
        name: name.to_owned(),
        arguments: json!({}),
        argument_error: Some(error.to_owned()),
    }
}

#[tokio::test]
async fn executes_tool_calls_until_the_model_stops() {
    let mut tools = ToolRegistry::new();
    tools.register(Arc::new(EchoTool)).unwrap();
    let (agent, model) = runtime(
        vec![
            LlmResponse::new(LlmMessage::assistant(
                "",
                vec![call("call-1", "echo", json!({"text": "hello"}))],
            )),
            LlmResponse::new(LlmMessage::assistant(
                json!({"ok": true}).to_string(),
                vec![],
            )),
        ],
        tools,
    );

    let output = agent.run(context(), json!(null)).await.unwrap();
    assert_eq!(output.output, json!({"ok": true}));

    let requests = model.requests();
    assert_eq!(requests.len(), 2);
    let tool_message = requests[1]
        .messages
        .iter()
        .find(|message| message.role == LlmRole::Tool)
        .expect("tool result");
    assert_eq!(tool_message.tool_call_id.as_deref(), Some("call-1"));
    assert_eq!(tool_message.content, "hello");
    assert_eq!(
        requests[0]
            .tools
            .iter()
            .map(|tool| tool.name.as_str())
            .collect::<Vec<_>>(),
        vec!["echo"]
    );
}

#[tokio::test]
async fn tool_errors_are_returned_to_the_model() {
    let mut tools = ToolRegistry::new();
    tools.register(Arc::new(FailingTool)).unwrap();
    let (agent, model) = runtime(
        vec![
            LlmResponse::new(LlmMessage::assistant(
                "",
                vec![call("call-1", "fail", json!({}))],
            )),
            LlmResponse::new(LlmMessage::assistant(
                json!({"ok": true}).to_string(),
                vec![],
            )),
        ],
        tools,
    );
    let mut context = context();
    context.set_llm_config(
        "summarize",
        LlmConfig {
            model: ModelProfileRef::new("test"),
            shared_system: PromptTemplate::parse("").unwrap(),
            tools: vec!["fail".to_owned()],
            params: LlmParams::default(),
        },
    );

    agent.run(context, json!(null)).await.unwrap();
    let requests = model.requests();
    let tool_message = requests[1]
        .messages
        .iter()
        .find(|message| message.role == LlmRole::Tool)
        .expect("tool result");
    let error: Value = serde_json::from_str(&tool_message.content).unwrap();
    assert_eq!(error["error"]["code"], 2000);
    assert_eq!(error["error"]["message"], "boom");
}

#[tokio::test]
async fn invalid_tool_arguments_are_returned_to_the_model() {
    let mut tools = ToolRegistry::new();
    tools.register(Arc::new(EchoTool)).unwrap();
    let (agent, model) = runtime(
        vec![
            LlmResponse::new(LlmMessage::assistant(
                "",
                vec![malformed_call(
                    "call-1",
                    "echo",
                    "arguments are not valid JSON: expected ',' or ']'",
                )],
            )),
            LlmResponse::new(LlmMessage::assistant(
                json!({"ok": true}).to_string(),
                vec![],
            )),
        ],
        tools,
    );

    agent.run(context(), json!(null)).await.unwrap();
    let requests = model.requests();
    assert_eq!(requests.len(), 2);
    let tool_message = requests[1]
        .messages
        .iter()
        .find(|message| message.role == LlmRole::Tool)
        .expect("tool result");
    assert_eq!(tool_message.tool_call_id.as_deref(), Some("call-1"));
    let error: Value = serde_json::from_str(&tool_message.content).unwrap();
    assert_eq!(error["tool"], "echo");
    assert_eq!(
        error["error"]["code"],
        graph_agent::codes::INVALID_ARGUMENTS
    );
    assert!(
        error["error"]["message"]
            .as_str()
            .unwrap()
            .contains("expected ',' or ']'")
    );
}

#[tokio::test]
async fn tools_not_enabled_for_the_node_are_denied() {
    let mut tools = ToolRegistry::new();
    tools.register(Arc::new(EchoTool)).unwrap();
    tools.register(Arc::new(FailingTool)).unwrap();
    let (agent, model) = runtime(
        vec![
            LlmResponse::new(LlmMessage::assistant(
                "",
                vec![call("call-1", "fail", json!({}))],
            )),
            LlmResponse::new(LlmMessage::assistant(
                json!({"ok": true}).to_string(),
                vec![],
            )),
        ],
        tools,
    );

    agent.run(context(), json!(null)).await.unwrap();
    let requests = model.requests();
    let tool_message = requests[1]
        .messages
        .iter()
        .find(|message| message.role == LlmRole::Tool)
        .expect("tool result");
    let error: Value = serde_json::from_str(&tool_message.content).unwrap();
    assert_eq!(error["error"]["code"], graph_agent::codes::DENIED);
}

#[tokio::test]
async fn a_model_that_keeps_calling_tools_stops_at_the_round_budget() {
    let mut tools = ToolRegistry::new();
    tools.register(Arc::new(EchoTool)).unwrap();
    // The model never stops asking for a tool. Without a bound the node would
    // run one billable request plus one tool execution per round, forever.
    let responses = (0..16)
        .map(|_| {
            LlmResponse::new(LlmMessage::assistant(
                "",
                vec![call("call-1", "echo", json!({"text": "again"}))],
            ))
        })
        .collect();
    let (agent, model) = runtime(responses, tools);
    let mut context = Context::new();
    context.set_llm_config(
        "summarize",
        LlmConfig {
            model: ModelProfileRef::new("test"),
            shared_system: PromptTemplate::parse("").unwrap(),
            tools: vec!["echo".to_owned()],
            params: LlmParams {
                max_tool_rounds: Some(3),
                ..Default::default()
            },
        },
    );

    let error = agent.run(context, json!(null)).await.expect_err("run");

    assert!(
        error.to_string().contains("3 tool rounds"),
        "unexpected error: {error}"
    );
    // Three tool rounds plus the request that followed the last one.
    assert_eq!(model.request_count(), 4);
}
