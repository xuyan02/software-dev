//! Tool definitions, execution and lookup.
//!
//! A tool is a named asynchronous operation with a JSON input schema. The
//! registry is assembled once per run and shared by LLM nodes and
//! deterministic nodes. Tool failures use a stable numeric code plus a
//! human-readable message; the tool name and code together identify an error.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::Arc;

/// Common tool-framework error codes. Tool-specific codes start at 1000 and
/// are only meaningful together with the tool name.
pub mod codes {
    pub const UNKNOWN_TOOL: u32 = 1;
    pub const INVALID_ARGUMENTS: u32 = 2;
    pub const DENIED: u32 = 3;
    pub const TIMEOUT: u32 = 4;
    pub const CANCELLED: u32 = 5;
    pub const NOT_FOUND: u32 = 6;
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolOutput {
    /// Textual result shown to the model and returned to deterministic nodes.
    pub content: String,
    /// When true, the result is a model-visible tool failure.
    #[serde(default)]
    pub is_error: bool,
    /// Images are appended to the conversation after the text result.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<ToolImage>,
    /// Optional machine-readable result for callers that need more than the
    /// rendered text, such as a shell exit code and streams.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structured: Option<Value>,
}

impl ToolOutput {
    pub fn success(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: false,
            images: Vec::new(),
            structured: None,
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
    /// Human/agent-readable explanation.
    pub message: String,
}

impl ToolError {
    pub fn new(code: u32, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    /// Foundry-compatible constructor for tool argument errors.
    #[allow(non_snake_case)]
    pub fn InvalidArguments(message: impl Into<String>) -> Self {
        Self::new(codes::INVALID_ARGUMENTS, message)
    }

    /// Foundry-compatible constructor for general tool failures.
    #[allow(non_snake_case)]
    pub fn Failed(message: impl Into<String>) -> Self {
        Self::new(1000, message)
    }

    /// Foundry-compatible constructor for unknown tools.
    #[allow(non_snake_case)]
    pub fn Unknown(name: impl Into<String>) -> Self {
        let name = name.into();
        Self::new(codes::UNKNOWN_TOOL, format!("unknown tool: {name}"))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolContext {
    pub run_id: String,
    pub agent_id: Option<String>,
    pub task_id: Option<String>,
    pub project_id: Option<String>,
}

#[async_trait]
pub trait Tool: Send + Sync {
    fn definition(&self) -> ToolDefinition;

    async fn call(&self, arguments: Value, context: &ToolContext) -> Result<ToolOutput, ToolError>;
}

#[derive(Debug, thiserror::Error)]
pub enum RegistryError {
    #[error("tool already registered: {0}")]
    DuplicateTool(String),
}

#[derive(Clone, Default)]
pub struct ToolRegistry {
    tools: BTreeMap<String, Arc<dyn Tool>>,
    /// Definitions captured once, at [`ToolRegistry::register`].
    ///
    /// `Tool::definition` returns an owned value, and implementations build it
    /// on every call (`json!` schema plus fresh strings). Every LLM node asks
    /// for its tool set once and every request in its tool loop clones it, so
    /// asking the tool each time rebuilt the same schema per node and per
    /// round. The definition is part of what a tool is; capturing it once makes
    /// both paths a clone of an `Arc`.
    definitions: BTreeMap<String, Arc<ToolDefinition>>,
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, tool: Arc<dyn Tool>) -> Result<(), RegistryError> {
        let definition = tool.definition();
        let name = definition.name.clone();
        if self.tools.contains_key(&name) {
            return Err(RegistryError::DuplicateTool(name));
        }
        self.definitions.insert(name.clone(), Arc::new(definition));
        self.tools.insert(name, tool);
        Ok(())
    }

    pub fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.tools.get(name).cloned()
    }

    pub fn names(&self) -> Vec<String> {
        self.tools.keys().cloned().collect()
    }

    pub fn definition(&self, name: &str) -> Result<Arc<ToolDefinition>, ToolError> {
        self.definitions
            .get(name)
            .cloned()
            .ok_or_else(|| ToolError::new(codes::UNKNOWN_TOOL, format!("unknown tool: {name}")))
    }

    /// Return definitions in request order, skipping duplicate names.
    pub fn definitions(&self, names: &[String]) -> Result<Vec<Arc<ToolDefinition>>, ToolError> {
        let mut seen = std::collections::BTreeSet::new();
        let mut definitions = Vec::with_capacity(names.len());
        for name in names {
            if !seen.insert(name.as_str()) {
                continue;
            }
            definitions.push(self.definition(name)?);
        }
        Ok(definitions)
    }

    pub async fn call(
        &self,
        name: &str,
        arguments: Value,
        context: &ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        let tool = self
            .get(name)
            .ok_or_else(|| ToolError::new(codes::UNKNOWN_TOOL, format!("unknown tool: {name}")))?;
        tool.call(arguments, context).await
    }
}
