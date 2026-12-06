//! The agent's persistent shell.

use async_trait::async_trait;
use serde_json::{Value, json};
use std::sync::Arc;

use crate::{Tool, ToolContext, ToolError, ToolOutput, ToolSpec};

const MAX_OUTPUT_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellOutput {
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

/// One mouse or keyboard event for a desktop shell.
///
/// Coordinates are absolute pixels on the X11 root window, with the origin at
/// the top-left corner; they are not relative to the previous position.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShellInput {
    /// Move the pointer to `(x, y)` without pressing a button.
    Move { x: i16, y: i16 },
    /// Move to `(x, y)` and click `button`, an X11 button number clamped to
    /// `1..=7` (1 left, 2 middle, 3 right).
    Click { x: i16, y: i16, button: u8 },
    /// Move to `(x, y)` and turn the wheel `delta` clicks: positive scrolls
    /// down (button 5), negative up (button 4); the magnitude is capped at 20.
    Scroll { x: i16, y: i16, delta: i32 },
    /// Press and release one key. `key` is an X11 keysym name (`Return` or
    /// `Enter`, `Tab`, `Escape`, the arrow keys, `F1`..`F12`, ...) or a single
    /// character; names are case-sensitive and an unknown name is rejected.
    Key { key: String },
    /// Type `text`. Only printable ASCII is accepted; `\n`/`\r` are typed as
    /// Return and `\t` as Tab. The whole string is validated before the first
    /// key is pressed, so a rejected character types nothing.
    Text { text: String },
}

/// A shell owned by one agent process.
///
/// The implementation decides how the shell is isolated; agents only see a
/// command runner that keeps its filesystem between calls and tasks.
#[async_trait]
pub trait Shell: Send + Sync {
    async fn exec(&self, command: &str) -> Result<ShellOutput, ToolError>;

    /// Upload one local file into the shell.
    async fn upload(&self, local: &std::path::Path, container_path: &str) -> Result<(), ToolError>;

    /// Download one file from the shell. Implementations that cannot copy
    /// files keep the default error; tools that need images must then fall
    /// back to base64 over stdout.
    async fn download(
        &self,
        _container_path: &str,
        _local: &std::path::Path,
    ) -> Result<(), ToolError> {
        Err(ToolError::Failed(
            "this shell does not support file download".to_string(),
        ))
    }

    /// Capture the desktop capsule screen, when the shell has a desktop.
    async fn screenshot(&self) -> Result<Vec<u8>, ToolError> {
        Err(ToolError::Failed(
            "this shell has no desktop screenshot".to_string(),
        ))
    }

    /// Send one mouse or keyboard event to a desktop capsule.
    async fn input(&self, _input: ShellInput) -> Result<(), ToolError> {
        Err(ToolError::Failed(
            "this shell has no desktop input".to_string(),
        ))
    }
}

pub struct ShellTool {
    shell: Arc<dyn Shell>,
}

impl ShellTool {
    pub fn new(shell: Arc<dyn Shell>) -> Self {
        Self { shell }
    }
}

#[async_trait]
impl Tool for ShellTool {
    fn definition(&self) -> ToolSpec {
        ToolSpec {
            name: "shell".to_string(),
            description: "Run one command in the agent's shell. The shell keeps its files \
                          between calls and across tasks. `cwd` runs the command in that \
                          directory."
                .to_string(),
            input_schema: json!({
                "type": "object",
                "required": ["command"],
                "properties": {
                    "command": { "type": "string" },
                    "cwd": {
                        "type": "string",
                        "description": "Directory to run the command in."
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
        let command = arguments
            .get("command")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidArguments("missing command".to_string()))?;
        let cwd = arguments
            .get("cwd")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|cwd| !cwd.is_empty());
        let command = match cwd {
            Some(cwd) => format!("cd {} && {}", crate::tool_shell::quote(cwd), command),
            None => command.to_owned(),
        };
        let output = match self.shell.exec(&command).await {
            Ok(output) => output,
            Err(error) => {
                let message = error.to_string();
                return Ok(
                    ToolOutput::error(message.clone()).with_structured(json!({ "error": message }))
                );
            }
        };
        let text = format!(
            "exit code: {}\nstdout:\n{}\nstderr:\n{}",
            output
                .exit_code
                .map(|code| code.to_string())
                .unwrap_or_else(|| "signal".to_string()),
            output.stdout,
            output.stderr,
        );
        let structured = json!({
            "exit_code": output.exit_code,
            "stdout": output.stdout,
            "stderr": output.stderr,
        });
        let result = if output.exit_code == Some(0) {
            ToolOutput::success(truncate(text))
        } else {
            ToolOutput::error(truncate(text))
        };
        Ok(result.with_structured(structured))
    }
}

fn truncate(text: String) -> String {
    if text.len() <= MAX_OUTPUT_BYTES {
        return text;
    }
    let mut end = MAX_OUTPUT_BYTES;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut truncated = text[..end].to_owned();
    truncated.push_str("\n[output truncated]");
    truncated
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ToolContext;

    struct FakeShell;

    #[async_trait]
    impl Shell for FakeShell {
        async fn upload(
            &self,
            _local: &std::path::Path,
            _container_path: &str,
        ) -> Result<(), ToolError> {
            Ok(())
        }

        async fn exec(&self, command: &str) -> Result<ShellOutput, ToolError> {
            if command == "fail" {
                return Err(ToolError::Failed("shell failed".to_owned()));
            }
            if command == "exit1" {
                return Ok(ShellOutput {
                    exit_code: Some(1),
                    stdout: "bad out".to_owned(),
                    stderr: "bad err".to_owned(),
                });
            }
            Ok(ShellOutput {
                exit_code: Some(0),
                stdout: "out".to_owned(),
                stderr: "err".to_owned(),
            })
        }
    }

    fn context() -> ToolContext {
        ToolContext {
            run_id: "task".to_owned(),
            agent_id: Some("agent".to_owned()),
            task_id: Some("task".to_owned()),
            project_id: None,
        }
    }

    #[tokio::test]
    async fn runs_a_command_and_returns_exit_code_and_streams() {
        let tool = ShellTool::new(Arc::new(FakeShell));
        let output = tool
            .call(json!({ "command": "echo out" }), &context())
            .await
            .unwrap();
        assert!(!output.is_error);
        assert!(output.content.contains("exit code: 0"));
        assert!(output.content.contains("stdout:\nout"));
        assert!(output.content.contains("stderr:\nerr"));
        assert_eq!(output.structured.as_ref().unwrap()["exit_code"], 0);
        assert_eq!(output.structured.as_ref().unwrap()["stdout"], "out");
        assert_eq!(output.structured.as_ref().unwrap()["stderr"], "err");
    }

    #[tokio::test]
    async fn returns_structured_data_for_a_non_zero_exit() {
        let tool = ShellTool::new(Arc::new(FakeShell));
        let output = tool
            .call(json!({ "command": "exit1" }), &context())
            .await
            .unwrap();
        assert!(output.is_error);
        assert!(output.content.contains("exit code: 1"));
        assert_eq!(output.structured.as_ref().unwrap()["exit_code"], 1);
        assert_eq!(output.structured.as_ref().unwrap()["stdout"], "bad out");
        assert_eq!(output.structured.as_ref().unwrap()["stderr"], "bad err");
    }

    #[tokio::test]
    async fn returns_structured_data_when_the_shell_itself_fails() {
        let tool = ShellTool::new(Arc::new(FakeShell));
        let output = tool
            .call(json!({ "command": "fail" }), &context())
            .await
            .unwrap();
        assert!(output.is_error);
        assert!(output.content.contains("shell failed"));
        assert!(
            output.structured.as_ref().unwrap()["error"]
                .as_str()
                .unwrap()
                .contains("shell failed")
        );
    }

    #[tokio::test]
    async fn requires_a_command() {
        let tool = ShellTool::new(Arc::new(FakeShell));
        let error = tool.call(json!({}), &context()).await.unwrap_err();
        assert!(error.to_string().contains("missing command"));
    }
}
