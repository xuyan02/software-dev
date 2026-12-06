use graph_lang::loader::{FileGraphRegistry, GraphBuilder};
use graph_lang::runtime::TypedValue;
use serde_json::json;
use std::sync::Arc;

#[tokio::test]
async fn loads_a_graph_and_library_from_disk() {
    let directory =
        std::env::temp_dir().join(format!("graph-lang-file-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).expect("create temp directory");

    let library_path = directory.join("code.lib");
    let graph_path = directory.join("main.graph");

    std::fs::write(
        &library_path,
        r#"
        schema fornax.code.number {
          "type": "object",
          "required": ["value"],
          "properties": {
            "value": { "type": "integer" }
          }
        }

        schema fornax.code.incremented {
          "type": "object",
          "required": ["value"],
          "properties": {
            "value": { "type": "integer" }
          }
        }

        def fn fornax.code.increment {
          input fornax.code.number
          output fornax.code.incremented
          script fornax.code.number """
          return { value = input.value + 1 }
          """
        }
        "#,
    )
    .expect("write library");

    std::fs::write(
        &graph_path,
        r#"
        import "code.lib"

        node fornax.code.increment increment
        entry increment
        exit fornax.code.incremented
        edge increment -> exit
        "#,
    )
    .expect("write graph");

    let builder = GraphBuilder::new(Arc::new(FileGraphRegistry::new()));
    let graph = builder.build(&graph_path).await.expect("build graph");
    let mut context = graph.context();

    let output = graph
        .run(
            &mut context,
            TypedValue {
                schema: "fornax.code.number".to_owned(),
                value: json!({ "value": 5 }),
            },
        )
        .await
        .expect("run graph");

    assert_eq!(output.value, json!({ "value": 6 }));

    let _ = std::fs::remove_dir_all(&directory);
}
