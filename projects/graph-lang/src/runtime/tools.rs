use crate::llm::ToolContext;
use async_trait::async_trait;
use serde_json::Value;

/// The bridge `def fn` Lua scripts use to call non-LLM tools.
///
/// The call is asynchronous: `def fn` runs through mlua's async executor, so a
/// script can await shell, HTTP or database work without blocking the runtime.
#[async_trait(?Send)]
pub trait ToolRuntime {
    async fn call(
        &self,
        name: &str,
        arguments: &Value,
        context: &ToolContext,
    ) -> Result<Value, String>;
}
