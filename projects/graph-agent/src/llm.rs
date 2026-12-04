use crate::message::{LlmImage, LlmMessage, LlmRole, Usage};
use crate::tool::{ToolDefinition, ToolRegistry, codes};
use crate::{Context, Node, NodeError, PromptTemplate, TransitionIndex};
use async_trait::async_trait;
use serde_json::Value;
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

static TOOL_CALL_COUNTER: AtomicU64 = AtomicU64::new(0);

/// An LLM-backed node.
///
/// The node provides its system prompt, its user prompt and transition logic.
/// The user prompt must describe the node's JSON output format and may use
/// `{{input}}` / `{{input.field}}` to render the previous node's JSON. The
/// rendered user prompt is recorded in History; raw input JSON is not appended.
/// The adapter parses the final reply as JSON and returns it as the node output.
pub trait LlmNode: Send + Sync {
    fn system(&self) -> &PromptTemplate;
    fn user(&self) -> &PromptTemplate;

    /// Skill names resolved through [`SkillRegistry`].
    fn skills(&self) -> &[String] {
        &[]
    }

    fn to(&self, output: &Value, ctx: &Context) -> Result<TransitionIndex, NodeError>;
    fn transition_count(&self) -> usize;
}

/// Engine-level LLM dependencies.
pub struct LlmRuntime {
    pub models: Arc<dyn ModelGateway>,
    pub tools: Arc<ToolRegistry>,
    pub skills: Arc<dyn SkillRegistry>,
}

impl LlmRuntime {
    pub fn new(
        models: Arc<dyn ModelGateway>,
        tools: Arc<ToolRegistry>,
        skills: Arc<dyn SkillRegistry>,
    ) -> Self {
        Self {
            models,
            tools,
            skills,
        }
    }
}

/// Per-node LLM configuration supplied through the context.
#[derive(Debug, Clone)]
pub struct LlmConfig {
    pub model: ModelProfileRef,
    pub shared_system: PromptTemplate,
    pub tools: Vec<String>,
    pub params: LlmParams,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelProfileRef(String);

impl ModelProfileRef {
    pub fn new(model: impl Into<String>) -> Self {
        Self(model.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Tool rounds one node may run before it must produce a final answer.
///
/// The loop ends when the model stops asking for tools, so a model that keeps
/// asking (a failing tool it retries, or "one more check" forever) would
/// otherwise issue unbounded billable requests and execute tools with side
/// effects. `output_retries` already bounds the other retry in this node; this
/// bounds the tool loop.
pub const DEFAULT_MAX_TOOL_ROUNDS: usize = 64;

#[derive(Debug, Clone, Default)]
pub struct LlmParams {
    pub temperature: Option<f32>,
    pub max_tokens: Option<u32>,
    pub timeout: Option<Duration>,
    /// Overrides [`DEFAULT_MAX_TOOL_ROUNDS`] for one node.
    pub max_tool_rounds: Option<usize>,
}

#[derive(Debug, Clone)]
pub struct LlmRequest {
    pub model: ModelProfileRef,
    pub params: LlmParams,
    pub messages: Vec<LlmMessage>,
    pub tools: Vec<Arc<ToolDefinition>>,
}

#[derive(Debug, Clone)]
pub struct LlmResponse {
    pub message: LlmMessage,
    pub usage: Usage,
}

impl LlmResponse {
    pub fn new(message: LlmMessage) -> Self {
        Self {
            message,
            usage: Usage::default(),
        }
    }

    pub fn final_answer(content: impl Into<String>) -> Self {
        Self::new(LlmMessage::assistant(content, Vec::new()))
    }

    pub fn tool_call(name: impl Into<String>, arguments: serde_json::Value) -> Self {
        Self::new(LlmMessage::assistant(
            "",
            vec![crate::message::LlmToolCall {
                id: format!("call-{}", TOOL_CALL_COUNTER.fetch_add(1, Ordering::Relaxed)),
                name: name.into(),
                arguments,
                argument_error: None,
            }],
        ))
    }

    pub fn tool_calls(tool_calls: Vec<crate::message::LlmToolCall>) -> Self {
        Self::new(LlmMessage::assistant("", tool_calls))
    }

    pub fn with_usage(mut self, usage: Usage) -> Self {
        self.usage = usage;
        self
    }

    pub fn with_content(mut self, content: impl Into<String>) -> Self {
        self.message.content = content.into();
        self
    }
}

#[async_trait]
pub trait ModelGateway: Send + Sync {
    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, ModelError>;

    /// Total prompt+completion context supported by the selected model.
    fn context_window(&self) -> Option<usize> {
        None
    }

    /// History is compacted before a request would exceed this. It is derived
    /// from the model, never from an individual agent.
    fn history_token_budget(&self) -> Option<usize> {
        self.context_window()
            .map(|window| window.saturating_mul(3) / 4)
    }
}

/// External skill registry. Skill names in an LLM node are resolved here.
pub trait SkillRegistry: Send + Sync {
    fn prompt(&self, id: &str) -> Result<Option<String>, SkillError>;
}

#[derive(Debug, thiserror::Error)]
pub enum ModelError {
    #[error("scripted model has no responses left")]
    Exhausted,
    #[error("model backend error: {0}")]
    Backend(String),
    #[error("invalid model response: {0}")]
    InvalidResponse(String),
}

#[derive(Debug, thiserror::Error)]
pub enum SkillError {
    #[error("skill error: {0}")]
    Failed(String),
}

pub(crate) struct LlmNodeAdapter<N> {
    inner: N,
}

impl<N> LlmNodeAdapter<N> {
    pub(crate) fn new(inner: N) -> Self {
        Self { inner }
    }
}

#[async_trait]
impl<N: LlmNode + 'static> Node for LlmNodeAdapter<N> {
    async fn run(&self, input: Value, ctx: &mut Context) -> Result<Value, NodeError> {
        let runtime = ctx.llm_runtime()?.clone();
        let history_budget = runtime.models.history_token_budget();
        let (shared_system, model, params, tools) = {
            let config = ctx.current_llm_config()?;
            (
                config.shared_system.clone(),
                config.model.clone(),
                config.params.clone(),
                config.tools.clone(),
            )
        };

        let shared_system = shared_system.render_with_input(ctx, &input)?;
        let node_system = self.inner.system().render_with_input(ctx, &input)?;
        let fixed_user = self.inner.user().render_with_input(ctx, &input)?;
        let system = join_system(shared_system, node_system);
        let system = append_skills(system, runtime.skills.as_ref(), self.inner.skills())?;
        let tools = runtime
            .tools
            .definitions(&tools)
            .map_err(|error| NodeError::failed(error.to_string()))?;
        let allowed = tools
            .iter()
            .map(|tool| tool.name.clone())
            .collect::<HashSet<_>>();

        // The node's user prompt is fully rendered from context and input; the
        // previous node's JSON is not appended separately.
        let user_text = fixed_user.trim().to_owned();
        // Everything that goes out with every request counts against the budget:
        // the tool definitions travel with the body (name, description and the
        // whole `input_schema`), so leaving them out let a large tool set push the
        // real request over the provider's limit while the budget said there was
        // room.
        let fixed_tokens =
            estimate_tokens(&system) + estimate_tokens(&user_text) + estimate_tool_tokens(&tools);
        // The history only grows by the messages this loop appends, so its size is kept as a
        // running total instead of re-estimating every message on every round: a node that
        // runs k rounds used to pay O(k^2) character walks over a history it had already
        // measured.
        let mut history_tokens = estimate_history_tokens(ctx.history().messages());
        let compressed = compress_history(
            &runtime,
            &model,
            history_budget,
            fixed_tokens,
            history_tokens,
            ctx,
        )
        .await?;
        if compressed {
            history_tokens = estimate_history_tokens(ctx.history().messages());
        }

        let user_message = LlmMessage::user(user_text);
        history_tokens += estimate_message_tokens(&user_message);
        ctx.history_mut().push(user_message);
        let mut messages = Vec::new();
        rebuild_messages(&mut messages, &system, ctx);

        let mut output_retries = 0u8;
        let max_tool_rounds = params.max_tool_rounds.unwrap_or(DEFAULT_MAX_TOOL_ROUNDS);
        let mut tool_rounds = 0usize;
        loop {
            // A single node can run a long tool loop. Re-check the budget on
            // every iteration; otherwise one node can grow past the provider's
            // context limit even though the node start was under budget.
            if compress_history(
                &runtime,
                &model,
                history_budget,
                fixed_tokens,
                history_tokens,
                ctx,
            )
            .await?
            {
                history_tokens = estimate_history_tokens(ctx.history().messages());
                rebuild_messages(&mut messages, &system, ctx);
            }
            // `LlmParams::timeout` is the per-request deadline: the gateway's own
            // timeout is client-wide, so a node that asks for a shorter (or longer)
            // budget had no effect until this call was wrapped.
            let complete = runtime.models.complete(LlmRequest {
                model: model.clone(),
                params: params.clone(),
                messages: messages.clone(),
                tools: tools.clone(),
            });
            let completed = match params.timeout {
                Some(limit) => tokio::time::timeout(limit, complete).await.map_err(|_| {
                    NodeError::failed(format!("LLM request timed out after {limit:?}"))
                })?,
                None => complete.await,
            };
            let response = completed.map_err(|error| NodeError::failed(error.to_string()))?;
            ctx.add_usage(response.usage);
            let message = response.message;
            let final_answer = message.tool_calls.is_empty();
            history_tokens += estimate_message_tokens(&message);
            ctx.history_mut().push(message.clone());
            messages.push(message.clone());
            if final_answer {
                match parse_node_output(&message.content) {
                    Ok(value) => return Ok(value),
                    Err(error) if output_retries == 0 => {
                        output_retries += 1;
                        let correction = LlmMessage::user(format!(
                            "Your previous final response could not be parsed as the JSON required by this node: {error}\n\
                             Return only one JSON object matching this node's output contract. \
                             Do not use Markdown fences, prose, or an empty response."
                        ));
                        history_tokens += estimate_message_tokens(&correction);
                        ctx.history_mut().push(correction.clone());
                        messages.push(correction);
                        continue;
                    }
                    Err(error) => return Err(error),
                }
            }

            let registry = ctx.tool_registry()?.clone();
            let tool_context = ctx.tool_context().clone();
            tool_rounds += 1;
            if tool_rounds > max_tool_rounds {
                return Err(NodeError::failed(format!(
                    "LLM node ran {max_tool_rounds} tool rounds without a final answer"
                )));
            }
            let mut image_tools = Vec::new();
            let mut pending_images = Vec::new();
            for call in message.tool_calls {
                let (content, images) = if !allowed.contains(&call.name) {
                    (
                        tool_error_json(
                            &call.name,
                            codes::DENIED,
                            "tool is not enabled for this node",
                        ),
                        Vec::new(),
                    )
                } else if let Some(error) = &call.argument_error {
                    // The provider emitted arguments that are not valid JSON.
                    // Report it as a tool error so the model can retry with
                    // well-formed arguments; the call itself is not executed.
                    (
                        tool_error_json(&call.name, codes::INVALID_ARGUMENTS, error),
                        Vec::new(),
                    )
                } else {
                    match registry
                        .call(&call.name, call.arguments, &tool_context)
                        .await
                    {
                        Ok(output) if output.is_error => (
                            tool_error_json(&call.name, 1000, &output.content),
                            Vec::new(),
                        ),
                        Ok(output) => (
                            output.content,
                            output
                                .images
                                .into_iter()
                                .map(|image| LlmImage {
                                    media_type: image.media_type,
                                    data_base64: image.data_base64,
                                })
                                .collect(),
                        ),
                        Err(error) => (
                            tool_error_json(&call.name, error.code, &error.message),
                            Vec::new(),
                        ),
                    }
                };
                let tool_message = LlmMessage::tool(call.id.clone(), content);
                history_tokens += estimate_message_tokens(&tool_message);
                ctx.history_mut().push(tool_message.clone());
                messages.push(tool_message);
                if !images.is_empty() {
                    image_tools.push(call.name);
                    pending_images.extend(images);
                }
            }
            // Tool messages must directly follow the assistant's tool_calls.
            // Attach returned images only after every tool response, otherwise
            // an image `user` message can split a multi-call tool batch and the
            // provider rejects the request.
            if !pending_images.is_empty() {
                let image_message = LlmMessage::user_with_images(
                    format!(
                        "Images returned by tools {}. Inspect them visually.",
                        image_tools.join(", ")
                    ),
                    pending_images,
                );
                history_tokens += estimate_message_tokens(&image_message);
                ctx.history_mut().push(image_message);
                // Images travel inline as base64 and every request re-sends the
                // whole history, so a run that screenshots each round grew the
                // request body for the rest of its life. Keep only this batch;
                // older pictures stay reachable through the file the tool
                // reported, and `read_image` can load them again.
                let expired = ctx.history_mut().expire_images(1);
                if expired > 0 {
                    // Dropping pictures from older messages shrinks the history; the running
                    // total would otherwise keep charging the budget for bytes that are no
                    // longer sent.
                    history_tokens = estimate_history_tokens(ctx.history().messages());
                }
                rebuild_messages(&mut messages, &system, ctx);
                if expired > 0 {
                    tracing::debug!(
                        expired,
                        "dropped images from earlier tool rounds out of the request"
                    );
                }
            }
        }
    }

    fn to(&self, output: &Value, ctx: &Context) -> Result<TransitionIndex, NodeError> {
        self.inner.to(output, ctx)
    }

    fn transition_count(&self) -> usize {
        self.inner.transition_count()
    }
}

fn parse_node_output(content: &str) -> Result<Value, NodeError> {
    let text = strip_json_fence(content.trim());
    if text.is_empty() {
        return Err(NodeError::failed("LLM node returned an empty response"));
    }
    if let Ok(value) = serde_json::from_str(text) {
        return Ok(value);
    }
    // Models frequently put raw newlines or tabs inside a JSON string instead
    // of escaping them. Repair only control characters inside strings; the
    // rest of the JSON shape is still validated strictly.
    let repaired = escape_control_characters(text);
    if let Ok(value) = serde_json::from_str(&repaired) {
        return Ok(value);
    }
    // Models occasionally wrap the final JSON object in prose. Keep the
    // strict parse above, then accept the last complete JSON object/array in
    // the response so a harmless explanation does not fail the whole run.
    if let Some(value) = last_json_value(&repaired) {
        return Ok(value);
    }
    let error = serde_json::from_str::<Value>(&repaired).expect_err("strict parse failed");
    Err(NodeError::failed(format!(
        "LLM node returned invalid JSON: {error}; response: {}",
        truncate_for_error(text)
    )))
}

/// Escape control characters that appear inside JSON strings. Raw `\n` and
/// `\t` are valid JSON whitespace outside strings, but not inside strings.
pub(crate) fn escape_control_characters(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_string = false;
    let mut escaped = false;
    for ch in text.chars() {
        if !in_string {
            if ch == '"' {
                in_string = true;
            }
            out.push(ch);
            continue;
        }
        if escaped {
            out.push(ch);
            escaped = false;
            continue;
        }
        match ch {
            '\\' => {
                out.push(ch);
                escaped = true;
            }
            '"' => {
                out.push(ch);
                in_string = false;
            }
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if ch <= '\u{1f}' => out.push_str(&format!("\\u{:04x}", ch as u32)),
            _ => out.push(ch),
        }
    }
    out
}

fn last_json_value(text: &str) -> Option<Value> {
    let bytes = text.as_bytes();
    let mut last = None;
    for start in 0..bytes.len() {
        let opening = bytes[start];
        if opening != b'{' && opening != b'[' {
            continue;
        }
        let closing = if opening == b'{' { b'}' } else { b']' };
        let mut stack = vec![closing];
        let mut in_string = false;
        let mut escaped = false;
        for end in start + 1..bytes.len() {
            let byte = bytes[end];
            if in_string {
                if escaped {
                    escaped = false;
                } else if byte == b'\\' {
                    escaped = true;
                } else if byte == b'"' {
                    in_string = false;
                }
                continue;
            }
            match byte {
                b'"' => in_string = true,
                b'{' => stack.push(b'}'),
                b'[' => stack.push(b']'),
                b'}' | b']' => {
                    if stack.pop() != Some(byte) {
                        break;
                    }
                    if stack.is_empty() {
                        if let Ok(value) = serde_json::from_str(&text[start..=end]) {
                            last = Some(value);
                        }
                        break;
                    }
                }
                _ => {}
            }
        }
    }
    last
}

fn strip_json_fence(text: &str) -> &str {
    let Some(rest) = text.strip_prefix("```") else {
        return text;
    };
    let rest = rest.strip_prefix("json").unwrap_or(rest);
    let rest = rest.strip_prefix('\n').unwrap_or(rest);
    rest.strip_suffix("```").map(str::trim_end).unwrap_or(text)
}

pub(crate) fn truncate_for_error(text: &str) -> String {
    const MAX_CHARS: usize = 500;
    if text.chars().count() <= MAX_CHARS {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(MAX_CHARS).collect();
    out.push('…');
    out
}

/// Returns true when the shared history was rewritten and callers must rebuild
/// their outgoing message list.
async fn compress_history(
    runtime: &LlmRuntime,
    model: &ModelProfileRef,
    budget: Option<usize>,
    fixed_tokens: usize,
    history_tokens: usize,
    ctx: &mut Context,
) -> Result<bool, NodeError> {
    let Some(budget) = budget else {
        return Ok(false);
    };
    if fixed_tokens + history_tokens <= budget {
        return Ok(false);
    }

    let keep_budget = (budget / 4).max(1);
    let keep_from = {
        let messages = ctx.history().messages();
        let estimates = message_estimates(messages);
        let keep_from = keep_start(messages, &estimates, keep_budget);
        // The assistant call and its tool results must reach the provider
        // together: summarizing the batch the model is working with would
        // replace the tool output with a summary, so the model would call the
        // tool again and again.
        match trailing_tool_batch_start(messages) {
            Some(batch_start) => keep_from.min(batch_start),
            // Tool results without the call that produced them are not a state
            // the model can continue from - leave the history alone.
            None if messages
                .last()
                .is_some_and(|message| message.role == LlmRole::Tool) =>
            {
                return Ok(false);
            }
            None => keep_from,
        }
    };
    // `keep_start` answers `messages.len()` when the last message alone exceeds
    // the keep budget. Summarizing everything then swallowed the node's own user
    // prompt - the model got a summary of its instruction instead of the
    // instruction - so the last message is always kept and the rest is
    // compressed around it.
    let keep_from = keep_from.min(ctx.history().messages().len().saturating_sub(1));
    if keep_from == 0 {
        return Ok(false);
    }

    let older = &ctx.history().messages()[..keep_from];
    let transcript = render_transcript(older);
    let summary = match summarize_history(runtime, model, &transcript).await {
        Ok((summary, usage)) => {
            // The summary request is a request like any other: leaving its usage
            // out made the run's token count depend on whether a compression
            // happened, and compression sessions are the expensive ones.
            ctx.add_usage(usage);
            summary
        }
        Err(_) => format!("[{} earlier messages omitted]", older.len()),
    };
    ctx.history_mut().replace_with_summary(keep_from, summary);
    Ok(true)
}

async fn summarize_history(
    runtime: &LlmRuntime,
    model: &ModelProfileRef,
    transcript: &str,
) -> Result<(String, Usage), ModelError> {
    let response = runtime
        .models
        .complete(LlmRequest {
            model: model.clone(),
            params: LlmParams::default(),
            messages: vec![
                LlmMessage::system(
                    "Compress the agent conversation. Keep facts, decisions, file paths, \
                     object names, completed work, and unresolved problems. Do not invent. \
                     Reply with the summary text only.",
                ),
                LlmMessage::user(transcript),
            ],
            tools: Vec::new(),
        })
        .await?;
    Ok((response.message.content, response.usage))
}

fn estimate_history_tokens(messages: &[LlmMessage]) -> usize {
    messages.iter().map(estimate_message_tokens).sum()
}

/// Per-message estimates, measured once for both the budget check and the keep window.
fn message_estimates(messages: &[LlmMessage]) -> Vec<usize> {
    messages.iter().map(estimate_message_tokens).collect()
}

/// Every part of a message that `openai::message_json` sends back to the
/// provider, not just `content`: base64 images and `reasoning_content` are
/// re-sent on every turn and dominated the budget when only `content` was
/// counted, so compression never triggered before the provider rejected the
/// request.
fn estimate_message_tokens(message: &LlmMessage) -> usize {
    let tool_calls = serde_json::to_string(&message.tool_calls).unwrap_or_default();
    let reasoning = message.reasoning_content.as_deref().unwrap_or_default();
    let images: usize = message
        .images
        .iter()
        .map(|image| estimate_tokens(&image.media_type) + estimate_tokens(&image.data_base64))
        .sum();
    estimate_tokens(&message.content)
        + estimate_tokens(&tool_calls)
        + estimate_tokens(reasoning)
        + images
}

/// Index of the assistant message that opened the trailing tool batch, when the
/// history ends inside one (a call without results yet) or right after one.
fn trailing_tool_batch_start(messages: &[LlmMessage]) -> Option<usize> {
    for (index, message) in messages.iter().enumerate().rev() {
        match message.role {
            LlmRole::Tool => continue,
            LlmRole::Assistant if !message.tool_calls.is_empty() => return Some(index),
            _ => return None,
        }
    }
    None
}

/// Tokens the tool definitions add to every request body: `openai::tool_json`
/// sends the name, the description and the whole `input_schema`.
fn estimate_tool_tokens(tools: &[Arc<ToolDefinition>]) -> usize {
    tools
        .iter()
        .map(|tool| {
            estimate_tokens(&tool.name)
                + estimate_tokens(&tool.description)
                + estimate_tokens(&serde_json::to_string(&tool.input_schema).unwrap_or_default())
        })
        .sum()
}

fn estimate_tokens(text: &str) -> usize {
    // ASCII averages roughly four characters per token. Non-ASCII text
    // (especially CJK, common in design documents) is counted as one token
    // per character so the budget errs on the safe side.
    let ascii = text.chars().filter(|ch| ch.is_ascii()).count();
    let non_ascii = text.chars().count() - ascii;
    ascii.div_ceil(4) + non_ascii + 1
}

fn keep_start(messages: &[LlmMessage], estimates: &[usize], keep_budget: usize) -> usize {
    let mut tokens = 0;
    let mut start = messages.len();
    for (index, estimate) in estimates.iter().enumerate().rev() {
        tokens += *estimate;
        if tokens > keep_budget {
            start = index + 1;
            break;
        }
        start = index;
    }
    while start < messages.len() && messages[start].role == LlmRole::Tool {
        start += 1;
    }
    start
}

fn render_transcript(messages: &[LlmMessage]) -> String {
    // The transcript is model input for the summary call. Cap it so a runaway
    // history does not turn compression itself into another context overflow.
    const MAX_TRANSCRIPT_CHARS: usize = 80_000;
    let mut out = String::new();
    for message in messages {
        let role = match message.role {
            LlmRole::System => "system",
            LlmRole::User => "user",
            LlmRole::Assistant => "assistant",
            LlmRole::Tool => "tool",
        };
        out.push('[');
        out.push_str(role);
        out.push_str("]\n");
        if !message.content.is_empty() {
            out.push_str(&message.content);
            out.push('\n');
        }
        if !message.tool_calls.is_empty() {
            out.push_str("tool calls: ");
            out.push_str(&serde_json::to_string(&message.tool_calls).unwrap_or_default());
            out.push('\n');
        }
    }
    if out.chars().count() <= MAX_TRANSCRIPT_CHARS {
        return out;
    }
    let half = MAX_TRANSCRIPT_CHARS / 2;
    let head: String = out.chars().take(half).collect();
    let tail: String = out
        .chars()
        .rev()
        .take(half)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("{head}\n...[transcript truncated]...\n{tail}")
}

fn tool_error_json(tool: &str, code: u32, message: &str) -> String {
    serde_json::json!({
        "tool": tool,
        "error": { "code": code, "message": message },
    })
    .to_string()
}

/// Rebuild the request body from the system prompt plus the current history.
///
/// The adapter keeps a local message list so each request can be cloned from
/// it; anything that changes the history in place (compaction, expiring
/// earlier tool images) has to rebuild it, otherwise the request keeps sending
/// a version of the history that no longer exists.
fn rebuild_messages(messages: &mut Vec<LlmMessage>, system: &str, ctx: &Context) {
    messages.clear();
    if !system.is_empty() {
        messages.push(LlmMessage::system(system.to_owned()));
    }
    messages.extend(ctx.history().messages().iter().cloned());
}

fn join_system(shared: String, node: String) -> String {
    match (shared.is_empty(), node.is_empty()) {
        (true, true) => String::new(),
        (true, false) => node,
        (false, true) => shared,
        (false, false) => format!("{shared}\n\n{node}"),
    }
}

fn append_skills(
    mut system: String,
    registry: &dyn SkillRegistry,
    names: &[String],
) -> Result<String, NodeError> {
    let mut seen = HashSet::new();
    let mut skills = Vec::new();

    for name in names {
        if !seen.insert(name.as_str()) {
            continue;
        }

        let prompt = registry
            .prompt(name)
            .map_err(|error| NodeError::failed(error.to_string()))?
            .ok_or_else(|| NodeError::failed(format!("unknown skill: {name}")))?;
        skills.push((name, prompt));
    }

    if skills.is_empty() {
        return Ok(system);
    }

    if !system.is_empty() {
        system.push_str("\n\n");
    }
    system.push_str("## Skills\n");

    for (name, prompt) in skills {
        system.push_str("\n### ");
        system.push_str(name);
        system.push_str("\n\n");
        system.push_str(prompt.trim());
        system.push('\n');
    }

    Ok(system)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Agent, Graph, LlmConfig, LlmParams, PromptTemplate, ScriptedModel, Tool, ToolContext,
        ToolDefinition, ToolError, ToolImage, ToolOutput, ToolRegistry,
    };
    use std::sync::Arc;

    struct TestLlm;

    struct BigTool;

    struct ImageTool;

    #[async_trait]
    impl Tool for ImageTool {
        fn definition(&self) -> ToolDefinition {
            ToolDefinition {
                name: "image".to_owned(),
                description: "Return an image.".to_owned(),
                input_schema: serde_json::json!({ "type": "object" }),
            }
        }

        async fn call(
            &self,
            _arguments: Value,
            _context: &ToolContext,
        ) -> Result<ToolOutput, ToolError> {
            Ok(ToolOutput::success("image").with_images(vec![ToolImage {
                media_type: "image/png".to_owned(),
                data_base64: "AA==".to_owned(),
            }]))
        }
    }

    struct EchoTool;

    #[async_trait]
    impl Tool for EchoTool {
        fn definition(&self) -> ToolDefinition {
            ToolDefinition {
                name: "echo".to_owned(),
                description: "Return text.".to_owned(),
                input_schema: serde_json::json!({ "type": "object" }),
            }
        }

        async fn call(
            &self,
            _arguments: Value,
            _context: &ToolContext,
        ) -> Result<ToolOutput, ToolError> {
            Ok(ToolOutput::success("ok"))
        }
    }

    #[async_trait]
    impl Tool for BigTool {
        fn definition(&self) -> ToolDefinition {
            ToolDefinition {
                name: "big".to_owned(),
                description: "Return a large result.".to_owned(),
                input_schema: serde_json::json!({ "type": "object" }),
            }
        }

        async fn call(
            &self,
            _arguments: Value,
            _context: &ToolContext,
        ) -> Result<ToolOutput, ToolError> {
            Ok(ToolOutput::success("x".repeat(10_000)))
        }
    }

    impl LlmNode for TestLlm {
        fn system(&self) -> &PromptTemplate {
            static TEMPLATE: std::sync::OnceLock<PromptTemplate> = std::sync::OnceLock::new();
            TEMPLATE.get_or_init(|| PromptTemplate::literal(""))
        }

        fn user(&self) -> &PromptTemplate {
            static TEMPLATE: std::sync::OnceLock<PromptTemplate> = std::sync::OnceLock::new();
            TEMPLATE.get_or_init(|| PromptTemplate::literal(""))
        }

        fn to(&self, _output: &Value, _ctx: &Context) -> Result<TransitionIndex, NodeError> {
            Ok(TransitionIndex(0))
        }

        fn transition_count(&self) -> usize {
            1
        }
    }

    #[test]
    fn parses_json_after_prose() {
        let value =
            parse_node_output("Cargo.toml 没有代码元素，无需修改。\n\n{\"ok\":true}").unwrap();
        assert_eq!(value, serde_json::json!({ "ok": true }));
    }

    #[test]
    fn parses_json_with_raw_control_characters_in_strings() {
        let value = parse_node_output(
            "{\"message\":\"first line\nsecond line\tindented\r\\\"quoted\\\"\"}",
        )
        .unwrap();
        assert_eq!(
            value["message"],
            "first line\nsecond line\tindented\r\"quoted\""
        );
    }

    #[test]
    fn parses_fenced_json_with_raw_newlines() {
        let value =
            parse_node_output("```json\n{\"message\":\"line one\nline two\",\"ok\":true}\n```")
                .unwrap();
        assert_eq!(value["message"], "line one\nline two");
        assert_eq!(value["ok"], true);
    }

    struct NoSkills;

    impl SkillRegistry for NoSkills {
        fn prompt(&self, _id: &str) -> Result<Option<String>, SkillError> {
            Ok(None)
        }
    }

    #[tokio::test]
    async fn images_follow_all_tool_messages() {
        let mut tools = ToolRegistry::new();
        tools.register(Arc::new(ImageTool)).unwrap();
        tools.register(Arc::new(EchoTool)).unwrap();
        let model = Arc::new(ScriptedModel::new(vec![
            LlmResponse::tool_calls(vec![
                crate::message::LlmToolCall {
                    id: "call-image".to_owned(),
                    name: "image".to_owned(),
                    arguments: serde_json::json!({}),
                    argument_error: None,
                },
                crate::message::LlmToolCall {
                    id: "call-echo".to_owned(),
                    name: "echo".to_owned(),
                    arguments: serde_json::json!({}),
                    argument_error: None,
                },
            ]),
            LlmResponse::final_answer(serde_json::json!({ "ok": true }).to_string()),
        ]));
        let llm = Arc::new(LlmRuntime::new(
            model.clone(),
            Arc::new(tools),
            Arc::new(NoSkills),
        ));
        let graph = Graph::builder("image-order")
            .entry("agent")
            .exit("done")
            .llm_node("agent", TestLlm)
            .edge("agent", 0, "done")
            .build()
            .unwrap();
        let agent = Agent::new("image-order", graph, llm);

        let mut context = Context::new();
        context.set_llm_config(
            "agent",
            LlmConfig {
                model: ModelProfileRef::new("test"),
                shared_system: PromptTemplate::literal(""),
                tools: vec!["image".to_owned(), "echo".to_owned()],
                params: LlmParams::default(),
            },
        );
        agent
            .run(context, serde_json::json!("inspect"))
            .await
            .unwrap();

        let requests = model.requests();
        let messages = &requests[1].messages;
        let call_index = messages
            .iter()
            .rposition(|message| !message.tool_calls.is_empty())
            .expect("assistant tool call");
        let after = &messages[call_index + 1..];
        assert_eq!(after[0].role, LlmRole::Tool);
        assert_eq!(after[0].tool_call_id.as_deref(), Some("call-image"));
        assert_eq!(after[1].role, LlmRole::Tool);
        assert_eq!(after[1].tool_call_id.as_deref(), Some("call-echo"));
        assert_eq!(after[2].role, LlmRole::User);
        assert_eq!(after[2].images.len(), 1);
    }

    #[tokio::test]
    async fn only_the_latest_tool_images_travel_with_the_next_request() {
        // Every request carries the whole history and images are inline base64,
        // so keeping each round's screenshot would grow the request body for the
        // rest of the run.
        let mut tools = ToolRegistry::new();
        tools.register(Arc::new(ImageTool)).unwrap();
        let image_call = || {
            LlmResponse::tool_calls(vec![crate::message::LlmToolCall {
                id: "call-image".to_owned(),
                name: "image".to_owned(),
                arguments: serde_json::json!({}),
                argument_error: None,
            }])
        };
        let model = Arc::new(ScriptedModel::new(vec![
            image_call(),
            image_call(),
            LlmResponse::final_answer(serde_json::json!({ "ok": true }).to_string()),
        ]));
        let llm = Arc::new(LlmRuntime::new(
            model.clone(),
            Arc::new(tools),
            Arc::new(NoSkills),
        ));
        let graph = Graph::builder("image-retention")
            .entry("agent")
            .exit("done")
            .llm_node("agent", TestLlm)
            .edge("agent", 0, "done")
            .build()
            .unwrap();
        let agent = Agent::new("image-retention", graph, llm);

        let mut context = Context::new();
        context.set_llm_config(
            "agent",
            LlmConfig {
                model: ModelProfileRef::new("test"),
                shared_system: PromptTemplate::literal(""),
                tools: vec!["image".to_owned()],
                params: LlmParams::default(),
            },
        );
        agent
            .run(context, serde_json::json!("inspect"))
            .await
            .unwrap();

        let requests = model.requests();
        assert_eq!(requests.len(), 3);
        let third = &requests[2].messages;
        let images: usize = third.iter().map(|message| message.images.len()).sum();
        assert_eq!(images, 1, "only the newest tool image is attached");
        assert!(
            third
                .iter()
                .any(|message| message.content.contains("no longer attached")),
            "the earlier image is replaced by a line the model can follow"
        );
    }

    #[tokio::test]
    async fn history_is_compressed_before_the_request() {
        let model = Arc::new(
            ScriptedModel::new(vec![
                LlmResponse::final_answer("SUMMARY"),
                LlmResponse::final_answer(serde_json::json!({ "ok": true }).to_string()),
            ])
            // A 54-token window yields the 40-token history budget used below.
            .with_context_window(54),
        );
        let llm = Arc::new(LlmRuntime::new(
            model.clone(),
            Arc::new(ToolRegistry::new()),
            Arc::new(NoSkills),
        ));
        let graph = Graph::builder("compress")
            .entry("agent")
            .exit("done")
            .llm_node("agent", TestLlm)
            .edge("agent", 0, "done")
            .build()
            .unwrap();
        let agent = Agent::new("compress", graph, llm);

        let mut context = Context::new();
        for index in 0..20 {
            context.history_mut().push(LlmMessage::user(format!(
                "old message {index} with enough text to count"
            )));
        }
        context.set_llm_config(
            "agent",
            LlmConfig {
                model: ModelProfileRef::new("test"),
                shared_system: PromptTemplate::literal(""),
                tools: Vec::new(),
                params: LlmParams::default(),
            },
        );

        let output = agent.run(context, serde_json::json!("new")).await.unwrap();
        let messages = output.context.history().messages();
        assert!(
            messages[0]
                .content
                .starts_with("[earlier conversation summary]")
        );
        assert!(messages[0].content.contains("SUMMARY"));
        assert!(
            !messages
                .iter()
                .any(|message| message.content.starts_with("old message 0 "))
        );
        assert_eq!(
            messages.last().unwrap().content,
            serde_json::json!({ "ok": true }).to_string()
        );

        let requests = model.requests();
        assert_eq!(requests.len(), 2);
        assert!(requests[0].messages[1].content.contains("old message 0"));
        assert!(requests[1].messages.iter().any(|message| {
            message
                .content
                .starts_with("[earlier conversation summary]")
        }));
        assert!(
            !requests[1]
                .messages
                .iter()
                .any(|message| message.content.starts_with("old message 0 "))
        );
    }

    #[tokio::test]
    async fn history_is_compressed_during_a_long_tool_loop() {
        let mut tools = ToolRegistry::new();
        tools.register(Arc::new(BigTool)).unwrap();
        let model = Arc::new(
            ScriptedModel::new(vec![
                LlmResponse::final_answer("SUMMARY-1"),
                LlmResponse::tool_call("big", serde_json::json!({})),
                LlmResponse::final_answer("SUMMARY-2"),
                LlmResponse::final_answer(serde_json::json!({ "ok": true }).to_string()),
            ])
            // A 667-token window yields the 500-token history budget used below.
            .with_context_window(667),
        );
        let llm = Arc::new(LlmRuntime::new(
            model.clone(),
            Arc::new(tools),
            Arc::new(NoSkills),
        ));
        let graph = Graph::builder("compress-loop")
            .entry("agent")
            .exit("done")
            .llm_node("agent", TestLlm)
            .edge("agent", 0, "done")
            .build()
            .unwrap();
        let agent = Agent::new("compress-loop", graph, llm);

        let mut context = Context::new();
        for index in 0..20 {
            context.history_mut().push(LlmMessage::user(format!(
                "old message {index} {}",
                "y".repeat(500)
            )));
        }
        context.set_llm_config(
            "agent",
            LlmConfig {
                model: ModelProfileRef::new("test"),
                shared_system: PromptTemplate::literal(""),
                tools: vec!["big".to_owned()],
                params: LlmParams::default(),
            },
        );

        let output = agent.run(context, serde_json::json!("new")).await.unwrap();
        assert_eq!(output.output, serde_json::json!({ "ok": true }));

        let requests = model.requests();
        assert_eq!(requests.len(), 4);
        let final_request = &requests[3];
        assert!(final_request.messages.iter().any(|message| {
            message
                .content
                .starts_with("[earlier conversation summary]")
        }));
        assert!(
            !final_request
                .messages
                .iter()
                .any(|message| message.content.starts_with("old message 0 "))
        );
        let chars: usize = final_request
            .messages
            .iter()
            .map(|message| message.content.chars().count())
            .sum();
        assert!(
            chars < 20_000,
            "history should be compacted, got {chars} chars"
        );
    }
}
