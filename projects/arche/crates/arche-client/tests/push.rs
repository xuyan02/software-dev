//! The write direction: what a push sends, and what it does with the remote's answer.

mod common;

use tempfile::TempDir;

use common::*;

/// The body of a failed answer is the other end's text, and a push reads it within a
/// bound like every other answer of that boundary: reading it to EOF lets the remote -
/// a taken-over `arche serve`, a proxy's error page, a server that echoes the bundle it
/// was given - decide how much this process holds. An allocation failure there aborts,
/// so the user gets a process that died after the ref update was sent instead of the
/// failure the server answered, and a body of a size the process can hold is held for as
/// long as the message lives.
///
/// The answer here is over the limit the client keeps, so the failure is reported from
/// the status and the body is not read into the message.
#[test]
fn a_push_does_not_hold_a_failed_answer_past_the_limit() {
    let temp = TempDir::new().unwrap();
    let address = failing_push_remote(vec![b'x'; 1024 * 1024]);
    let url = format!("http://{address}/repo");
    let repo = open_with_remote(temp.path(), &url);

    let error = arche_client::push(&repo, false).unwrap_err();
    let message = format!("{error:#}");

    assert!(
        message.contains("push: HTTP 500"),
        "the failed push was not reported: {message}"
    );
    assert!(
        !message.contains("xxxx"),
        "the failed answer's body was read into the message: {message}"
    );
}
