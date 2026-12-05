use super::dsml;
use super::message::{LlmMessage, LlmRole, LlmToolCall, Usage};
use super::model::{LlmRequest, LlmResponse, ModelError, ModelGateway};
use super::retry::{MAX_RATE_LIMIT_RETRIES, rate_limit_delay, sleep_backoff};
use super::tool::ToolDefinition;
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;

/// Which vendor extensions an endpoint speaks on top of the shared
/// chat-completions format.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ProviderProfile {
    #[default]
    OpenAi,
    DeepSeek,
}

impl ProviderProfile {
    /// The profile an endpoint with this URL and model speaks.
    pub fn for_endpoint(base_url: &str, model: &str) -> Self {
        let base_url = base_url.to_ascii_lowercase();
        let model = model.to_ascii_lowercase();
        let deepseek = base_url.contains("deepseek")
            || model.starts_with("deepseek")
            || model == "deepseek-chat"
            || model == "deepseek-reasoner";

        if deepseek {
            ProviderProfile::DeepSeek
        } else {
            ProviderProfile::OpenAi
        }
    }
}

/// Context window of known model families.
pub fn context_window_for_model(model: &str) -> Option<usize> {
    let model = model.to_ascii_lowercase();

    if model.contains("deepseek") {
        Some(1_000_000)
    } else if model.contains("gpt-4.1") {
        Some(1_047_576)
    } else if model.contains("gpt-4o") {
        Some(128_000)
    } else if model.contains("claude") {
        Some(200_000)
    } else {
        // `qwen` and every unrecognised model: a local server's default.
        Some(32_768)
    }
}

#[derive(Debug, Clone)]
pub struct OpenAiCompatibleConfig {
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    /// Prompt+completion context supported by the model.
    pub context_window: Option<usize>,
    pub timeout: Duration,
    pub max_retries: u32,
    /// Which vendor extensions this endpoint speaks.
    pub provider: ProviderProfile,
    /// Ask the endpoint for a JSON object reply.
    pub json_output: bool,
    /// Enable provider-native reasoning for [`ProviderProfile::DeepSeek`].
    pub thinking: bool,
    /// DeepSeek reasoning effort: "low", "high" or "max".
    pub reasoning_effort: Option<String>,
}

impl OpenAiCompatibleConfig {
    pub fn new(
        base_url: impl Into<String>,
        api_key: impl Into<String>,
        model: impl Into<String>,
    ) -> Self {
        let base_url = base_url.into();
        let model = model.into();
        let context_window = context_window_for_model(&model);

        Self {
            base_url,
            api_key: api_key.into(),
            model,
            context_window,
            timeout: Duration::from_secs(120),
            max_retries: 3,
            provider: ProviderProfile::OpenAi,
            json_output: true,
            thinking: true,
            reasoning_effort: Some("high".to_owned()),
        }
    }

    pub fn with_context_window(mut self, context_window: usize) -> Self {
        self.context_window = Some(context_window);
        self
    }

    pub fn with_provider(mut self, provider: ProviderProfile) -> Self {
        self.provider = provider;
        self
    }

    pub fn with_json_output(mut self, json_output: bool) -> Self {
        self.json_output = json_output;
        self
    }

    pub fn with_thinking(mut self, thinking: bool) -> Self {
        self.thinking = thinking;
        self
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
    fn context_window(&self) -> Option<usize> {
        self.config.context_window
    }

    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, ModelError> {
        let body = request_body(&self.config, &request);
        let url = format!(
            "{}/chat/completions",
            self.config.base_url.trim_end_matches('/')
        );
        let mut rate_limit_attempt = 0u32;
        let mut transient_attempt = 0u32;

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
                        let text = match response.text().await {
                            Ok(text) => text,
                            Err(error) if transient_attempt < self.config.max_retries => {
                                tracing::warn!(
                                    attempt = transient_attempt + 1,
                                    %error,
                                    "LLM response body decode failed; retrying"
                                );
                                sleep_backoff(transient_attempt).await;
                                transient_attempt = transient_attempt.saturating_add(1);
                                continue;
                            }
                            Err(error) => return Err(ModelError::Backend(error.to_string())),
                        };

                        return match parse_response(&text) {
                            Ok(response) => Ok(response),
                            Err(error @ ModelError::InvalidResponse(_))
                                if transient_attempt < self.config.max_retries =>
                            {
                                tracing::warn!(
                                    attempt = transient_attempt + 1,
                                    %error,
                                    "LLM returned an invalid body; retrying"
                                );
                                sleep_backoff(transient_attempt).await;
                                transient_attempt = transient_attempt.saturating_add(1);
                                continue;
                            }
                            Err(error) => Err(error),
                        };
                    }

                    if status.as_u16() == 429 {
                        if rate_limit_attempt >= MAX_RATE_LIMIT_RETRIES {
                            let body = response.text().await.unwrap_or_default();
                            return Err(ModelError::Backend(format!(
                                "HTTP {status} after {MAX_RATE_LIMIT_RETRIES} retries: {body}"
                            )));
                        }

                        let delay = rate_limit_delay(rate_limit_attempt, response.headers());
                        let body = response.text().await.unwrap_or_default();
                        tracing::warn!(
                            attempt = rate_limit_attempt + 1,
                            delay_ms = delay.as_millis(),
                            body = %body.chars().take(200).collect::<String>(),
                            "LLM rate limited (429); retrying"
                        );
                        tokio::time::sleep(delay).await;
                        rate_limit_attempt = rate_limit_attempt.saturating_add(1);
                        continue;
                    }

                    let text = match response.text().await {
                        Ok(text) => text,
                        Err(error) if transient_attempt < self.config.max_retries => {
                            tracing::warn!(
                                attempt = transient_attempt + 1,
                                %error,
                                "LLM error response body decode failed; retrying"
                            );
                            sleep_backoff(transient_attempt).await;
                            transient_attempt = transient_attempt.saturating_add(1);
                            continue;
                        }
                        Err(error) => return Err(ModelError::Backend(error.to_string())),
                    };

                    if status.as_u16() == 400 && is_context_window_error(&text) {
                        return Err(ModelError::ContextWindow(text));
                    }

                    if status.is_server_error() && transient_attempt < self.config.max_retries {
                        tracing::warn!(
                            attempt = transient_attempt + 1,
                            delay_ms = super::retry::backoff(transient_attempt).as_millis(),
                            "LLM request failed; retrying"
                        );
                        sleep_backoff(transient_attempt).await;
                        transient_attempt = transient_attempt.saturating_add(1);
                        continue;
                    }

                    return Err(ModelError::Backend(format!("HTTP {status}: {text}")));
                }
                Err(error) => {
                    if transient_attempt < self.config.max_retries {
                        tracing::warn!(
                            attempt = transient_attempt + 1,
                            %error,
                            "LLM request failed; retrying"
                        );
                        sleep_backoff(transient_attempt).await;
                        transient_attempt = transient_attempt.saturating_add(1);
                        continue;
                    }

                    return Err(ModelError::Backend(error.to_string()));
                }
            }
        }
    }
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
    if config.json_output {
        body["response_format"] = json!({ "type": "json_object" });
    }

    if config.provider == ProviderProfile::DeepSeek {
        body["thinking"] = json!({
            "type": if config.thinking { "enabled" } else { "disabled" }
        });

        if config.thinking
            && let Some(effort) = &config.reasoning_effort
        {
            body["reasoning_effort"] = json!(effort);
        }
    }

    body
}

fn message_json(message: &LlmMessage) -> Value {
    match message.role {
        LlmRole::System => json!({ "role": "system", "content": message.content }),
        LlmRole::User => {
            if message.images.is_empty() {
                json!({ "role": "user", "content": message.content })
            } else {
                let mut parts = vec![json!({
                    "type": "text",
                    "text": message.content,
                })];

                for image in &message.images {
                    parts.push(json!({
                        "type": "image_url",
                        "image_url": {
                            "url": format!(
                                "data:{};base64,{}",
                                image.media_type, image.data_base64
                            )
                        }
                    }));
                }

                json!({ "role": "user", "content": parts })
            }
        }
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

    let mut content = choice.message.content.unwrap_or_default();

    // Some providers put tool calls in the content as DSML markup instead of
    // the structured field. Only consult it when no structured call exists.
    if tool_calls.is_empty()
        && let Some((calls, remaining)) = dsml::parse_tool_calls(&content)
    {
        tool_calls = calls;
        content = remaining;
    }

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
            images: Vec::new(),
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

    fn request(message: LlmMessage) -> LlmRequest {
        LlmRequest {
            model: String::new(),
            params: Default::default(),
            messages: vec![message],
            tools: Vec::new(),
            response_schema: None,
        }
    }

    #[test]
    fn an_openai_request_asks_for_json_but_not_thinking() {
        let config = OpenAiCompatibleConfig::new("https://api.example/v1", "key", "gpt-4o");
        let body = request_body(&config, &request(LlmMessage::user("hi")));

        assert_eq!(body["response_format"]["type"], "json_object");
        assert!(body.get("thinking").is_none());
        assert!(body.get("reasoning_effort").is_none());
    }

    #[test]
    fn a_deepseek_request_enables_thinking() {
        let config =
            OpenAiCompatibleConfig::new("https://api.deepseek.com", "key", "deepseek-chat")
                .with_provider(ProviderProfile::DeepSeek);
        let body = request_body(&config, &request(LlmMessage::user("hi")));

        assert_eq!(body["thinking"]["type"], "enabled");
        assert_eq!(body["reasoning_effort"], "high");
    }

    #[test]
    fn a_user_message_with_images_uses_multipart_content() {
        let message = LlmMessage::user("look").with_images(vec![crate::llm::LlmImage {
            media_type: "image/png".to_owned(),
            data_base64: "abc".to_owned(),
        }]);
        let body = message_json(&message);

        assert_eq!(body["content"][0]["type"], "text");
        assert_eq!(body["content"][1]["type"], "image_url");
        assert_eq!(
            body["content"][1]["image_url"]["url"],
            "data:image/png;base64,abc"
        );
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

/// Whether a provider error reports a prompt larger than the context window.
/// DeepSeek answers 400 with a message containing "maximum context length";
/// other OpenAI-compatible servers use "context window" or "too many tokens".
fn is_context_window_error(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    text.contains("context")
        && (text.contains("length")
            || text.contains("window")
            || text.contains("too long")
            || text.contains("too many tokens")
            || text.contains("maximum"))
}

#[cfg(test)]
mod context_window_tests {
    use super::is_context_window_error;

    #[test]
    fn deepseek_context_length_is_recognised() {
        assert!(is_context_window_error(
            "This model's maximum context length is 131072 tokens. However, you requested 140000 tokens."
        ));
        assert!(is_context_window_error("context window exceeded"));
        assert!(!is_context_window_error("invalid api key"));
    }
}
