use foundry_agent_runtime::graph_runtime::run_graph;
use foundry_agent_runtime::{AgentRunRequest, AgentRuntime};
use graph_lang::llm::{LlmMessage, LlmResponse, ScriptedModel, ToolRegistry, Usage};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

struct DoneModel;

#[async_trait::async_trait(?Send)]
impl graph_lang::llm::ModelGateway for DoneModel {
    async fn complete(
        &self,
        _request: graph_lang::llm::LlmRequest,
    ) -> Result<graph_lang::llm::LlmResponse, graph_lang::llm::ModelError> {
        Ok(LlmResponse {
            message: LlmMessage::assistant(r#"{"message":"done"}"#, Vec::new()),
            usage: Usage::default(),
        })
    }
}

#[tokio::test]
async fn runs_an_agent_graph_with_graph_lang_only() {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../agents/triage/classifier.graph");
    let model = Rc::new(ScriptedModel::new(vec![LlmResponse {
        message: LlmMessage::assistant(r#"{"message":"done"}"#, Vec::new()),
        usage: Usage::default(),
    }]));
    let request = AgentRunRequest::new(
        "agent-1",
        "task-1",
        "You classify Issues.",
        "Process the pending Issues.",
    );

    let result = run_graph(
        "triage:classifier",
        &path,
        model,
        Rc::new(ToolRegistry::new()),
        &request,
    )
    .await
    .expect("run graph");

    assert_eq!(result.final_message.as_deref(), Some("done"));
}

#[tokio::test(flavor = "multi_thread")]
async fn agent_runtime_runs_the_graph_from_a_spawned_agentd_task() {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../agents/triage/classifier.graph");
    let model: Arc<dyn graph_lang::llm::ModelGateway + Send + Sync> = Arc::new(DoneModel);
    let runtime = AgentRuntime::new(
        "triage:classifier",
        path,
        model,
        Arc::new(foundry_agent_runtime::ToolRegistry::new()),
    );
    let request = AgentRunRequest::new("agent-1", "task-1", "You classify.", "Do it.");

    let result = runtime.run(request).await.expect("run graph");
    assert_eq!(result.final_message.as_deref(), Some("done"));
}
