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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ToolOutput {
    Text(String),
    Json(Value),
}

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
}

#[async_trait(?Send)]
pub trait Tool {
    fn definition(&self) -> ToolDefinition;

    async fn call(&self, arguments: Value) -> Result<ToolOutput, ToolError>;
}

#[derive(Clone, Default)]
pub struct ToolRegistry {
    tools: BTreeMap<String, Rc<dyn Tool>>,
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, tool: Rc<dyn Tool>) -> Result<(), String> {
        let name = tool.definition().name;

        if self.tools.contains_key(&name) {
            return Err(format!("duplicate tool `{name}`"));
        }

        self.tools.insert(name, tool);
        Ok(())
    }

    pub fn get(&self, name: &str) -> Option<Rc<dyn Tool>> {
        self.tools.get(name).cloned()
    }

    pub fn definitions(&self) -> Vec<ToolDefinition> {
        self.tools.values().map(|tool| tool.definition()).collect()
    }

    pub async fn call(&self, name: &str, arguments: Value) -> Result<ToolOutput, ToolError> {
        let tool = self
            .get(name)
            .ok_or_else(|| ToolError::new(codes::UNKNOWN_TOOL, format!("unknown tool `{name}`")))?;

        tool.call(arguments).await
    }
}
