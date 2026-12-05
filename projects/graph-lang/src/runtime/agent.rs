use super::context::Context;
use super::graph::Graph;
use super::tools::ToolRuntime;
use super::typed_value::{NodeError, TypedValue};
use crate::llm::{LlmParams, ModelGateway, ToolRegistry};
use std::rc::Rc;

/// A named graph plus the runtime capabilities it should use by default.
pub struct Agent {
    name: String,
    graph: Graph,
    model: Option<Rc<dyn ModelGateway>>,
    model_name: String,
    llm_params: LlmParams,
    llm_tools: Option<Rc<ToolRegistry>>,
    tools: Option<Rc<dyn ToolRuntime>>,
}

impl Agent {
    pub fn new(name: impl Into<String>, graph: Graph) -> Self {
        Self {
            name: name.into(),
            graph,
            model: None,
            model_name: String::new(),
            llm_params: LlmParams::default(),
            llm_tools: None,
            tools: None,
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn graph(&self) -> &Graph {
        &self.graph
    }

    /// Capsules this agent's graph needs.
    pub fn capsules(&self) -> &[crate::def::CapsuleKind] {
        self.graph.capsules()
    }

    pub fn into_graph(self) -> Graph {
        self.graph
    }

    pub fn with_model(
        mut self,
        model: Rc<dyn ModelGateway>,
        model_name: impl Into<String>,
    ) -> Self {
        self.model = Some(model);
        self.model_name = model_name.into();
        self
    }

    pub fn with_llm_params(mut self, params: LlmParams) -> Self {
        self.llm_params = params;
        self
    }

    pub fn with_llm_tools(mut self, tools: Rc<ToolRegistry>) -> Self {
        self.llm_tools = Some(tools);
        self
    }

    pub fn with_tools(mut self, tools: Rc<dyn ToolRuntime>) -> Self {
        self.tools = Some(tools);
        self
    }

    /// Build a context carrying this agent's default runtime dependencies.
    pub fn context(&self) -> Context {
        let mut context = self.graph.context();
        context.model = self.model.clone();
        context.model_name = self.model_name.clone();
        context.llm_params = self.llm_params.clone();
        context.llm_tools = self.llm_tools.clone();
        context.tools = self.tools.clone();
        context
    }

    /// Run with a caller-provided context.
    pub async fn run(
        &self,
        context: &mut Context,
        input: TypedValue,
    ) -> Result<TypedValue, NodeError> {
        self.graph.run(context, input).await
    }

    /// Run with a fresh context built from this agent's defaults.
    pub async fn run_default(&self, input: TypedValue) -> Result<TypedValue, NodeError> {
        let mut context = self.context();
        self.graph.run(&mut context, input).await
    }
}
