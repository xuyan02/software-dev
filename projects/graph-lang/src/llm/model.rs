use super::message::{LlmMessage, Usage};
use super::tool::ToolDefinition;
use async_trait::async_trait;
use serde_json::Value;

#[derive(Debug, Clone, Default)]
pub struct LlmParams {
    pub temperature: Option<f32>,
    pub max_tokens: Option<u32>,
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
}
