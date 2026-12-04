//! The history budget: what one request may carry, and how older rounds are compressed.
//!
//! The estimates, the keep window and the compression request are one rule set: a run's context
//! size is decided here, not in the node adapter that calls it.

use crate::message::{LlmMessage, LlmRole, Usage};
use crate::tool::ToolDefinition;
use crate::{Context, NodeError};
use std::sync::Arc;

use super::{LlmParams, LlmRequest, LlmRuntime, ModelError, ModelProfileRef};

/// Returns true when the shared history was rewritten and callers must rebuild
/// their outgoing message list.
pub(crate) async fn compress_history(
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

pub(crate) async fn summarize_history(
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

pub(crate) fn estimate_history_tokens(messages: &[LlmMessage]) -> usize {
    messages.iter().map(estimate_message_tokens).sum()
}

/// Per-message estimates, measured once for both the budget check and the keep window.
pub(crate) fn message_estimates(messages: &[LlmMessage]) -> Vec<usize> {
    messages.iter().map(estimate_message_tokens).collect()
}

/// Every part of a message that `openai::message_json` sends back to the
/// provider, not just `content`: base64 images and `reasoning_content` are
/// re-sent on every turn and dominated the budget when only `content` was
/// counted, so compression never triggered before the provider rejected the
/// request.
pub(crate) fn estimate_message_tokens(message: &LlmMessage) -> usize {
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
pub(crate) fn trailing_tool_batch_start(messages: &[LlmMessage]) -> Option<usize> {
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
pub(crate) fn estimate_tool_tokens(tools: &[Arc<ToolDefinition>]) -> usize {
    tools
        .iter()
        .map(|tool| {
            estimate_tokens(&tool.name)
                + estimate_tokens(&tool.description)
                + estimate_tokens(&serde_json::to_string(&tool.input_schema).unwrap_or_default())
        })
        .sum()
}

pub(crate) fn estimate_tokens(text: &str) -> usize {
    // ASCII averages roughly four characters per token. Non-ASCII text
    // (especially CJK, common in design documents) is counted as one token
    // per character so the budget errs on the safe side.
    let ascii = text.chars().filter(|ch| ch.is_ascii()).count();
    let non_ascii = text.chars().count() - ascii;
    ascii.div_ceil(4) + non_ascii + 1
}

pub(crate) fn keep_start(
    messages: &[LlmMessage],
    estimates: &[usize],
    keep_budget: usize,
) -> usize {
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

pub(crate) fn render_transcript(messages: &[LlmMessage]) -> String {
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
