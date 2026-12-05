use super::tools::ToolRuntime;
use super::typed_value::NodeError;
use crate::llm::{LlmParams, ModelGateway, ToolRegistry};
use crate::schema::{SchemaDef, SchemaId};
use serde_json::Value;
use std::collections::HashMap;
use std::rc::Rc;

pub struct Context {
    pub schemas: Rc<HashMap<SchemaId, SchemaDef>>,
    pub model: Option<Rc<dyn ModelGateway>>,
    pub model_name: String,
    pub llm_params: LlmParams,
    pub llm_tools: Option<Rc<ToolRegistry>>,
    pub tools: Option<Rc<dyn ToolRuntime>>,
    pub task: Value,
    pub state: Value,
    pub max_steps: usize,
}

impl Context {
    pub fn new(schemas: Rc<HashMap<SchemaId, SchemaDef>>) -> Self {
        Self {
            schemas,
            model: None,
            model_name: String::new(),
            llm_params: LlmParams::default(),
            llm_tools: None,
            tools: None,
            task: Value::Null,
            state: Value::Object(Default::default()),
            max_steps: 1000,
        }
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

    pub fn validate(&self, schema: &str, value: &Value) -> Result<(), NodeError> {
        let definition = self
            .schemas
            .get(schema)
            .ok_or_else(|| NodeError::UnknownSchema(schema.to_owned()))?;

        definition
            .validate(value)
            .map_err(|error| NodeError::InvalidOutput {
                schema: schema.to_owned(),
                message: format!("{}: {}", error.pointer, error.message),
            })
    }

    pub fn match_input(&self, schemas: &[SchemaId], value: &Value) -> Option<SchemaId> {
        schemas
            .iter()
            .find(|schema| self.validate(schema, value).is_ok())
            .cloned()
    }
}
