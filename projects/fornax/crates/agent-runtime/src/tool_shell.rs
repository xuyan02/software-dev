//! Shell quoting helpers.

/// Quote `text` for POSIX `sh`.
///
/// The result is a single-quoted word: everything inside single quotes is
/// literal, and an embedded `'` is closed, escaped and reopened (`'\''`). The
/// output can be spliced into a `sh -c` command as one word.
///
/// This is POSIX `sh`/`bash` syntax only. It is not valid for `csh`/`fish`, and
/// the result must not be embedded in a double-quoted string or JSON literal:
/// there the surrounding quote would end the word.
pub fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}
