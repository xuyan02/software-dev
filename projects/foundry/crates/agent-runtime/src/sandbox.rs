//! Local process sandbox tool.
//!
//! Phase 2 starts with a deliberately simple local subprocess: a workspace
//! root, a command, arguments, a working directory inside the root, and a hard
//! timeout. It is **not** a security boundary. Production uses a container or
//! VM; the tool contract stays the same.

use async_trait::async_trait;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::process::Command;

use crate::{Tool, ToolContext, ToolError, ToolOutput, ToolSpec};

pub struct LocalSandbox {
    root: PathBuf,
    max_output_bytes: usize,
}

/// The longest one `sandbox_run_command` may run, whatever its `timeout_ms` asks for.
///
/// The timeout is a tool argument, so its upper bound cannot come from the model: a call
/// asking for a day would block this run for a day, and nothing above the tool cuts it
/// off (`AgentRuntime::run` awaits the call). `max_output_bytes` bounds the output for the
/// same reason; this bounds the time, and the schema advertises it.
const MAX_TIMEOUT_MS: u64 = 10 * 60 * 1000;

impl LocalSandbox {
    pub fn new(root: impl Into<PathBuf>) -> Result<Self, ToolError> {
        let root = root.into();
        let root = root
            .canonicalize()
            .map_err(|error| ToolError::Failed(format!("invalid sandbox root: {error}")))?;
        Ok(Self {
            root,
            max_output_bytes: 64 * 1024,
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }
}

#[async_trait]
impl Tool for LocalSandbox {
    fn definition(&self) -> ToolSpec {
        ToolSpec {
            name: "sandbox_run_command".to_string(),
            description: "Run a program inside the workspace with a timeout. \
                          This is a local subprocess, not a security boundary."
                .to_string(),
            input_schema: json!({
                "type": "object",
                "required": ["command"],
                "properties": {
                    "command": { "type": "string" },
                    "args": { "type": "array", "items": { "type": "string" } },
                    "cwd": { "type": "string" },
                    "timeout_ms": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_TIMEOUT_MS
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
        let args = arguments
            .get("args")
            .and_then(Value::as_array)
            .map(|values| {
                values
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let cwd = match arguments.get("cwd").and_then(Value::as_str) {
            Some(cwd) => self.resolve_cwd(cwd)?,
            None => self.root.clone(),
        };
        let timeout_ms = arguments
            .get("timeout_ms")
            .and_then(Value::as_u64)
            .unwrap_or(60_000)
            .min(MAX_TIMEOUT_MS);

        let mut process = Command::new(command);
        process
            .args(args)
            .current_dir(cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = process
            .spawn()
            .map_err(|error| ToolError::Failed(format!("failed to run command: {error}")))?;
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        // The limit used to be applied to the strings after `process.output()` had already read
        // both streams to the end, so it bounded what the caller saw and nothing else: a command
        // that keeps writing (`yes`, `find /`, a build log) grew this process until it was
        // killed, and the truncated answer never arrived. The streams are read here, up to the
        // limit, and the rest is drained so the child can still exit.
        let cap = self.max_output_bytes + 1;
        let collect = async {
            let (out, err) = tokio::join!(read_capped(stdout, cap), read_capped(stderr, cap),);
            let status = child.wait().await;
            (out, err, status)
        };
        match tokio::time::timeout(Duration::from_millis(timeout_ms), collect).await {
            Err(_) => Ok(ToolOutput::error(format!(
                "command timed out after {timeout_ms}ms"
            ))),
            Ok((_out, _err, Err(error))) => {
                Ok(ToolOutput::error(format!("failed to run command: {error}")))
            }
            Ok((out, err, Ok(status))) => {
                let stdout = render_stream(&out, self.max_output_bytes);
                let stderr = render_stream(&err, self.max_output_bytes);
                let content = format!(
                    "exit: {}\nstdout:\n{stdout}\nstderr:\n{stderr}",
                    status.code().unwrap_or(-1)
                );
                Ok(ToolOutput {
                    content,
                    is_error: !status.success(),
                    images: Vec::new(),
                    structured: None,
                })
            }
        }
    }
}

/// Render one stream for the model, saying how much the child wrote when it was cut.
///
/// `read_capped` counts every byte the child wrote so this can tell a long answer from a
/// short one; without it the only trace of a cut was the marker `truncate` appends, which
/// says nothing about how much was dropped.
fn render_stream((kept, total): &(Vec<u8>, u64), max: usize) -> String {
    let text = truncate(&String::from_utf8_lossy(kept), max);
    if *total > kept.len() as u64 {
        format!("{text}\n[{} of {total} bytes shown]", kept.len())
    } else {
        text
    }
}

/// Read at most `cap` bytes from a child stream, discarding the rest.
///
/// `total` is the number of bytes the child wrote, so a caller can tell a long answer from a
/// short one even though only `kept` was returned.
async fn read_capped<R>(reader: Option<R>, cap: usize) -> (Vec<u8>, u64)
where
    R: tokio::io::AsyncRead + Unpin,
{
    let Some(mut reader) = reader else {
        return (Vec::new(), 0);
    };
    let mut kept = Vec::new();
    let mut total = 0u64;
    let mut buffer = [0u8; 8192];
    loop {
        match reader.read(&mut buffer).await {
            Ok(0) => break,
            Ok(read) => {
                total += read as u64;
                if kept.len() < cap {
                    let take = (cap - kept.len()).min(read);
                    kept.extend_from_slice(&buffer[..take]);
                }
            }
            Err(_) => break,
        }
    }
    (kept, total)
}

impl LocalSandbox {
    fn resolve_cwd(&self, cwd: &str) -> Result<PathBuf, ToolError> {
        let candidate = self.root.join(cwd);
        let candidate = candidate
            .canonicalize()
            .map_err(|error| ToolError::InvalidArguments(format!("invalid cwd: {error}")))?;
        if !candidate.starts_with(&self.root) {
            return Err(ToolError::InvalidArguments(
                "cwd escapes the sandbox root".to_string(),
            ));
        }
        Ok(candidate)
    }
}

fn truncate(value: &str, max_bytes: usize) -> String {
    if value.len() <= max_bytes {
        return value.to_string();
    }
    let mut end = max_bytes;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…[truncated]", &value[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context() -> ToolContext {
        ToolContext {
            run_id: "t".to_string(),
            agent_id: Some("a".to_string()),
            task_id: Some("t".to_string()),
            project_id: None,
        }
    }

    #[tokio::test]
    async fn runs_a_command_in_the_root() {
        let root = std::env::temp_dir().join(format!("foundry-sandbox-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&root).unwrap();
        let sandbox = LocalSandbox::new(&root).unwrap();
        let output = sandbox
            .call(json!({ "command": "echo", "args": ["hello"] }), &context())
            .await
            .unwrap();
        assert!(!output.is_error);
        assert!(output.content.contains("hello"));
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn rejects_cwd_outside_the_root() {
        let root = std::env::temp_dir().join(format!("foundry-sandbox-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&root).unwrap();
        let sandbox = LocalSandbox::new(&root).unwrap();
        let error = sandbox
            .call(json!({ "command": "echo", "cwd": ".." }), &context())
            .await
            .unwrap_err();
        assert!(error.to_string().contains("escapes"));
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn times_out() {
        let root = std::env::temp_dir().join(format!("foundry-sandbox-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&root).unwrap();
        let sandbox = LocalSandbox::new(&root).unwrap();
        let output = sandbox
            .call(
                json!({ "command": "sleep", "args": ["2"], "timeout_ms": 100 }),
                &context(),
            )
            .await
            .unwrap();
        assert!(output.is_error);
        assert!(output.content.contains("timed out"));
        std::fs::remove_dir_all(root).ok();
    }
}
