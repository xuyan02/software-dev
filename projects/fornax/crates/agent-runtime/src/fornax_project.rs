//! Project information tool.

use async_trait::async_trait;
use serde_json::{Value, json};
use std::sync::Arc;

use crate::{FornaxClient, Tool, ToolContext, ToolError, ToolOutput, ToolSpec};

/// The highest quality grade a project can hold (the server's `MAX_STORED_LEVEL`): a level
/// outside `0..=MAX_QUALITY_LEVEL` is refused here instead of being written as another grade.
const MAX_QUALITY_LEVEL: u8 = 4;

pub struct ProjectTool {
    client: Arc<FornaxClient>,
}

impl ProjectTool {
    pub fn new(client: Arc<FornaxClient>) -> Self {
        Self { client }
    }
}

#[async_trait]
impl Tool for ProjectTool {
    fn definition(&self) -> ToolSpec {
        ToolSpec {
            name: "project".to_string(),
            description: "Read and maintain project information. action=get returns the \
                          current project, its git repository and Arche branches; \
                          quality_get returns the seven quality stages (requirement, \
                          interaction, visual, architecture, detail, code, product), each \
                          holding a level 0..=4; quality_set sets one stage's level (with \
                          allow_decrease it may lower it); members lists the project's \
                          members."
                .to_string(),
            input_schema: json!({
                "type": "object",
                "required": ["action"],
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["get", "members", "quality_get", "quality_set"]
                    },
                    "include_changes": {
                        "type": "boolean",
                        "description": "quality_get only: include level change history"
                    },
                    "stage": { "type": "string" },
                    "level": { "type": "integer", "minimum": 0, "maximum": 4 },
                    "source": { "type": "string" },
                    "evidence": { "type": "string" },
                    "allow_decrease": {
                        "type": "boolean",
                        "description": "quality_set only: product tests may lower a level"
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
            "get" => {
                let detail = self
                    .client
                    .get_project()
                    .await
                    .map_err(|error| ToolError::Failed(error.to_string()))?;
                // `/api/v1/projects/{id}` returns `{project, members}`; the
                // tool exposes the project itself so callers see its fields
                // at the top level.
                let project = detail.get("project").cloned().unwrap_or(detail);
                let content = serde_json::to_string_pretty(&project)
                    .map_err(|error| ToolError::Failed(error.to_string()))?;
                Ok(ToolOutput::success(content).with_structured(project))
            }
            "members" => {
                let detail = self
                    .client
                    .get_project()
                    .await
                    .map_err(|error| ToolError::Failed(error.to_string()))?;
                let members = detail
                    .get("members")
                    .cloned()
                    .unwrap_or(Value::Array(Vec::new()));
                let content = serde_json::to_string_pretty(&members)
                    .map_err(|error| ToolError::Failed(error.to_string()))?;
                Ok(ToolOutput::success(content))
            }
            "quality_get" => {
                let include_changes = arguments
                    .get("include_changes")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let quality = self
                    .client
                    .get_project_quality(include_changes)
                    .await
                    .map_err(|error| ToolError::Failed(error.to_string()))?;
                let content = serde_json::to_string_pretty(&quality)
                    .map_err(|error| ToolError::Failed(error.to_string()))?;
                Ok(ToolOutput::success(content))
            }
            "quality_set" => {
                let stage = arguments
                    .get("stage")
                    .and_then(Value::as_str)
                    .ok_or_else(|| ToolError::InvalidArguments("missing stage".to_string()))?;
                let level = arguments
                    .get("level")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| ToolError::InvalidArguments("missing level".to_string()))?;
                // The schema says 0..=4, but it is a hint to the model, not a check: `as u8`
                // turned 256 into 0 and 260 into 4, so an out-of-range level silently became
                // another grade - and with `allow_decrease` it really was written as that
                // grade. The level the caller asked for is compared here instead.
                let level = u8::try_from(level)
                    .ok()
                    .filter(|level| *level <= MAX_QUALITY_LEVEL)
                    .ok_or_else(|| {
                        ToolError::InvalidArguments(format!(
                            "level must be 0..={MAX_QUALITY_LEVEL}, got {level}"
                        ))
                    })?;
                let source = arguments
                    .get("source")
                    .and_then(Value::as_str)
                    .unwrap_or("requirement_finalize");
                let evidence = arguments
                    .get("evidence")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let allow_decrease = arguments
                    .get("allow_decrease")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let quality = if allow_decrease {
                    self.client
                        .set_project_quality(stage, level, source, evidence)
                        .await
                } else {
                    self.client
                        .raise_project_quality(stage, level, source, evidence)
                        .await
                }
                .map_err(|error| ToolError::Failed(error.to_string()))?;
                let content = serde_json::to_string_pretty(&quality)
                    .map_err(|error| ToolError::Failed(error.to_string()))?;
                Ok(ToolOutput::success(content))
            }
            other => Err(ToolError::InvalidArguments(format!(
                "unknown project action: {other}"
            ))),
        }
    }
}
