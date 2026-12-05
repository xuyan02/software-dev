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

struct ToolCallingModel {
    calls: Rc<RefCell<usize>>,
}

#[async_trait(?Send)]
impl ModelGateway for ToolCallingModel {
    async fn complete(&self, _request: LlmRequest) -> Result<LlmResponse, ModelError> {
        let mut calls = self.calls.borrow_mut();
        *calls += 1;

        if *calls == 1 {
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
                usage: Usage::default(),
            });
        }

        Ok(LlmResponse {
            message: LlmMessage::assistant(r#"{"summary":"ok"}"#, Vec::new()),
            usage: Usage::default(),
        })
    }
}

struct EchoTool;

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
        _context: &ToolContext,
    ) -> Result<ToolOutput, graph_lang::llm::ToolError> {
        Ok(ToolOutput::json(arguments))
    }
}

#[tokio::test]
async fn llm_node_runs_a_tool_loop() {
    let path = PathBuf::from("/tmp/graph-lang-llm-tool/main.graph");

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
          Review the task.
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
    let mut tools = ToolRegistry::new();
    tools.register(Rc::new(EchoTool)).expect("register tool");

    let calls = Rc::new(RefCell::new(0usize));
    let model = ToolCallingModel {
        calls: Rc::clone(&calls),
    };

    let mut context = graph
        .context()
        .with_model(Rc::new(model), "mock")
        .with_llm_tools(Rc::new(tools));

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

    assert_eq!(*calls.borrow(), 2);
    assert_eq!(output.value, json!({ "summary": "ok" }));
}
