use graph_lang::def::{parse_graph, parse_library};
use graph_lang::loader::{GraphBuilder, MemoryGraphRegistry};
use graph_lang::runtime::TypedValue;
use serde_json::json;
use std::path::PathBuf;
use std::sync::Arc;

#[tokio::test]
async fn loads_imported_libraries_once() {
    let main_path = PathBuf::from("/tmp/graph-lang-import/main.graph");
    let lib_path = PathBuf::from("/tmp/graph-lang-import/code.lib");

    let library_source = r#"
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
    "#;

    let graph_source = r#"
        import "code.lib"

        node foundry.code.increment increment
        entry increment
        exit foundry.code.incremented
        edge increment -> exit
    "#;

    let library = parse_library(library_source, lib_path.clone()).expect("parse library");
    let graph = parse_graph(graph_source, main_path.clone()).expect("parse graph");

    let mut registry = MemoryGraphRegistry::new();
    registry.insert_library(lib_path.clone(), library);
    registry.insert_graph(main_path.clone(), graph);

    let builder = GraphBuilder::new(Arc::new(registry));
    let graph = builder.build(&main_path).await.expect("build graph");
    let mut context = graph.context();

    let output = graph
        .run(
            &mut context,
            TypedValue {
                schema: "foundry.code.number".to_owned(),
                value: json!({ "value": 1 }),
            },
        )
        .await
        .expect("run graph");

    assert_eq!(output.value, json!({ "value": 2 }));
}
