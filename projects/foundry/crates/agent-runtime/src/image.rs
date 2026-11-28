//! Read images from the agent shell and return them to the model.

use async_trait::async_trait;
use base64::Engine;
use graph_agent::{Tool, ToolContext, ToolError, ToolImage, ToolOutput};
use serde_json::{Value, json};
use std::sync::Arc;

use crate::{Shell, ToolSpec};

pub struct ReadImageTool {
    shell: Arc<dyn Shell>,
}

impl ReadImageTool {
    pub fn new(shell: Arc<dyn Shell>) -> Self {
        Self { shell }
    }
}

#[async_trait]
impl Tool for ReadImageTool {
    fn definition(&self) -> ToolSpec {
        ToolSpec {
            name: "read_image".to_string(),
            description: "Read a PNG or JPEG file from the agent shell and return it as an \
                          image for visual inspection. Use the exact container path."
                .to_string(),
            input_schema: json!({
                "type": "object",
                "required": ["path"],
                "properties": {
                    "path": { "type": "string" },
                    "media_type": {
                        "type": "string",
                        "enum": ["image/png", "image/jpeg"],
                        "description": "Optional; inferred from the extension"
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
        let path = arguments
            .get("path")
            .and_then(Value::as_str)
            .filter(|path| !path.trim().is_empty())
            .ok_or_else(|| ToolError::InvalidArguments("missing path".to_string()))?;
        let media_type = arguments
            .get("media_type")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| {
                if path.to_ascii_lowercase().ends_with(".png") {
                    Some("image/png".to_string())
                } else if path.to_ascii_lowercase().ends_with(".jpg")
                    || path.to_ascii_lowercase().ends_with(".jpeg")
                {
                    Some("image/jpeg".to_string())
                } else {
                    None
                }
            })
            .ok_or_else(|| {
                ToolError::InvalidArguments(
                    "missing media_type for a file without a png/jpeg extension".to_string(),
                )
            })?;
        if !matches!(media_type.as_str(), "image/png" | "image/jpeg") {
            return Err(ToolError::InvalidArguments(format!(
                "unsupported image media type {media_type:?}"
            )));
        }
        let bytes = read_bytes(&self.shell, path).await?;
        if bytes.is_empty() {
            return Err(ToolError::Failed(format!("{path} is empty")));
        }
        Ok(ToolOutput::success(format!(
            "image {path} ({media_type}, {} bytes)",
            bytes.len()
        ))
        .with_images(vec![ToolImage {
            media_type,
            data_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
        }]))
    }
}

async fn read_bytes(shell: &Arc<dyn Shell>, path: &str) -> Result<Vec<u8>, ToolError> {
    let local = std::env::temp_dir().join(format!("foundry-read-image-{}", uuid::Uuid::now_v7()));
    if shell.download(path, &local).await.is_ok() {
        let bytes = tokio::fs::read(&local)
            .await
            .map_err(|error| ToolError::Failed(error.to_string()))?;
        let _ = tokio::fs::remove_file(&local).await;
        return Ok(bytes);
    }
    let output = shell
        .exec(&format!("base64 -w0 -- {}", quote(path)))
        .await
        .map_err(|error| ToolError::Failed(error.to_string()))?;
    if output.exit_code != Some(0) {
        return Err(ToolError::Failed(format!(
            "cannot read {path}: exit {:?}\n{}",
            output.exit_code, output.stderr
        )));
    }
    base64::engine::general_purpose::STANDARD
        .decode(output.stdout.trim().as_bytes())
        .map_err(|error| ToolError::Failed(format!("invalid base64 from {path}: {error}")))
}

fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}
