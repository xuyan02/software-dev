//! What a level table is: a numbered set of names.
//!
//! Requirement users, stories and functions each store a level as a `u8` and expose
//! names on the command line and in the UI. The three tables differ only in their
//! entries, so the rule that turns a table into "parse a name, name a number, show
//! one" lives here once: [`Levels::parse`] accepts a name from the table and a number
//! only when the table holds that level, so the numeric compatibility path cannot
//! disagree with the names of the same table (a fifth level is parsed and printed, a
//! removed one is refused) instead of being spelled `1..=4` three times.

/// A level table: `(slug, label, value)` entries, one per level.
#[derive(Clone, Copy)]
pub(crate) struct Levels(pub(crate) &'static [(&'static str, &'static str, u8)]);

impl Levels {
    /// Whether `value` is one of this table's levels.
    fn holds(self, value: u8) -> bool {
        self.0.iter().any(|(_, _, level)| *level == value)
    }

    /// Parse a level name (`always`, `经常`, ...). A number is accepted only for
    /// backward compatibility and only while this table holds it, so a level that is
    /// added to the table is reachable by number and one that is removed is not.
    pub(crate) fn parse(self, text: &str) -> Option<u8> {
        let text = text.trim();
        if text.is_empty() {
            return None;
        }
        for (slug, label, value) in self.0 {
            if text.eq_ignore_ascii_case(slug) || text == *label {
                return Some(*value);
            }
        }
        text.parse::<u8>().ok().filter(|value| self.holds(*value))
    }

    /// The name of a level, for example `often`.
    pub(crate) fn slug(self, value: u8) -> Option<&'static str> {
        self.0
            .iter()
            .find(|(_, _, level)| *level == value)
            .map(|(slug, _, _)| *slug)
    }

    /// The label of a level, for example `经常`.
    pub(crate) fn label(self, value: u8) -> Option<&'static str> {
        self.0
            .iter()
            .find(|(_, _, level)| *level == value)
            .map(|(_, label, _)| *label)
    }

    /// Human-readable text, for example `经常（often）`.
    ///
    /// `0` is the state of a requirement object whose level was never set, so it reads
    /// as unset rather than as the number it is stored as; any other value outside the
    /// table is printed as the number it is.
    pub(crate) fn display(self, value: u8) -> String {
        match (self.label(value), self.slug(value)) {
            (Some(label), Some(slug)) => format!("{label}（{slug}）"),
            _ if value == 0 => "未标定".to_string(),
            _ => value.to_string(),
        }
    }
}
