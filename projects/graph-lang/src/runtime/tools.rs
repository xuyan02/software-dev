use crate::llm::ToolContext;
use serde_json::Value;

/// The bridge `def fn` Lua scripts use to call non-LLM tools.
pub trait ToolRuntime {
    fn call(&self, name: &str, arguments: &Value, context: &ToolContext) -> Result<Value, String>;
}
