#![allow(dead_code)]
//! Fixtures shared by the integration tests.
//!
//! These stand-ins are consumed by several test binaries and change together
//! with the `Tool` / `SkillRegistry` contracts, so they live in one module
//! instead of one copy per test file. Behaviour that a test needs to vary is a
//! parameter of the fixture, not a copy of it.

use async_trait::async_trait;
use graph_agent::{
    SkillError, SkillRegistry, Tool, ToolContext, ToolDefinition, ToolError, ToolOutput, codes,
};
use serde_json::{Value, json};

/// A tool that echoes its `text` argument, so a tool loop can be driven without
/// an external system.
pub struct EchoTool;

#[async_trait]
impl Tool for EchoTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "echo".to_owned(),
            description: "Echo text.".to_owned(),
            input_schema: json!({
                "type": "object",
                "required": ["text"],
                "properties": { "text": { "type": "string" } }
            }),
        }
    }

    async fn call(
        &self,
        arguments: Value,
        _context: &ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        let text = arguments
            .get("text")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::new(codes::INVALID_ARGUMENTS, "missing text"))?;
        Ok(ToolOutput::success(text.to_owned()))
    }
}

/// A skill registry that resolves no skills, for nodes that declare none.
pub struct NoSkills;

impl SkillRegistry for NoSkills {
    fn prompt(&self, _id: &str) -> Result<Option<String>, SkillError> {
        Ok(None)
    }
}
