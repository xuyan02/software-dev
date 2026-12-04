//! Test fixtures shared by more than one module's tests.
//!
//! Each module keeps its own tests next to the rule they pin; what lives here is only what two
//! modules need at once: a whole stdio session driven over both streams, which the `routes` tests
//! and the `stdio` tests both use.
use std::io::BufReader;
use std::path::Path;

use crate::options::ServerOptions;
use crate::stdio::{StdioIdentity, run_stdio};

/// One stdio session over a script, and the answer it wrote.
pub(crate) fn stdio_session(root: &Path, identity: StdioIdentity, commands: &str) -> String {
    String::from_utf8(stdio_session_bytes(root, identity, commands.as_bytes())).unwrap()
}
/// The same session over a script of bytes, for a command that carries a store rather than text.
pub(crate) fn stdio_session_bytes(
    root: &Path,
    identity: StdioIdentity,
    commands: &[u8],
) -> Vec<u8> {
    let options = ServerOptions::new(root);
    let mut input = BufReader::new(commands);
    let mut output = Vec::new();
    run_stdio(&options, identity, &mut input, &mut output).unwrap();
    output
}
/// The table a `COMMENTS` answer carried, and the length its `OK` line declared.
pub(crate) fn a_comment_store_answer(answer: &[u8]) -> (&[u8], usize) {
    let end = answer
        .iter()
        .position(|byte| *byte == b'\n')
        .expect("the answer has no length line");
    let head = std::str::from_utf8(&answer[..end]).expect("the length line is not text");
    let declared = head
        .strip_prefix("OK ")
        .unwrap_or_else(|| panic!("the answer is not an OK line: {head:?}"))
        .parse::<usize>()
        .expect("the length line is not a number");
    (&answer[end + 1..], declared)
}
