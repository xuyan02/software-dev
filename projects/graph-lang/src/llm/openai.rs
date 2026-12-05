use super::message::{LlmMessage, LlmRole, LlmToolCall, Usage};
use super::model::{LlmRequest, LlmResponse, ModelError, ModelGateway};
use super::tool::ToolDefinition;
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct OpenAiCompatibleConfig {
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub timeout: Duration,
    pub max_retries: u32,
}

impl OpenAiCompatibleConfig {
    pub fn new(
        base_url: impl Into<String>,
        api_key: impl Into<String>,
        model: impl Into<String>,
    ) -> Self {
        Self {
            base_url: base_url.into(),
            api_key: api_key.into(),
            model: model.into(),
            timeout: Duration::from_secs(120),
            max_retries: 2,
        }
    }
}

pub struct OpenAiCompatibleModel {
    client: reqwest::Client,
    config: OpenAiCompatibleConfig,
}

impl OpenAiCompatibleModel {
    pub fn new(config: OpenAiCompatibleConfig) -> Result<Self, ModelError> {
        let client = reqwest::Client::builder()
            .timeout(config.timeout)
            .build()
            .map_err(|error| ModelError::Backend(error.to_string()))?;

        Ok(Self { client, config })
    }
}

#[async_trait(?Send)]
impl ModelGateway for OpenAiCompatibleModel {
    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, ModelError> {
        let body = request_body(&self.config, &request);
        let url = format!(
            "{}/chat/completions",
            self.config.base_url.trim_end_matches('/')
        );
        let mut attempt = 0u32;

        loop {
            let response = self
                .client
                .post(&url)
                .bearer_auth(&self.config.api_key)
                .json(&body)
                .send()
                .await;

            match response {
                Ok(response) => {
                    let status = response.status();

                    if status.is_success() {
                        let text = response
                            .text()
                            .await
                            .map_err(|error| ModelError::Backend(error.to_string()))?;
                        return parse_response(&text);
                    }

                    let text = response
                        .text()
                        .await
                        .map_err(|error| ModelError::Backend(error.to_string()))?;
                    let message = format!("HTTP {status}: {text}");

                    let transient = status.as_u16() == 429 || status.is_server_error();

                    if transient && attempt < self.config.max_retries {
                        let delay = backoff(attempt);
                        tracing::warn!(
                            attempt = attempt + 1,
                            delay_ms = delay.as_millis(),
                            "LLM request failed; retrying"
                        );
                        tokio::time::sleep(delay).await;
                        attempt += 1;
                        continue;
                    }

                    return Err(ModelError::Backend(message));
                }
                Err(error) => {
                    let message = error.to_string();

                    if attempt < self.config.max_retries {
                        let delay = backoff(attempt);
                        tokio::time::sleep(delay).await;
                        attempt += 1;
                        continue;
                    }

                    return Err(ModelError::Backend(message));
                }
            }
        }
    }
}

fn backoff(attempt: u32) -> Duration {
    let millis = 250u64.saturating_mul(1u64 << attempt.min(7)).min(60_000);
    Duration::from_millis(millis)
}

fn request_body(config: &OpenAiCompatibleConfig, request: &LlmRequest) -> Value {
    let model = if request.model.is_empty() {
        config.model.as_str()
    } else {
        request.model.as_str()
    };

    let messages: Vec<Value> = request.messages.iter().map(message_json).collect();
    let mut body = json!({
        "model": model,
        "messages": messages,
    });

    if !request.tools.is_empty() {
        body["tools"] = json!(request.tools.iter().map(tool_json).collect::<Vec<_>>());
    }

    if let Some(temperature) = request.params.temperature {
        body["temperature"] = json!(temperature);
    }
    if let Some(max_tokens) = request.params.max_tokens {
        body["max_tokens"] = json!(max_tokens);
    }
    if request.response_schema.is_some() {
        body["response_format"] = json!({ "type": "json_object" });
    }

    body
}

fn message_json(message: &LlmMessage) -> Value {
    match message.role {
        LlmRole::System => json!({ "role": "system", "content": message.content }),
        LlmRole::User => json!({ "role": "user", "content": message.content }),
        LlmRole::Assistant => {
            let mut value = json!({ "role": "assistant", "content": message.content });

            if let Some(reasoning) = &message.reasoning_content {
                value["reasoning_content"] = json!(reasoning);
            }

            if !message.tool_calls.is_empty() {
                value["tool_calls"] = json!(
                    message
                        .tool_calls
                        .iter()
                        .map(|call| {
                            json!({
                                "id": call.id,
                                "type": "function",
                                "function": {
                                    "name": call.name,
                                    "arguments": serde_json::to_string(&call.arguments)
                                        .unwrap_or_else(|_| "{}".to_owned()),
                                }
                            })
                        })
                        .collect::<Vec<_>>()
                );
            }

            value
        }
        LlmRole::Tool => json!({
            "role": "tool",
            "tool_call_id": message.tool_call_id.clone().unwrap_or_default(),
            "content": message.content,
        }),
    }
}

fn tool_json(tool: &ToolDefinition) -> Value {
    json!({
        "type": "function",
        "function": {
            "name": tool.name,
            "description": tool.description,
            "parameters": tool.input_schema,
        }
    })
}

#[derive(Debug, Deserialize)]
struct ChatResponse {
    choices: Vec<Choice>,
    #[serde(default)]
    usage: Option<UsageJson>,
}

#[derive(Debug, Deserialize)]
struct Choice {
    message: ChoiceMessage,
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ChoiceMessage {
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    reasoning_content: Option<String>,
    #[serde(default)]
    tool_calls: Vec<ChatToolCall>,
}

#[derive(Debug, Deserialize)]
struct ChatToolCall {
    id: String,
    function: ChatFunction,
}

#[derive(Debug, Deserialize)]
struct ChatFunction {
    name: String,
    #[serde(default)]
    arguments: String,
}

#[derive(Debug, Deserialize)]
struct UsageJson {
    #[serde(default)]
    prompt_tokens: u64,
    #[serde(default)]
    completion_tokens: u64,
}

fn parse_response(text: &str) -> Result<LlmResponse, ModelError> {
    let response: ChatResponse = serde_json::from_str(text)
        .map_err(|error| ModelError::InvalidResponse(error.to_string()))?;
    let choice = response
        .choices
        .into_iter()
        .next()
        .ok_or_else(|| ModelError::InvalidResponse("response has no choices".to_owned()))?;

    let mut tool_calls = Vec::new();

    for call in choice.message.tool_calls {
        let (arguments, argument_error) = if call.function.arguments.trim().is_empty() {
            (Value::Object(Default::default()), None)
        } else {
            match serde_json::from_str(&call.function.arguments) {
                Ok(arguments) => (arguments, None),
                Err(error) => (
                    Value::Object(Default::default()),
                    Some(format!("invalid tool arguments JSON: {error}")),
                ),
            }
        };

        tool_calls.push(LlmToolCall {
            id: call.id,
            name: call.function.name,
            arguments,
            argument_error,
        });
    }

    let content = choice.message.content.unwrap_or_default();

    if content.trim().is_empty() && tool_calls.is_empty() {
        tracing::warn!(
            finish_reason = ?choice.finish_reason,
            "model returned empty content without tool calls"
        );
    }

    Ok(LlmResponse {
        message: LlmMessage {
            role: LlmRole::Assistant,
            content,
            tool_calls,
            tool_call_id: None,
            reasoning_content: choice.message.reasoning_content,
        },
        usage: response
            .usage
            .map(|usage| Usage {
                input_tokens: usage.prompt_tokens,
                output_tokens: usage.completion_tokens,
            })
            .unwrap_or_default(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_content_and_usage() {
        let response = parse_response(
            r#"{
                "choices": [{
                    "message": { "role": "assistant", "content": "{\"ok\":true}" }
                }],
                "usage": { "prompt_tokens": 10, "completion_tokens": 3 }
            }"#,
        )
        .expect("parse response");

        assert_eq!(response.message.content, r#"{"ok":true}"#);
        assert!(response.message.tool_calls.is_empty());
        assert_eq!(response.usage.input_tokens, 10);
        assert_eq!(response.usage.output_tokens, 3);
    }

    #[test]
    fn parses_tool_calls() {
        let response = parse_response(
            r#"{
                "choices": [{
                    "message": {
                        "role": "assistant",
                        "content": "",
                        "tool_calls": [{
                            "id": "call-1",
                            "function": {
                                "name": "echo",
                                "arguments": "{\"text\":\"hi\"}"
                            }
                        }]
                    }
                }]
            }"#,
        )
        .expect("parse response");

        assert_eq!(response.message.tool_calls.len(), 1);
        assert_eq!(response.message.tool_calls[0].name, "echo");
        assert_eq!(response.message.tool_calls[0].arguments["text"], "hi");
        assert!(response.message.tool_calls[0].argument_error.is_none());
    }
}
