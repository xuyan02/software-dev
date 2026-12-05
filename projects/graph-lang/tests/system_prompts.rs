use async_trait::async_trait;
use graph_lang::def::parse_graph;
use graph_lang::llm::{
    LlmMessage, LlmRequest, LlmResponse, LlmRole, ModelError, ModelGateway, Usage,
};
use graph_lang::loader::{GraphBuilder, MemoryGraphRegistry};
use graph_lang::runtime::TypedValue;
use serde_json::json;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

struct PromptModel {
    requests: Rc<RefCell<Vec<LlmRequest>>>,
}

#[async_trait(?Send)]
impl ModelGateway for PromptModel {
    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, ModelError> {
        self.requests.borrow_mut().push(request);
        Ok(LlmResponse {
            message: LlmMessage::assistant(r#"{"summary":"ok"}"#, Vec::new()),
            usage: Usage::default(),
        })
    }
}

const SOURCE: &str = r#"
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
      system """Inline one."""
      system prompts/extra.md
      system """Inline two."""
      user foundry.code.task """
      Task: {{input.task_id}}
      """
    }

    node foundry.code.review review
    entry review
    exit foundry.code.raw
    edge review -> exit
"#;

#[tokio::test]
async fn multiple_system_prompts_are_rendered_in_order_including_a_file() {
    let path = PathBuf::from("/tmp/graph-lang-system-prompts/main.graph");
    let text_path = PathBuf::from("/tmp/graph-lang-system-prompts/prompts/extra.md");

    let graph_def = parse_graph(SOURCE, path.clone()).expect("parse graph");
    let mut registry = MemoryGraphRegistry::new();
    registry.insert_graph(path.clone(), graph_def);
    registry.insert_text(text_path, "From file: {{input.task_id}}".to_owned());

    let graph = GraphBuilder::new(Arc::new(registry))
        .build(&path)
        .await
        .expect("build graph");
    let requests = Rc::new(RefCell::new(Vec::new()));
    let mut context = graph.context().with_model(
        Rc::new(PromptModel {
            requests: Rc::clone(&requests),
        }),
        "mock",
    );

    graph
        .run(
            &mut context,
            TypedValue {
                schema: "foundry.code.task".to_owned(),
                value: json!({ "task_id": "t1" }),
            },
        )
        .await
        .expect("run graph");

    let requests = requests.borrow();
    let system = &requests[0].messages[0].content;
    assert_eq!(requests[0].messages[0].role, LlmRole::System);
    assert!(
        system.starts_with("Inline one.\n\nFrom file: t1\n\nInline two."),
        "unexpected system prompt: {system}"
    );
}

#[tokio::test]
async fn a_missing_system_prompt_file_fails_the_build() {
    let path = PathBuf::from("/tmp/graph-lang-system-prompts/missing.graph");
    let graph_def = parse_graph(SOURCE, path.clone()).expect("parse graph");
    let mut registry = MemoryGraphRegistry::new();
    registry.insert_graph(path.clone(), graph_def);

    let error = match GraphBuilder::new(Arc::new(registry)).build(&path).await {
        Ok(_) => panic!("missing prompt file should fail the build"),
        Err(error) => error,
    };

    assert!(error.to_string().contains("prompts/extra.md"));
}
