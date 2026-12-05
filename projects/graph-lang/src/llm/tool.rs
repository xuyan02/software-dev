use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::rc::Rc;

pub mod codes {
    pub const UNKNOWN_TOOL: u32 = 1;
    pub const INVALID_ARGUMENTS: u32 = 2;
    pub const DENIED: u32 = 3;
    pub const TIMEOUT: u32 = 4;
    pub const CANCELLED: u32 = 5;
    pub const NOT_FOUND: u32 = 6;
}

/// Runtime information a tool may need.
///
/// This is graph-lang's tool context, not a copy of graph-agent's. It is
/// filled by whoever starts a run and is carried in [`crate::runtime::Context`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolContext {
    #[serde(default)]
    pub run_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolImage {
    pub media_type: String,
    pub data_base64: String,
}

/// The result of one tool call.
///
/// `content` is what the model sees. `structured` keeps a machine-readable
/// value for callers that need more than the rendered text, and `images`
/// travel back to the model as a follow-up user message.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolOutput {
    pub content: String,
    pub is_error: bool,
    pub images: Vec<ToolImage>,
    pub structured: Option<Value>,
}

impl ToolOutput {
    pub fn text(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: false,
            images: Vec::new(),
            structured: None,
        }
    }

    pub fn json(value: Value) -> Self {
        Self {
            content: value.to_string(),
            is_error: false,
            images: Vec::new(),
            structured: Some(value),
        }
    }

    pub fn error(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: true,
            images: Vec::new(),
            structured: None,
        }
    }

    pub fn with_structured(mut self, structured: Value) -> Self {
        self.structured = Some(structured);
        self
    }

    pub fn with_images(mut self, images: Vec<ToolImage>) -> Self {
        self.images = images;
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[error("tool error {code}: {message}")]
pub struct ToolError {
    /// Stable machine-readable code. Common codes are 1..=999; tool-specific
    /// codes start at 1000.
    pub code: u32,
    pub message: String,
}

impl ToolError {
    pub fn new(code: u32, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn unknown(name: &str) -> Self {
        Self::new(codes::UNKNOWN_TOOL, format!("unknown tool `{name}`"))
    }
}

#[async_trait(?Send)]
pub trait Tool {
    fn definition(&self) -> ToolDefinition;

    async fn call(&self, arguments: Value, context: &ToolContext) -> Result<ToolOutput, ToolError>;
}

#[derive(Debug, thiserror::Error)]
pub enum RegistryError {
    #[error("duplicate tool `{0}`")]
    DuplicateTool(String),
}

#[derive(Clone, Default)]
pub struct ToolRegistry {
    tools: BTreeMap<String, Rc<dyn Tool>>,
    /// Definitions are captured once, at registration. A tool builds its
    /// definition on every call, and every LLM request in a tool loop would
    /// otherwise rebuild the same schema.
    definitions: BTreeMap<String, ToolDefinition>,
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, tool: Rc<dyn Tool>) -> Result<(), RegistryError> {
        let definition = tool.definition();
        let name = definition.name.clone();

        if self.tools.contains_key(&name) {
            return Err(RegistryError::DuplicateTool(name));
        }

        self.definitions.insert(name.clone(), definition);
        self.tools.insert(name, tool);
        Ok(())
    }

    pub fn get(&self, name: &str) -> Option<Rc<dyn Tool>> {
        self.tools.get(name).cloned()
    }

    pub fn names(&self) -> Vec<String> {
        self.tools.keys().cloned().collect()
    }

    pub fn definition(&self, name: &str) -> Result<ToolDefinition, ToolError> {
        self.definitions
            .get(name)
            .cloned()
            .ok_or_else(|| ToolError::unknown(name))
    }

    pub fn definitions(&self) -> Vec<ToolDefinition> {
        self.definitions.values().cloned().collect()
    }

    pub async fn call(
        &self,
        name: &str,
        arguments: Value,
        context: &ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        let tool = self.get(name).ok_or_else(|| ToolError::unknown(name))?;

        tool.call(arguments, context).await
    }
}
