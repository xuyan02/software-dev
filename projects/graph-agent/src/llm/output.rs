//! Reading a model reply: the JSON a node returns, and the repairs it may need.
//!
//! The provider repairs the arguments of one tool call with the same rules (`escape_control_characters`),
//! so this module is the single owner of "how a model's JSON is read".

use crate::NodeError;
use serde_json::Value;

pub(crate) fn parse_node_output(content: &str) -> Result<Value, NodeError> {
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

pub(crate) fn last_json_value(text: &str) -> Option<Value> {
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

pub(crate) fn strip_json_fence(text: &str) -> &str {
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
