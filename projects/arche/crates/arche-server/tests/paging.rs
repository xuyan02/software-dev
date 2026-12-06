//! Listings that answer with a cursor, and the ref listing that must not fail on a stale entry.

mod common;

use common::*;

use arche_core::Repository;
use tempfile::TempDir;

/// A listing names every record the repository can serve, so it is not answered
/// in one body whose size belongs to the repository: a request with a cursor is
/// answered with the names after it and a marker that says whether the listing
/// goes on. Without the cursor - the request a client that does not page sends -
/// the whole listing comes back, as before.
#[test]
fn a_listing_answered_with_a_cursor_names_what_comes_after_it() {
    let root = TempDir::new().unwrap();
    let repo = Repository::init(root.path().join("project")).unwrap();
    repo.create_technical_system("app").unwrap();
    repo.add_all().unwrap();
    repo.commit_index("init", true).unwrap();
    drop(repo);
    let address = serve(&root);

    let (status, whole) = request_with_body(address, "GET", "/project/files", b"");
    assert_eq!(status, 200);
    let whole = String::from_utf8(whole).unwrap();
    let names = whole.lines().map(str::to_owned).collect::<Vec<_>>();
    assert!(
        names.len() > 2,
        "the listing named too little to page: {names:?}"
    );
    assert!(
        !whole.contains("MORE ") && !whole.contains("END"),
        "a request without a cursor was answered as a page: {whole:?}"
    );

    // The first page: every name, and a marker that it is the last of them.
    let (status, body) = request_with_body(address, "GET", "/project/files?after=", b"");
    assert_eq!(status, 200);
    let body = String::from_utf8(body).unwrap();
    assert_eq!(
        body,
        format!("{whole}END\n"),
        "the first page was not the listing itself"
    );

    // A page after the first name carries the rest of the names and no more.
    let first = &names[0];
    let (status, body) = request_with_body(
        address,
        "GET",
        &format!("/project/files?after={first}"),
        b"",
    );
    assert_eq!(status, 200);
    let body = String::from_utf8(body).unwrap();
    let paged = body
        .lines()
        .take_while(|line| *line != "END")
        .collect::<Vec<_>>();
    assert_eq!(paged, names[1..], "a page did not carry the names after it");
    assert!(body.ends_with("END\n"), "{body:?}");

    // Past the last name there is nothing left to name.
    let last = names.last().unwrap();
    let (status, body) =
        request_with_body(address, "GET", &format!("/project/files?after={last}"), b"");
    assert_eq!(status, 200);
    assert_eq!(String::from_utf8(body).unwrap(), "END\n");
}

/// The ref listing is what a fetch starts from, and a branch another client
/// deletes while the listing is made must not fail it: the answer is the branches
/// that are there, and the transfer goes on.
/// A symlink is how this test makes an entry whose target is already gone, and
/// `std::os::unix::fs::symlink` is Unix's: the test is Unix-only, as the same construction in
/// `tests/names.rs` is.
#[cfg(unix)]
#[test]
fn a_ref_listing_does_not_fail_on_a_branch_that_is_gone() {
    let root = TempDir::new().unwrap();
    let repo = Repository::init(root.path().join("project")).unwrap();
    repo.create_technical_system("app").unwrap();
    repo.add_all().unwrap();
    let head = repo.commit_index("init", true).unwrap();
    // An entry whose file is already gone: the ref another process deleted after
    // the directory was read.
    let vanished = repo.dir().join("refs/heads/vanished");
    std::os::unix::fs::symlink("removed", &vanished).unwrap();
    assert!(
        std::fs::symlink_metadata(&vanished).is_ok() && !vanished.exists(),
        "the entry the listing has to skip was not made: it is not a ref whose file is gone"
    );
    let address = serve(&root);

    let (status, body) = request_with_body(address, "GET", "/project/refs", b"");
    assert_eq!(status, 200);
    assert_eq!(
        String::from_utf8(body).unwrap(),
        format!("main\t{}\n", head.to_hex()),
        "a ref that is gone failed the listing"
    );
}
