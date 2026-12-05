use graph_lang::def::parse_graph;
use graph_lang::loader::{GraphBuilder, MemoryGraphRegistry};
use graph_lang::runtime::{Agent, TypedValue};
use serde_json::json;
use std::path::PathBuf;
use std::sync::Arc;

#[tokio::test]
async fn agent_wraps_a_graph_and_runs_with_default_context() {
    let path = PathBuf::from("/tmp/graph-lang-agent/main.graph");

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
          return { value = input.value + 1 }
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
    let agent = Agent::new("increment", graph);

    assert_eq!(agent.name(), "increment");

    let output = agent
        .run_default(TypedValue {
            schema: "foundry.code.number".to_owned(),
            value: json!({ "value": 9 }),
        })
        .await
        .expect("run agent");

    assert_eq!(output.value, json!({ "value": 10 }));
}
