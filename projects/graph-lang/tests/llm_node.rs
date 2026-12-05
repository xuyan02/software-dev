use async_trait::async_trait;
use graph_lang::def::parse_graph;
use graph_lang::llm::{LlmMessage, LlmRequest, LlmResponse, ModelError, ModelGateway, Usage};
use graph_lang::loader::{GraphBuilder, MemoryGraphRegistry};
use graph_lang::runtime::TypedValue;
use serde_json::json;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

struct MockLlm;

#[async_trait(?Send)]
impl ModelGateway for MockLlm {
    async fn complete(&self, _request: LlmRequest) -> Result<LlmResponse, ModelError> {
        Ok(LlmResponse {
            message: LlmMessage::assistant(r#"{"summary":"ok"}"#, Vec::new()),
            usage: Usage::default(),
        })
    }
}

#[tokio::test]
async fn runs_an_llm_node_with_raw_schema_and_transform() {
    let path = PathBuf::from("/tmp/graph-lang-llm/main.graph");

    let source = r##"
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

        schema foundry.code.report {
          "type": "object",
          "required": ["task_id", "summary"],
          "properties": {
            "task_id": { "type": "string" },
            "summary": { "type": "string" }
          }
        }

        def llm foundry.code.review {
          input foundry.code.task
          output foundry.code.report
          llm foundry.code.raw

          system """
          Review the task.
          """

          user foundry.code.task """
          Task: {{input.task_id}}
          """

          transform {
            task_id: input.task_id
            summary: llm.summary
          }
        }

        node foundry.code.review review
        entry review
        exit foundry.code.report
        edge review -> exit
    "##;

    let graph_def = parse_graph(source, path.clone()).expect("parse graph");
    let mut registry = MemoryGraphRegistry::new();
    registry.insert_graph(path.clone(), graph_def);

    let builder = GraphBuilder::new(Arc::new(registry));
    let graph = builder.build(&path).await.expect("build graph");
    let mut context = graph.context().with_model(Rc::new(MockLlm), "mock");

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

    assert_eq!(output.value, json!({ "task_id": "t1", "summary": "ok" }));
}
