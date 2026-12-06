//! Text helpers the forms share.

/// Each line trimmed and empty lines dropped, as owned strings.
///
/// Named for the difference from `str::lines`, which keeps empty lines and returns borrowed
/// slices.
pub(crate) fn trimmed_nonempty_lines(value: &str) -> Vec<String> {
    value
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

/// `value` trimmed, or `None` when it is empty after trimming.
///
/// This is the `Option` variant for "field not set"; `parse::default_if_empty` is the variant
/// that substitutes a default string and does not trim.
pub(crate) fn optional_text(value: &str) -> Option<String> {
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_string())
}
