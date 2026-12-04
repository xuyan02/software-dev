//! Requirement-function types.
//!
//! Storage stays numeric (`u8`); the command line and UI expose names. The rule that
//! reads and prints one is [`crate::levels::Levels`], shared with the other tables.

use crate::levels::Levels;

pub const FUNCTION_TYPES: &[(&str, &str, u8)] = &[
    ("operation", "操作", 1),
    ("action", "动作", 2),
    ("display", "展示", 3),
    ("notification", "通知", 4),
];

/// This table as the shared level rule: the accepted range is the table's, not `1..=4`.
pub(crate) const FUNCTION_TYPE: Levels = Levels(FUNCTION_TYPES);

/// Parse a function type name or the legacy number, which is accepted only while this
/// table holds it.
pub fn parse_function_type(text: &str) -> Option<u8> {
    FUNCTION_TYPE.parse(text)
}

pub fn function_type_slug(value: u8) -> Option<&'static str> {
    FUNCTION_TYPE.slug(value)
}

pub fn function_type_label(value: u8) -> Option<&'static str> {
    FUNCTION_TYPE.label(value)
}

/// Human-readable text, for example `操作（operation）`.
pub fn function_type_display(value: u8) -> String {
    FUNCTION_TYPE.display(value)
}
