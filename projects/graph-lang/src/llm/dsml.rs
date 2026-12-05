//! Parses tool calls that some providers return as DSML markup inside the
//! assistant *content* instead of the structured `tool_calls` field.
//!
//! This is a format of its own, not part of the OpenAI wire format: the
//! request and the response shape are unchanged, only the place the calls are
//! written is different. It therefore lives next to, not inside, the
//! chat-completions adapter (`openai.rs`): a provider that starts emitting
//! this markup is a change here, and a change to the wire format is a change
//! there.
//!
//! The markup is not well-formed XML (the delimiters are not escaped and the
//! closing tag is matched by "contains the name"), so the parser is a scanner
//! rather than a deserializer, and it never panics on truncated input: only
//! the delimiters the scanner recognised are cut out, and the text before the
//! first one is returned as the remaining content.

use super::message::LlmToolCall;
use serde_json::Value;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

/// Upper bound on the calls one reply may carry.
///
/// A reply that mentions the markup in prose can otherwise produce a call per
/// occurrence of `invoke`, and the node would execute all of them.
const MAX_CALLS: usize = 64;

/// The tool calls written in `content`, plus the text that precedes them.
///
/// `None` when the content carries no `invoke` markup at all, so the caller
/// keeps treating the content as prose.
pub(crate) fn parse_tool_calls(content: &str) -> Option<(Vec<LlmToolCall>, String)> {
    if !content.contains("DSML") || !content.contains("invoke") {
        return None;
    }
    let marker = content.find("DSML")?;
    let start = content[..marker].rfind('<').unwrap_or(marker);
    let mut hasher = DefaultHasher::new();
    content.hash(&mut hasher);
    let seed = hasher.finish();
    let mut calls = Vec::new();
    let mut search_from = start;
    while let Some(relative) = content[search_from..].find("invoke") {
        let at = search_from + relative;
        let tag = &content[at..];
        let Some(name) = tag_attribute(tag, "name") else {
            search_from = at + "invoke".len();
            continue;
        };
        let Some(open_end) = tag.find('>') else {
            break;
        };
        let body_start = at + open_end + 1;
        let body_end = closing_tag(&content[body_start..], "invoke")
            .map(|offset| body_start + offset)
            .unwrap_or(content.len());
        let arguments = parameters(&content[body_start..body_end]);
        let index = calls.len();
        calls.push(LlmToolCall {
            id: format!("call_dsml_{seed:x}_{index}"),
            name,
            arguments,
            argument_error: None,
        });
        // `body_end` falls back to `content.len()` when the closing tag is
        // missing (a reply truncated by `max_tokens`, or prose that merely
        // mentions the markup), so this must stay inside the string: the loop
        // slices `content[search_from..]` and an index past the end panics.
        search_from = body_end.saturating_add(1).min(content.len());
        if calls.len() >= MAX_CALLS {
            break;
        }
    }
    if calls.is_empty() {
        None
    } else {
        Some((calls, content[..start].trim().to_owned()))
    }
}

fn tag_attribute(tag: &str, name: &str) -> Option<String> {
    let end = tag.find('>')?;
    let head = &tag[..end];
    let needle = format!("{name}=\"");
    let start = head.find(&needle)? + needle.len();
    let rest = &head[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_owned())
}

fn closing_tag(input: &str, name: &str) -> Option<usize> {
    let mut from = 0;
    while let Some(relative) = input[from..].find("</") {
        let at = from + relative;
        let head: String = input[at..].chars().take(80).collect();
        if head.contains(name) {
            return Some(at);
        }
        from = at + 2;
    }
    None
}

fn parameters(body: &str) -> Value {
    let mut map = serde_json::Map::new();
    let mut from = 0;
    while let Some(relative) = body[from..].find("parameter") {
        let at = from + relative;
        let tag = &body[at..];
        let Some(name) = tag_attribute(tag, "name") else {
            from = at + "parameter".len();
            continue;
        };
        let Some(open_end) = tag.find('>') else {
            break;
        };
        let value_start = at + open_end + 1;
        let value_end = closing_tag(&body[value_start..], "parameter")
            .map(|offset| value_start + offset)
            .unwrap_or(body.len());
        let raw = &body[value_start..value_end];
        let is_string = tag_attribute(tag, "string").as_deref() == Some("true");
        let value = if is_string {
            Value::String(raw.to_owned())
        } else {
            serde_json::from_str(raw.trim()).unwrap_or_else(|_| Value::String(raw.to_owned()))
        };
        map.insert(name, value);
        from = value_end.saturating_add(1).min(body.len());
    }
    Value::Object(map)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The markup DeepSeek emits, with its unescaped delimiters.
    fn dsml(invoke: &str) -> String {
        format!("<｜｜DSML｜｜ {invoke}><｜｜DSML｜｜ calls></｜｜DSML｜｜ calls>")
    }

    #[test]
    fn reads_a_string_parameter() {
        let content = dsml(
            "<｜｜DSML｜｜ invoke name=\"shell\">\n\
             <｜｜DSML｜｜ parameter name=\"command\" string=\"true\">ls -la</｜｜DSML｜｜ parameter>\n\
             </｜｜DSML｜｜ invoke>",
        );
        let (calls, rest) = parse_tool_calls(&content).expect("the markup carries a call");
        assert!(rest.is_empty());
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "shell");
        assert_eq!(calls[0].arguments["command"], "ls -la");
        assert!(calls[0].argument_error.is_none());
    }

    #[test]
    fn reads_a_json_parameter() {
        let content = dsml(
            "<｜｜DSML｜｜ invoke name=\"echo\">\
             <｜｜DSML｜｜ parameter name=\"text\">{\"n\": 2}</｜｜DSML｜｜ parameter>\
             </｜｜DSML｜｜ invoke>",
        );
        let (calls, _) = parse_tool_calls(&content).expect("the markup carries a call");
        assert_eq!(calls[0].arguments["text"], json!({"n": 2}));
    }

    #[test]
    fn keeps_the_prose_before_the_markup() {
        let content = format!(
            "let me look.\n{}",
            dsml(
                "<｜｜DSML｜｜ invoke name=\"shell\">\
             <｜｜DSML｜｜ parameter name=\"command\" string=\"true\">ls</｜｜DSML｜｜ parameter>\
             </｜｜DSML｜｜ invoke>",
            )
        );
        let (_, rest) = parse_tool_calls(&content).expect("the markup carries a call");
        assert_eq!(rest, "let me look.");
    }

    #[test]
    fn plain_prose_is_not_a_call() {
        assert!(parse_tool_calls("no markup here").is_none());
        assert!(parse_tool_calls("prose that mentions invoke without a name").is_none());
    }

    #[test]
    fn an_unclosed_call_does_not_panic() {
        // A reply truncated by `max_tokens` keeps the opening tag only, with no
        // closing tag after it.
        let content = "<｜｜DSML｜｜ invoke name=\"shell\">\
             <｜｜DSML｜｜ parameter name=\"command\" string=\"true\">ls";
        let (calls, _) = parse_tool_calls(content).expect("the partial call is still a call");
        assert_eq!(calls[0].arguments["command"], "ls");
    }
}
