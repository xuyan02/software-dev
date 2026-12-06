//! Fornax's tool contract.
//!
//! Fornax owns this contract; graph-lang adapts these tools to its own tool
//! trait (`graph_runtime` is the only place that bridge lives).

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::Arc;
use uuid::Uuid;

/// Stable numeric codes carried by [`ToolError`].
///
/// Common codes are `1..=999`; tool-specific codes start at 1000. graph-lang
/// documents the same split for `gl::llm::ToolError`, and
/// `graph_runtime::tools_for_graph_with` forwards `ToolError::code` verbatim,
/// so a code here must not reuse one of graph-lang's reserved values.
pub mod codes {
    pub const UNKNOWN_TOOL: u32 = 1;
    pub const INVALID_ARGUMENTS: u32 = 2;
    pub const DENIED: u32 = 3;
    pub const TIMEOUT: u32 = 4;
    pub const CANCELLED: u32 = 5;
    pub const NOT_FOUND: u32 = 6;
    /// The tool failed for a reason no narrower code describes (transport,
    /// encoding, a downstream service). 1000 is the first tool-specific code,
    /// above graph-lang's common `1..=999` range.
    pub const FAILED: u32 = 1000;
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolContext {
    pub run_id: String,
    pub agent_id: Option<String>,
    pub task_id: Option<String>,
    pub project_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

pub type ToolSpec = ToolDefinition;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolImage {
    pub media_type: String,
    pub data_base64: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ToolOutput {
    pub content: String,
    pub is_error: bool,
    pub images: Vec<ToolImage>,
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

/// A tool failure with a stable numeric code.
///
/// `InvalidArguments`, `Failed` and `Unknown` are associated constructors, not
/// enum variants, but keep CamelCase names: `services/agentd` calls them, so
/// renaming them would change this crate's public API outside its own tree.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[error("tool error {code}: {message}")]
pub struct ToolError {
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

    #[allow(non_snake_case)]
    pub fn InvalidArguments(message: impl Into<String>) -> Self {
        Self::new(codes::INVALID_ARGUMENTS, message)
    }

    #[allow(non_snake_case)]
    pub fn Failed(message: impl Into<String>) -> Self {
        Self::new(codes::FAILED, message)
    }

    #[allow(non_snake_case)]
    pub fn Unknown(name: impl Into<String>) -> Self {
        let name = name.into();
        Self::new(codes::UNKNOWN_TOOL, format!("unknown tool: {name}"))
    }
}

/// Read one required string argument.
///
/// The error names the key (`missing {key}`) so a model that omitted an
/// argument learns which one, instead of seeing a bare "invalid arguments".
pub fn parse_str<'a>(arguments: &'a Value, key: &str) -> Result<&'a str, ToolError> {
    arguments
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| ToolError::InvalidArguments(format!("missing {key}")))
}

/// Read one required string argument into an owned `String`.
pub fn parse_string(arguments: &Value, key: &str) -> Result<String, ToolError> {
    parse_str(arguments, key).map(str::to_string)
}

/// Read one required UUID argument.
pub fn parse_uuid(arguments: &Value, key: &str) -> Result<Uuid, ToolError> {
    parse_str(arguments, key)?
        .parse()
        .map_err(|_| ToolError::InvalidArguments(format!("invalid {key}")))
}

/// Serialize one tool answer as pretty JSON without `structured`.
///
/// Callers whose Lua nodes read the structured value attach it explicitly with
/// `ToolOutput::with_structured`.
pub fn pretty(value: &Value) -> Result<ToolOutput, ToolError> {
    let content = serde_json::to_string_pretty(value)
        .map_err(|error| ToolError::Failed(error.to_string()))?;
    Ok(ToolOutput::success(content))
}

/// Percent-encode one URL path segment.
///
/// Unreserved bytes (`A-Z`, `a-z`, `0-9`, `-`, `_`, `.`, `~`) stay literal;
/// every other byte becomes `%XX`. With `keep_slash`, `/` also stays literal so
/// the result can be used as a multi-segment URL path.
pub fn percent_encode(value: &str, keep_slash: bool) -> String {
    let mut encoded = String::new();
    for byte in value.bytes() {
        let unreserved = byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~');
        if unreserved || (keep_slash && byte == b'/') {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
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
    definitions: BTreeMap<String, ToolDefinition>,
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
        self.definitions.insert(name.clone(), definition);
        self.tools.insert(name, tool);
        Ok(())
    }

    pub fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.tools.get(name).cloned()
    }

    pub fn names(&self) -> Vec<String> {
        self.tools.keys().cloned().collect()
    }

    pub fn definition(&self, name: &str) -> Result<ToolDefinition, ToolError> {
        self.definitions
            .get(name)
            .cloned()
            .ok_or_else(|| ToolError::Unknown(name))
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
        let tool = self.get(name).ok_or_else(|| ToolError::Unknown(name))?;
        tool.call(arguments, context).await
    }
}
