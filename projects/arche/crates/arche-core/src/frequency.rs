//! Requirement-story frequency levels.
//!
//! Storage stays numeric (`u8`); the command line and UI expose names.

pub const FREQUENCY_LEVELS: &[(&str, &str, u8)] = &[
    ("always", "总是", 1),
    ("often", "经常", 2),
    ("sometimes", "偶尔", 3),
    ("rarely", "很少", 4),
];

/// Parse a frequency name (`always`, `经常`, ...). Numeric values are accepted
/// only for backward compatibility and are not part of the documented interface.
pub fn parse_frequency(text: &str) -> Option<u8> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    for (slug, label, value) in FREQUENCY_LEVELS {
        if text.eq_ignore_ascii_case(slug) || text == *label {
            return Some(*value);
        }
    }
    text.parse::<u8>()
        .ok()
        .filter(|value| (1..=4).contains(value))
}

pub fn frequency_slug(value: u8) -> Option<&'static str> {
    FREQUENCY_LEVELS
        .iter()
        .find(|(_, _, level)| *level == value)
        .map(|(slug, _, _)| *slug)
}

pub fn frequency_label(value: u8) -> Option<&'static str> {
    FREQUENCY_LEVELS
        .iter()
        .find(|(_, _, level)| *level == value)
        .map(|(_, label, _)| *label)
}

/// Human-readable text, for example `经常（often）`.
pub fn frequency_display(value: u8) -> String {
    match (frequency_label(value), frequency_slug(value)) {
        (Some(label), Some(slug)) => format!("{label}（{slug}）"),
        _ if value == 0 => "未标定".to_string(),
        _ => value.to_string(),
    }
}
