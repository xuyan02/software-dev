//! Built-in runtime operations that do not need a shell capsule.
//!
//! Polling agents used to declare `capsule shell` just to run `sleep`; that
//! allocated a container per agent for one syscall. `system` exposes the same
//! primitive in-process.

use crate::{Tool, ToolContext, ToolError, ToolOutput, ToolSpec};
use async_trait::async_trait;
use serde_json::{Value, json};
use std::time::Duration;

/// The longest one `system sleep` call may wait. A graph that wants to poll
/// passes a bounded interval; an unbounded sleep would keep a task run (and its
/// agent) parked with no way to notice a stop except cancellation.
const MAX_SLEEP_SECONDS: u64 = 3600;

pub struct SystemTool;

impl SystemTool {
    pub fn new() -> Self {
        Self
    }
}

impl Default for SystemTool {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Tool for SystemTool {
    fn definition(&self) -> ToolSpec {
        ToolSpec {
            name: "system".to_string(),
            description: "Built-in runtime operations that need no shell. \
                          `sleep` waits for `seconds` (1..=3600)."
                .to_string(),
            input_schema: json!({
                "type": "object",
                "required": ["action"],
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["sleep"],
                        "description": "The operation to run."
                    },
                    "seconds": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_SLEEP_SECONDS,
                        "description": "How long to wait, for `sleep`."
                    }
                }
            }),
        }
    }

    async fn call(
        &self,
        arguments: Value,
        _context: &ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        let action = arguments
            .get("action")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidArguments("missing action".to_string()))?;
        match action {
            "sleep" => {
                let seconds = arguments
                    .get("seconds")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| ToolError::InvalidArguments("missing seconds".to_string()))?;
                if !(1..=MAX_SLEEP_SECONDS).contains(&seconds) {
                    return Err(ToolError::InvalidArguments(format!(
                        "seconds must be between 1 and {MAX_SLEEP_SECONDS}"
                    )));
                }
                tokio::time::sleep(Duration::from_secs(seconds)).await;
                Ok(ToolOutput::success(format!("slept {seconds}s")))
            }
            other => Err(ToolError::InvalidArguments(format!(
                "unknown system action {other:?}"
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context() -> ToolContext {
        ToolContext::default()
    }

    fn is_invalid(result: Result<ToolOutput, ToolError>) -> bool {
        result.is_err_and(|error| error.code == crate::tool::codes::INVALID_ARGUMENTS)
    }

    #[tokio::test]
    async fn sleep_rejects_a_missing_or_out_of_range_duration() {
        let tool = SystemTool::new();
        assert!(is_invalid(
            tool.call(json!({ "action": "sleep" }), &context()).await
        ));
        for seconds in [0, MAX_SLEEP_SECONDS + 1] {
            assert!(is_invalid(
                tool.call(json!({ "action": "sleep", "seconds": seconds }), &context())
                    .await
            ));
        }
    }

    #[tokio::test]
    async fn sleep_returns_after_the_requested_time() {
        let tool = SystemTool::new();
        let output = tool
            .call(json!({ "action": "sleep", "seconds": 1 }), &context())
            .await
            .unwrap();
        assert_eq!(output.content, "slept 1s");
    }

    #[tokio::test]
    async fn an_unknown_action_is_refused() {
        let tool = SystemTool::new();
        assert!(is_invalid(
            tool.call(json!({ "action": "reboot" }), &context()).await
        ));
    }
}
