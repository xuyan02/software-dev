//! The same machine as the remote: what a fetch does when the records it needs are
//! already on this disk, and what it still refuses to point at.
//!
//! The stub remotes and helpers are in `common`.

mod common;

use arche_core::Repository;
use std::collections::BTreeSet;
use std::fs;
use tempfile::TempDir;

/// A local remote is copied tree by tree, so the refs it names are pointed from the branch
/// set it read - but only at a branch whose commit record is here. A copy that was killed
/// between two trees leaves a branch whose commit record is missing, and pointing
/// `refs/remotes/origin/<branch>` at it made this transport the one that recorded a tip
/// nothing can read: `fetch` succeeded, and `pull` (which rebases onto that ref) or
/// `checkout` (which creates a local branch from it) failed on the commit. Over HTTP and
/// SSH the same branch is judged by `FetchStaging::publish_and_point_at` - complete
/// listing, anchored tip, commit record here - and left stale; the local transport now
/// applies the same rule (`point_at_listing`), so the branch is named instead of recorded.
#[test]
fn a_local_fetch_does_not_point_a_ref_at_a_commit_it_cannot_read() {
    let origin_dir = TempDir::new().unwrap();
    let origin = Repository::init(origin_dir.path()).unwrap();
    origin.create_technical_system("on-main").unwrap();
    origin.add_all().unwrap();
    let main = origin.commit_index("on main", false).unwrap();
    origin.branch_create("broken").unwrap();
    origin.checkout("broken", false).unwrap();
    origin.create_technical_system("on-broken").unwrap();
    origin.add_all().unwrap();
    let broken = origin.commit_index("on broken", false).unwrap();
    origin.checkout("main", false).unwrap();
    // What a `copy_tree` killed between the commits and the objects leaves behind: the
    // branch is still named, and the commit record it names is not there.
    fs::remove_file(
        origin
            .dir()
            .join(arche_core::listing::relative_record("commits", broken.0)),
    )
    .unwrap();

    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    repo.set_remote(origin_dir.path().to_str().unwrap())
        .unwrap();
    let repo = Repository::open(temp.path()).unwrap();

    let error = arche_client::fetch(&repo).unwrap_err();
    assert!(
        format!("{error:#}").contains("origin/broken"),
        "the fetch failed for another reason: {error:#}"
    );
    assert_eq!(
        repo.ref_hash("refs/remotes/origin/broken").unwrap(),
        None,
        "a ref was pointed at a commit this repository cannot read"
    );
    // The branch the remote does carry is pointed: the rule is per branch.
    assert_eq!(
        repo.ref_hash("refs/remotes/origin/main").unwrap(),
        Some(main)
    );
}

/// A same-machine fetch takes the records of the remote the way a fetch over a network takes
/// them. Copying a record tree file by file used to answer "this repository has that name" from
/// the file being there, so a record it stores in a state it cannot serve was skipped - and a
/// fetch over HTTP/SSH of the same data repaired it. Two transports, two answers for the same
/// record, with the broken one silencing the transfer that would have fixed it.
#[test]
fn a_local_fetch_repairs_a_record_this_repository_cannot_serve() {
    let origin_dir = TempDir::new().unwrap();
    let origin = Repository::init(origin_dir.path()).unwrap();
    origin.create_technical_system("on-main").unwrap();
    origin.add_all().unwrap();
    origin.commit_index("on main", false).unwrap();

    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    repo.set_remote(origin_dir.path().to_str().unwrap())
        .unwrap();
    let repo = Repository::open(temp.path()).unwrap();

    // The record a killed writer leaves behind: the name is right, what stands under it is
    // not the text that name hashes to.
    let symbol = arche_core::SymbolHash::of("technical/on-main");
    let relative = arche_core::listing::relative_record("symbols", symbol.0);
    let path = repo.dir().join(&relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, b"not the text its name hashes").unwrap();

    arche_client::fetch(&repo).unwrap();

    assert_eq!(
        repo.resolve(symbol).unwrap(),
        "technical/on-main",
        "the fetch left the record it could not serve in place"
    );
}

/// The other half of the same judgement: bytes whose name does not describe them are refused
/// wherever they come from. A record the remote cannot serve is not carried into this
/// repository - where it would then be served under a name that lies about it - and the fetch
/// fails at the record instead of reporting success over it.
#[test]
fn a_local_fetch_refuses_a_record_whose_content_its_name_does_not_describe() {
    let origin_dir = TempDir::new().unwrap();
    let origin = Repository::init(origin_dir.path()).unwrap();
    origin.create_technical_system("on-main").unwrap();
    origin.add_all().unwrap();
    origin.commit_index("on main", false).unwrap();
    let symbol = arche_core::SymbolHash::of("technical/on-main");
    let relative = arche_core::listing::relative_record("symbols", symbol.0);
    fs::write(
        origin.dir().join(&relative),
        b"not the text its name hashes",
    )
    .unwrap();

    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    repo.set_remote(origin_dir.path().to_str().unwrap())
        .unwrap();
    let repo = Repository::open(temp.path()).unwrap();

    let error = arche_client::fetch(&repo).unwrap_err();
    assert!(
        format!("{error:#}").contains("is not the content its name is the hash of"),
        "the fetch failed for another reason: {error:#}"
    );
    assert!(
        !repo.dir().join(&relative).exists(),
        "the record was stored under a name it does not describe"
    );
}

/// A same-machine fetch is a transfer like any other: what it carries has to make a listing
/// computed before it out of date. It takes each record through the call a network arrival goes
/// through (`Repository::adopt_record`), so the change to the record set is recorded by the
/// write itself - which is what the walk a fetch repeats after a name it read turns out to be
/// gone depends on.
#[test]
fn a_local_fetch_is_seen_by_the_listing_computed_before_it() {
    let origin_dir = TempDir::new().unwrap();
    let origin = Repository::init(origin_dir.path()).unwrap();
    origin.create_technical_system("on-main").unwrap();
    origin.add_all().unwrap();
    origin.commit_index("on main", false).unwrap();

    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    repo.set_remote(origin_dir.path().to_str().unwrap())
        .unwrap();
    let repo = Repository::open(temp.path()).unwrap();
    arche_client::fetch(&repo).unwrap();

    let before: BTreeSet<String> = repo
        .all_record_listing()
        .unwrap()
        .iter()
        .map(str::to_owned)
        .collect();

    // A commit the remote gains after this repository has listed what it had.
    origin.create_technical_system("later").unwrap();
    origin.add_all().unwrap();
    let later = origin.commit_index("later on main", false).unwrap();
    arche_client::fetch(&repo).unwrap();

    let after: BTreeSet<String> = repo
        .all_record_listing()
        .unwrap()
        .iter()
        .map(str::to_owned)
        .collect();
    let commit = arche_core::listing::relative_record("commits", later.0);
    assert!(
        after.contains(&commit),
        "the listing computed before the transfer is still the answer for this repository"
    );
    assert!(
        before.is_subset(&after),
        "the transfer dropped a name the repository holds"
    );
}
