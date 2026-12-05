use serde_json::Value;

pub trait ToolRuntime {
    fn call(&self, name: &str, arguments: &Value) -> Result<Value, String>;
}
