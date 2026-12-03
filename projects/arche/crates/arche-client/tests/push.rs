//! The write direction: what a push sends, and what it does with the remote's answer.

mod common;

use std::collections::BTreeSet;

use arche_core::Repository;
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

/// The write half of the same accounting: a push carries records into the remote through
/// `Repository::adopt_record` (and `Repository::publish_packs_of` for packs), and those writes
/// record the change. The remote's listing therefore never answers with the record set it had
/// before the push - a listing computed for the version it read is only kept as the answer for
/// that version, and the push moves it.
#[test]
fn a_local_push_is_seen_by_the_listing_computed_before_it() {
    let origin_dir = TempDir::new().unwrap();
    let origin = Repository::init(origin_dir.path()).unwrap();
    origin.create_technical_system("first").unwrap();
    origin.add_all().unwrap();
    origin.commit_index("first", false).unwrap();

    let remote_dir = TempDir::new().unwrap();
    Repository::init(remote_dir.path()).unwrap();
    let remote_path = remote_dir.path().to_str().unwrap().to_owned();
    origin.set_remote(&remote_path).unwrap();
    let origin = Repository::open(origin_dir.path()).unwrap();
    // The remote was initialised on its own, so its bootstrap commit is the one this
    // repository has only when the clock did not tick between the two `init`s - and then
    // the first push is not a fast-forward. What this test is about is the listing, not
    // the rule, so the first push forces the branch onto the history it carries.
    arche_client::push(&origin, true).unwrap();

    let remote = Repository::open(&remote_path).unwrap();
    let before: BTreeSet<String> = remote
        .all_record_listing()
        .unwrap()
        .iter()
        .map(str::to_owned)
        .collect();
    assert!(
        !before.is_empty(),
        "the push carried nothing into the remote"
    );

    origin.create_technical_system("second").unwrap();
    origin.add_all().unwrap();
    let second = origin.commit_index("second", false).unwrap();
    arche_client::push(&origin, false).unwrap();

    let after: BTreeSet<String> = Repository::open(&remote_path)
        .unwrap()
        .all_record_listing()
        .unwrap()
        .iter()
        .map(str::to_owned)
        .collect();
    let commit = arche_core::listing::relative_record("commits", second.0);
    assert!(
        after.contains(&commit),
        "the listing computed before the push is still the answer for the remote"
    );
    assert!(
        before.is_subset(&after),
        "the push dropped a name the remote holds"
    );
}

/// A push that runs into a busy server is sent again, bundle and all: the `503` is written
/// before the server reads the request - no free connection slot, the body budget full, a
/// full session table - so nothing of the push was done, and the bundle has to still be
/// there to send. A client that only re-sent the request line would push an empty bundle
/// the second time, which is why this is a body and not just a status.
#[test]
fn a_push_to_a_busy_server_is_sent_again() {
    let (address, requests) = busy_remote(2);
    let temp = TempDir::new().unwrap();
    let url = format!("http://{address}/repo");
    let repo = open_with_remote(temp.path(), &url);
    repo.create_technical_system("app").unwrap();
    repo.add_all().unwrap();
    repo.commit_index("init", false).unwrap();

    arche_client::push(&repo, false).unwrap();

    // Two `503`s, the push that was taken, and the comments that follow it.
    assert_eq!(
        requests.load(std::sync::atomic::Ordering::SeqCst),
        4,
        "the push was not sent again with its bundle"
    );
}
