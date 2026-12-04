//! Requirement-story frequency levels.
//!
//! Storage stays numeric (`u8`); the command line and UI expose names. The rule that
//! reads and prints one is [`crate::levels::Levels`], shared with the other tables.

use crate::levels::Levels;

pub const FREQUENCY_LEVELS: &[(&str, &str, u8)] = &[
    ("always", "总是", 1),
    ("often", "经常", 2),
    ("sometimes", "偶尔", 3),
    ("rarely", "很少", 4),
];

/// This table as the shared level rule: the accepted range is the table's, not `1..=4`.
pub(crate) const FREQUENCY: Levels = Levels(FREQUENCY_LEVELS);

/// Parse a frequency name (`always`, `经常`, ...). Numeric values are accepted
/// only for backward compatibility and are not part of the documented interface.
pub fn parse_frequency(text: &str) -> Option<u8> {
    FREQUENCY.parse(text)
}

pub fn frequency_slug(value: u8) -> Option<&'static str> {
    FREQUENCY.slug(value)
}

pub fn frequency_label(value: u8) -> Option<&'static str> {
    FREQUENCY.label(value)
}

/// Human-readable text, for example `经常（often）`.
pub fn frequency_display(value: u8) -> String {
    FREQUENCY.display(value)
}
