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
    let structured = output.structured.unwrap_or_else(|| {
        json!({
            "exit_code": if output.is_error { 1 } else { 0 },
            "stdout": output.content,
            "stderr": "",
        })
    });
    Ok(ShellResult {
        exit_code: structured
            .get("exit_code")
            .and_then(Value::as_i64)
            .map(|code| code as i32),
        stdout: structured
            .get("stdout")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        stderr: structured
            .get("stderr")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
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

pub fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}
