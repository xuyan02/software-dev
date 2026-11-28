//! Requirement-function types.
//!
//! Storage stays numeric (`u8`); the command line and UI expose names.

pub const FUNCTION_TYPES: &[(&str, &str, u8)] = &[
    ("operation", "操作", 1),
    ("action", "动作", 2),
    ("display", "展示", 3),
    ("notification", "通知", 4),
];

/// Parse a function type name or the legacy number (`1..=4`).
pub fn parse_function_type(text: &str) -> Option<u8> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    for (slug, label, value) in FUNCTION_TYPES {
        if text.eq_ignore_ascii_case(slug) || text == *label {
            return Some(*value);
        }
    }
    text.parse::<u8>()
        .ok()
        .filter(|value| (1..=4).contains(value))
}

pub fn function_type_slug(value: u8) -> Option<&'static str> {
    FUNCTION_TYPES
        .iter()
        .find(|(_, _, level)| *level == value)
        .map(|(slug, _, _)| *slug)
}

pub fn function_type_label(value: u8) -> Option<&'static str> {
    FUNCTION_TYPES
        .iter()
        .find(|(_, _, level)| *level == value)
        .map(|(_, label, _)| *label)
}

/// Human-readable text, for example `操作（operation）`.
pub fn function_type_display(value: u8) -> String {
    match (function_type_label(value), function_type_slug(value)) {
        (Some(label), Some(slug)) => format!("{label}（{slug}）"),
        _ if value == 0 => "未标定".to_string(),
        _ => value.to_string(),
    }
}
