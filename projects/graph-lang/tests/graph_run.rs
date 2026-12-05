use graph_lang::def::parse_graph;
use graph_lang::loader::{GraphBuilder, MemoryGraphRegistry};
use graph_lang::runtime::TypedValue;
use serde_json::json;
use std::path::PathBuf;
use std::sync::Arc;

#[tokio::test]
async fn builds_and_runs_a_fn_graph() {
    let path = PathBuf::from("/tmp/graph-lang-test/main.graph");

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
    let mut context = graph.context();

    let output = graph
        .run(
            &mut context,
            TypedValue {
                schema: "foundry.code.number".to_owned(),
                value: json!({ "value": 41 }),
            },
        )
        .await
        .expect("run graph");

    assert_eq!(output.schema, "foundry.code.incremented");
    assert_eq!(output.value, json!({ "value": 42 }));
}

#[tokio::test]
async fn a_built_graph_reports_its_capsules() {
    use graph_lang::def::CapsuleKind;

    let path = PathBuf::from("/tmp/graph-lang-test/capsules.graph");

    let source = r#"
        capsule shell, browser, service

        schema foundry.code.number {
          "type": "object",
          "required": ["value"],
          "properties": {
            "value": { "type": "integer" }
          }
        }

        def fn foundry.code.identity {
          input foundry.code.number
          output foundry.code.number
          script foundry.code.number """
          return input
          """
        }

        node foundry.code.identity identity
        entry identity
        exit foundry.code.number
        edge identity -> exit
    "#;

    let graph_def = parse_graph(source, path.clone()).expect("parse graph");
    let mut registry = MemoryGraphRegistry::new();
    registry.insert_graph(path.clone(), graph_def);

    let builder = GraphBuilder::new(Arc::new(registry));
    let graph = builder.build(&path).await.expect("build graph");

    assert_eq!(
        graph.capsules(),
        &[
            CapsuleKind::Shell,
            CapsuleKind::Browser,
            CapsuleKind::Service
        ]
    );
}
