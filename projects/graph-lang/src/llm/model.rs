use super::message::{LlmMessage, Usage};
use super::tool::ToolDefinition;
use async_trait::async_trait;
use serde_json::Value;
use std::time::Duration;

/// Tool rounds one LLM node may run before it must produce a final answer.
///
/// This is a guard against a model that loops forever, not a working budget:
/// it is high enough that no real agent should reach it.
pub const DEFAULT_MAX_TOOL_ROUNDS: usize = 32767;

#[derive(Debug, Clone, Default)]
pub struct LlmParams {
    pub temperature: Option<f32>,
    pub max_tokens: Option<u32>,
    /// Per-request deadline. The gateway's own timeout is client-wide; this
    /// lets one node ask for a shorter or longer budget.
    pub timeout: Option<Duration>,
    /// Overrides [`DEFAULT_MAX_TOOL_ROUNDS`] for one node.
    pub max_tool_rounds: Option<usize>,
}

#[derive(Debug, Clone)]
pub struct LlmRequest {
    pub model: String,
    pub params: LlmParams,
    pub messages: Vec<LlmMessage>,
    pub tools: Vec<ToolDefinition>,
    pub response_schema: Option<Value>,
}

#[derive(Debug, Clone)]
pub struct LlmResponse {
    pub message: LlmMessage,
    pub usage: Usage,
}

#[derive(Debug, thiserror::Error)]
pub enum ModelError {
    #[error("model backend error: {0}")]
    Backend(String),

    #[error("invalid model response: {0}")]
    InvalidResponse(String),
}

#[async_trait(?Send)]
pub trait ModelGateway {
    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, ModelError>;

    /// Prompt+completion context supported by the selected model, when known.
    fn context_window(&self) -> Option<usize> {
        None
    }
}
