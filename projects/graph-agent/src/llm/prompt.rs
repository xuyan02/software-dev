//! Assembling one request's system prompt and the tool errors a node reports.
//!
//! `join_system` and `append_skills` decide what the model is told; the node adapter only
//! supplies the pieces. Kept out of the adapter so the composition can be read and tested on
//! its own.

use crate::message::LlmMessage;
use crate::{Context, NodeError, SkillRegistry};
use std::collections::HashSet;

pub(crate) fn tool_error_json(tool: &str, code: u32, message: &str) -> String {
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
pub(crate) fn rebuild_messages(messages: &mut Vec<LlmMessage>, system: &str, ctx: &Context) {
    messages.clear();
    if !system.is_empty() {
        messages.push(LlmMessage::system(system.to_owned()));
    }
    messages.extend(ctx.history().messages().iter().cloned());
}

pub(crate) fn join_system(shared: String, node: String) -> String {
    match (shared.is_empty(), node.is_empty()) {
        (true, true) => String::new(),
        (true, false) => node,
        (false, true) => shared,
        (false, false) => format!("{shared}\n\n{node}"),
    }
}

pub(crate) fn append_skills(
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
