use graph_lang::def::parse_graph;
use graph_lang::llm::ToolContext;
use graph_lang::loader::{GraphBuilder, MemoryGraphRegistry};
use graph_lang::runtime::{ToolRuntime, TypedValue};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

struct EchoTool;

#[async_trait::async_trait(?Send)]
impl ToolRuntime for EchoTool {
    async fn call(
        &self,
        name: &str,
        arguments: &Value,
        _context: &ToolContext,
    ) -> Result<Value, String> {
        Ok(json!({
            "name": name,
            "arguments": arguments,
        }))
    }
}

#[tokio::test]
async fn fn_node_can_call_a_tool() {
    let path = PathBuf::from("/tmp/graph-lang-fn-tool/main.graph");

    let source = r#"
        schema foundry.code.number {
          "type": "object",
          "required": ["value"],
          "properties": {
            "value": { "type": "integer" }
          }
        }

        schema foundry.code.incremented {
          "type": "object",
          "required": ["value"],
          "properties": {
            "value": { "type": "integer" }
          }
        }

        def fn foundry.code.increment {
          input foundry.code.number
          output foundry.code.incremented
          script foundry.code.number """
          local result = tool("echo", { value = input.value })
          return { value = result.arguments.value + 1 }
          """
        }

        node foundry.code.increment increment
        entry increment
        exit foundry.code.incremented
        edge increment -> exit
    "#;

    let graph_def = parse_graph(source, path.clone()).expect("parse graph");
    let mut registry = MemoryGraphRegistry::new();
    registry.insert_graph(path.clone(), graph_def);

    let builder = GraphBuilder::new(Arc::new(registry));
    let graph = builder.build(&path).await.expect("build graph");
    let mut context = graph.context().with_tools(Rc::new(EchoTool));

    let output = graph
        .run(
            &mut context,
            TypedValue {
                schema: "foundry.code.number".to_owned(),
                value: json!({ "value": 9 }),
            },
        )
        .await
        .expect("run graph");

    assert_eq!(output.value, json!({ "value": 10 }));
}
