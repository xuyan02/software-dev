//! Requirement-user priority levels.
//!
//! Storage stays numeric; the command line and UI expose names. The rule that reads
//! and prints one is [`crate::levels::Levels`], shared with the other tables.

use crate::levels::Levels;

pub const PRIORITY_LEVELS: &[(&str, &str, u8)] = &[
    ("core", "核心用户", 1),
    ("primary", "主要用户", 2),
    ("secondary", "次要用户", 3),
    ("peripheral", "边缘用户", 4),
];

/// This table as the shared level rule: the accepted range is the table's, not `1..=4`.
pub(crate) const PRIORITY: Levels = Levels(PRIORITY_LEVELS);

/// Parse a priority name (`core`, `核心用户`, ...). Numeric values are accepted
/// only for backward compatibility and are not part of the documented interface.
pub fn parse_priority(text: &str) -> Option<u8> {
    PRIORITY.parse(text)
}

pub fn priority_slug(value: u8) -> Option<&'static str> {
    PRIORITY.slug(value)
}

pub fn priority_label(value: u8) -> Option<&'static str> {
    PRIORITY.label(value)
}

/// Human-readable text, for example `核心用户（core）`.
pub fn priority_display(value: u8) -> String {
    PRIORITY.display(value)
}
