//! Shell access for deterministic graph nodes.
//!
//! Nodes must not hold an `Arc<dyn Shell>`; the shell is a tool. These helpers
//! call the `shell` tool through the node's tool registry.

use graph_agent::Context;
use serde_json::{Value, json};

pub struct ShellResult {
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

pub async fn call_shell(ctx: &mut Context, command: &str) -> Result<ShellResult, String> {
    let registry = ctx
        .tool_registry()
        .map_err(|error| error.to_string())?
        .clone();
    let output = registry
        .call("shell", json!({ "command": command }), ctx.tool_context())
        .await
        .map_err(|error| error.message)?;
    // `ShellTool::call` answers a failure with `ToolOutput::error(message)` plus
    // `structured = {"error": message}` - no `exit_code`, no streams. Only the streams were
    // read here, so every deterministic node turned a shell-level failure (a five-minute idle
    // timeout, an unavailable capsule) into a bare "`arche add -A` failed" with no exit code
    // and no reason, indistinguishable from a signal kill. The message is the only account of
    // what happened, so it stands in for the missing output.
    let is_error = output.is_error;
    let fallback = output.content;
    let structured = output.structured.unwrap_or_else(|| {
        json!({
            "exit_code": if is_error { 1 } else { 0 },
            "stdout": fallback,
            "stderr": "",
        })
    });
    let stdout = structured
        .get("stdout")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let stderr = structured
        .get("stderr")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let message = structured
        .get("error")
        .and_then(Value::as_str)
        .map(str::to_owned);
    Ok(ShellResult {
        exit_code: structured
            .get("exit_code")
            .and_then(Value::as_i64)
            .map(|code| code as i32),
        stdout: stdout.unwrap_or_default(),
        stderr: stderr
            .filter(|stream| !stream.trim().is_empty())
            .or(message)
            .or_else(|| is_error.then_some(fallback))
            .unwrap_or_default(),
    })
}

pub fn command_error(command: &str, output: &ShellResult) -> String {
    let mut text = format!("{command} failed");
    if let Some(code) = output.exit_code {
        text.push_str(&format!(" (exit {code})"));
    }
    if !output.stdout.trim().is_empty() {
        text.push('\n');
        text.push_str(output.stdout.trim());
    }
    if !output.stderr.trim().is_empty() {
        text.push('\n');
        text.push_str(output.stderr.trim());
    }
    text
}

/// Call a tool and parse its answer as JSON.
///
/// A failed tool call answers with `is_error` and a message rather than a payload, so every
/// deterministic node has to treat that as a failure before parsing. Four nodes kept their own
/// copy of this helper; the rule lives here so a change reaches all of them.
pub async fn tool_json(
    tools: &graph_agent::ToolRegistry,
    context: &graph_agent::ToolContext,
    name: &str,
    arguments: Value,
) -> Result<Value, crate::RunError> {
    let output = tools
        .call(name, arguments, context)
        .await
        .map_err(|error| crate::RunError::Graph(format!("{name} failed: {error}")))?;
    if output.is_error {
        return Err(crate::RunError::Graph(format!(
            "{name} failed: {}",
            output.content
        )));
    }
    serde_json::from_str(&output.content)
        .map_err(|error| crate::RunError::Graph(format!("{name} returned invalid JSON: {error}")))
}

pub fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}
