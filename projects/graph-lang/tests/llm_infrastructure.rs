use async_trait::async_trait;
use graph_lang::def::parse_graph;
use graph_lang::llm::{
    LlmMessage, LlmRequest, LlmResponse, LlmToolCall, ModelError, ModelGateway, Tool, ToolContext,
    ToolDefinition, ToolOutput, ToolRegistry, Usage,
};
use graph_lang::loader::{GraphBuilder, MemoryGraphRegistry};
use graph_lang::runtime::TypedValue;
use serde_json::{Value, json};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

struct CapturingModel {
    requests: Rc<RefCell<Vec<LlmRequest>>>,
}

#[async_trait(?Send)]
impl ModelGateway for CapturingModel {
    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, ModelError> {
        let mut requests = self.requests.borrow_mut();
        requests.push(request);
        let round = requests.len();

        if round == 1 {
            return Ok(LlmResponse {
                message: LlmMessage::assistant(
                    "",
                    vec![LlmToolCall {
                        id: "call-1".to_owned(),
                        name: "echo".to_owned(),
                        arguments: json!({ "text": "hi" }),
                        argument_error: None,
                    }],
                ),
                usage: Usage {
                    input_tokens: 10,
                    output_tokens: 3,
                },
            });
        }

        Ok(LlmResponse {
            message: LlmMessage::assistant(r#"{"summary":"ok"}"#, Vec::new()),
            usage: Usage {
                input_tokens: 10,
                output_tokens: 3,
            },
        })
    }
}

struct EchoTool {
    seen: Rc<RefCell<Option<ToolContext>>>,
}

#[async_trait(?Send)]
impl Tool for EchoTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "echo".to_owned(),
            description: "Echo arguments".to_owned(),
            input_schema: json!({ "type": "object" }),
        }
    }

    async fn call(
        &self,
        arguments: Value,
        context: &ToolContext,
    ) -> Result<ToolOutput, graph_lang::llm::ToolError> {
        *self.seen.borrow_mut() = Some(context.clone());
        Ok(ToolOutput::json(arguments))
    }
}

struct IgnoredTool;

#[async_trait(?Send)]
impl Tool for IgnoredTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "ignored".to_owned(),
            description: "Registered but not called by the model".to_owned(),
            input_schema: json!({ "type": "object" }),
        }
    }

    async fn call(
        &self,
        _arguments: Value,
        _context: &ToolContext,
    ) -> Result<ToolOutput, graph_lang::llm::ToolError> {
        Ok(ToolOutput::text("should not run"))
    }
}

#[tokio::test]
async fn llm_nodes_see_ctx_and_use_the_registered_tools() {
    let path = PathBuf::from("/tmp/graph-lang-infra/main.graph");

    let source = r#"
        schema foundry.code.task {
          "type": "object",
          "required": ["task_id"],
          "properties": {
            "task_id": { "type": "string" }
          }
        }

        schema foundry.code.raw {
          "type": "object",
          "required": ["summary"],
          "properties": {
            "summary": { "type": "string" }
          }
        }

        def llm foundry.code.review {
          input foundry.code.task
          output foundry.code.raw
          system """
          Context: {{ctx.task.task_id}}
          """
          user foundry.code.task """
          Task: {{input.task_id}}
          """
        }

        node foundry.code.review review
        entry review
        exit foundry.code.raw
        edge review -> exit
    "#;

    let graph_def = parse_graph(source, path.clone()).expect("parse graph");
    let mut registry = MemoryGraphRegistry::new();
    registry.insert_graph(path.clone(), graph_def);

    let builder = GraphBuilder::new(Arc::new(registry));
    let graph = builder.build(&path).await.expect("build graph");

    let seen = Rc::new(RefCell::new(None));
    let mut tools = ToolRegistry::new();
    tools
        .register(Rc::new(EchoTool {
            seen: Rc::clone(&seen),
        }))
        .expect("register echo");
    tools
        .register(Rc::new(IgnoredTool))
        .expect("register ignored");

    let requests = Rc::new(RefCell::new(Vec::new()));
    let mut context = graph
        .context()
        .with_model(
            Rc::new(CapturingModel {
                requests: Rc::clone(&requests),
            }),
            "mock",
        )
        .with_llm_tools(Rc::new(tools))
        .with_tool_context(ToolContext {
            run_id: "run-1".to_owned(),
            agent_id: Some("agent-1".to_owned()),
            task_id: Some("task-1".to_owned()),
            project_id: Some("project-1".to_owned()),
        });
    context.task = json!({ "task_id": "ctx-1" });

    let output = graph
        .run(
            &mut context,
            TypedValue {
                schema: "foundry.code.task".to_owned(),
                value: json!({ "task_id": "t1" }),
            },
        )
        .await
        .expect("run graph");

    assert_eq!(output.value, json!({ "summary": "ok" }));

    let requests = requests.borrow();
    assert_eq!(requests.len(), 2);
    assert!(requests[0].messages[0].content.contains("Context: ctx-1"));
    assert_eq!(
        requests[0]
            .tools
            .iter()
            .map(|tool| tool.name.as_str())
            .collect::<Vec<_>>(),
        vec!["echo", "ignored"]
    );

    assert_eq!(
        seen.borrow().as_ref().expect("tool context").run_id,
        "run-1"
    );
    assert_eq!(
        context.usage(),
        Usage {
            input_tokens: 20,
            output_tokens: 6,
        }
    );
}
