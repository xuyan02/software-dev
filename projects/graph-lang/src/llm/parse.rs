use serde_json::{Value, json};

pub fn parse_json_content(content: &str) -> Result<Value, String> {
    let trimmed = content.trim();

    if trimmed.is_empty() {
        return Err("model returned an empty response".to_owned());
    }

    let unfenced = strip_fence(trimmed);

    if let Ok(value) = serde_json::from_str::<Value>(unfenced) {
        return Ok(value);
    }

    if let Some(value) = first_json_value(unfenced) {
        return Ok(value);
    }

    Err(format!(
        "model response is not valid JSON: {}",
        truncate(unfenced, 500)
    ))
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
