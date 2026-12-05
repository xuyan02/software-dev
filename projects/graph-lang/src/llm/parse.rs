use serde_json::{Value, json};

pub fn parse_json_content(content: &str) -> Result<Value, String> {
    let trimmed = content.trim();

    if trimmed.is_empty() {
        return Err("model returned an empty response".to_owned());
    }

    let unfenced = strip_fence(trimmed);

    let mut detail = match serde_json::from_str::<Value>(unfenced) {
        Ok(value) => return Ok(value),
        Err(error) => describe_json_error(&error, unfenced),
    };

    // Models regularly emit a literal newline or tab inside a string value
    // instead of `\n`/`\t`. The intent is unambiguous, and `serde_json`
    // rejects it, so escape control characters inside strings and try again
    // before giving up on the response.
    let repaired = escape_control_characters(unfenced);
    if repaired != unfenced {
        match serde_json::from_str::<Value>(&repaired) {
            Ok(value) => return Ok(value),
            Err(error) => {
                detail = format!(
                    "{} (after escaping control characters)",
                    describe_json_error(&error, &repaired)
                );
            }
        }
    }

    if let Some(value) = first_json_value(unfenced) {
        return Ok(value);
    }

    if repaired != unfenced
        && let Some(value) = first_json_value(&repaired)
    {
        return Ok(value);
    }

    Err(format!(
        "model response is not valid JSON: {detail}\nResponse: {}",
        truncate(unfenced, 500)
    ))
}

/// Say where the parse failed: serde's line/column plus the offending line,
/// so the model can correct that spot instead of guessing.
fn describe_json_error(error: &serde_json::Error, text: &str) -> String {
    let snippet = text
        .lines()
        .nth(error.line().saturating_sub(1))
        .map(|line| truncate(line.trim(), 160))
        .unwrap_or_default();
    if snippet.is_empty() {
        error.to_string()
    } else {
        format!("{error} near `{snippet}`")
    }
}

/// Escape raw control characters that appear inside JSON string literals.
/// Everything outside strings is left untouched.
fn escape_control_characters(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut in_string = false;
    let mut escaped = false;
    for ch in text.chars() {
        if !in_string {
            if ch == '"' {
                in_string = true;
            }
            output.push(ch);
            continue;
        }
        if escaped {
            output.push(ch);
            escaped = false;
            continue;
        }
        match ch {
            '\\' => {
                escaped = true;
                output.push(ch);
            }
            '"' => {
                in_string = false;
                output.push(ch);
            }
            '\n' => output.push_str("\\n"),
            '\r' => output.push_str("\\r"),
            '\t' => output.push_str("\\t"),
            ch if (ch as u32) < 0x20 => output.push_str(&format!("\\u{:04x}", ch as u32)),
            ch => output.push(ch),
        }
    }
    output
}

fn strip_fence(text: &str) -> &str {
    let text = text.trim();

    if !text.starts_with("```") {
        return text;
    }

    let Some(first_newline) = text.find('\n') else {
        return text;
    };

    let body = text[first_newline + 1..].trim();
    body.strip_suffix("```").unwrap_or(body).trim()
}

fn first_json_value(text: &str) -> Option<Value> {
    let bytes = text.as_bytes();

    for start in 0..bytes.len() {
        if bytes[start] != b'{' && bytes[start] != b'[' {
            continue;
        }

        for end in (start + 1..=bytes.len()).rev() {
            if bytes[end - 1] != b'}' && bytes[end - 1] != b']' {
                continue;
            }

            if let Ok(value) = serde_json::from_str::<Value>(&text[start..end]) {
                return Some(value);
            }
        }
    }

    None
}

pub fn tool_error_json(code: u32, message: &str) -> Value {
    json!({
        "error": {
            "code": code,
            "message": message,
        }
    })
}

fn truncate(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }

    let mut output: String = text.chars().take(limit).collect();
    output.push_str("...");
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_literal_newline_inside_a_string_is_repaired() {
        let content = "{\"message\":\"first line\nsecond line\"}";
        let value = parse_json_content(content).expect("repaired JSON");
        assert_eq!(value["message"], "first line\nsecond line");
    }

    #[test]
    fn a_literal_tab_and_carriage_return_are_repaired() {
        let content = "{\"message\":\"a\tb\r\nc\"}";
        let value = parse_json_content(content).expect("repaired JSON");
        assert_eq!(value["message"], "a\tb\r\nc");
    }

    #[test]
    fn escaped_newlines_are_left_alone() {
        let content = r#"{"message":"first\nsecond"}"#;
        let value = parse_json_content(content).expect("valid JSON");
        assert_eq!(value["message"], "first\nsecond");
    }

    #[test]
    fn a_literal_newline_outside_a_string_is_not_repaired() {
        let content = "{\n  \"message\": \"ok\"\n}";
        let value = parse_json_content(content).expect("valid JSON");
        assert_eq!(value["message"], "ok");
    }
}
