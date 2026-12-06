//! `clone`: the branches it carries, and the claim it holds while it does.

mod common;

use arche_core::{CommitHash, Hash32, Repository};
use std::collections::BTreeMap;
use std::sync::{Arc, Barrier};
use std::thread;
use tempfile::TempDir;

use common::*;

/// A clone asks until the branch it is to be built around is here, and the branches the
/// transfer left were dropped at that point: they then had no
/// `refs/remotes/origin/<branch>`, were not in `remote_branches`, and got no local branch,
/// so `arche checkout <branch>` said "branch <branch> does not exist" about a branch the
/// remote has - and a clone, unlike a fetch, is over: nothing corrects it afterwards.
///
/// Every branch the first transfer left is taken again on its own (its listing, not the
/// whole repository's) before the local branches are written, so the repository is built
/// around the remote's refs and not around a subset of them.
#[test]
fn a_clone_carries_every_branch_the_first_transfer_left() {
    let origin_dir = TempDir::new().unwrap();
    let origin = Repository::init(origin_dir.path()).unwrap();
    origin.create_technical_system("on-main").unwrap();
    origin.add_all().unwrap();
    let main = origin.commit_index("on main", false).unwrap();
    origin.branch_create("other").unwrap();
    origin.checkout("other", false).unwrap();
    origin.create_technical_system("on-other").unwrap();
    origin.add_all().unwrap();
    let other = origin.commit_index("on other", false).unwrap();
    // The commit `other` is pushed to while the clone reads.
    origin.create_technical_system("pushed-later").unwrap();
    origin.add_all().unwrap();
    let moved = origin.commit_index("pushed later", false).unwrap();

    let mut listing = origin.branch_names("main").unwrap();
    listing.extend(origin.branch_names("other").unwrap());
    listing.sort();
    listing.dedup();
    let mut served = BTreeMap::new();
    for relative in &listing {
        if let Some(bytes) = origin.record_bytes(relative).unwrap() {
            served.insert(relative.clone(), bytes);
        }
    }
    let scoped = BTreeMap::from([("other".to_owned(), origin.branch_names("other").unwrap())]);
    let (address, first_pages) = moving_remote(
        vec![("main".to_owned(), main), ("other".to_owned(), other)],
        vec![("main".to_owned(), main), ("other".to_owned(), moved)],
        listing,
        scoped,
        served,
    );
    let temp = TempDir::new().unwrap();
    let url = format!("http://{address}/repo");
    let dir = temp.path().join("clone");

    let repo = arche_client::clone_from(&url, &dir, Some("main")).unwrap();

    assert_eq!(
        *first_pages.lock().unwrap(),
        vec![None, Some("other".to_owned())],
        "the branch the transfer left was not taken again on its own"
    );
    assert_eq!(
        repo.ref_hash("refs/remotes/origin/other").unwrap(),
        Some(moved),
        "a branch the first transfer left got no remote-tracking ref"
    );
    assert_eq!(
        repo.ref_hash("refs/heads/other").unwrap(),
        Some(moved),
        "a branch the first transfer left got no local branch"
    );
    assert_eq!(repo.head_commit().unwrap(), main);
}

/// The local-path transport carries every branch the remote repository has, as the others
/// do after a transfer that carried every name: the copy brings every record tree, so a
/// branch the remote has is one this clone can name. A branch left out here is one
/// `arche checkout <branch>` says does not exist (it starts from
/// `refs/remotes/origin/<branch>`), and one an agent's preparation reads as "the remote has
/// no such branch" - and answers by creating it on the current commit, which the remote
/// then refuses as a non-fast-forward.
#[test]
fn a_local_clone_carries_every_branch_the_remote_has() {
    let origin_dir = TempDir::new().unwrap();
    let origin = Repository::init(origin_dir.path()).unwrap();
    origin.create_technical_system("on-main").unwrap();
    origin.add_all().unwrap();
    let main = origin.commit_index("on main", false).unwrap();
    origin.branch_create("other").unwrap();
    origin.checkout("other", false).unwrap();
    origin.create_technical_system("on-other").unwrap();
    origin.add_all().unwrap();
    let other = origin.commit_index("on other", false).unwrap();
    let remote = origin_dir.path().to_str().unwrap().to_owned();
    let temp = TempDir::new().unwrap();
    let dir = temp.path().join("clone");

    let repo = arche_client::clone_from(&remote, &dir, Some("main")).unwrap();

    assert_eq!(
        repo.ref_hash("refs/remotes/origin/other").unwrap(),
        Some(other),
        "a branch of the remote repository got no remote-tracking ref"
    );
    assert_eq!(
        repo.ref_hash("refs/heads/other").unwrap(),
        Some(other),
        "a branch of the remote repository got no local branch"
    );
    assert_eq!(
        repo.ref_hash("refs/remotes/origin/main").unwrap(),
        Some(main)
    );
    assert_eq!(repo.head_commit().unwrap(), main);
    // And it can be checked out, which is the answer the ref is there for.
    repo.checkout("other", false).unwrap();
    assert_eq!(repo.head_commit().unwrap(), other);
}

/// The same window, for a clone: the branches are read once, after the transfers, and a
/// clone is over at that point - there is no later `arche fetch` to correct a branch that
/// was never pointed, so `arche checkout <branch>` says "branch <branch> does not exist"
/// about a branch the remote has.
#[test]
fn a_clone_carries_a_branch_the_remote_created_while_another_was_repaired() {
    let origin_dir = TempDir::new().unwrap();
    let remote = growing_remote(origin_dir.path());
    let temp = TempDir::new().unwrap();
    let url = format!("http://{}/repo", remote.address);
    let dir = temp.path().join("clone");

    let repo = arche_client::clone_from(&url, &dir, Some("main")).unwrap();

    assert_eq!(
        repo.ref_hash("refs/remotes/origin/fresh").unwrap(),
        Some(remote.fresh),
        "a branch the remote created while another was repaired got no remote-tracking ref"
    );
    assert_eq!(
        repo.ref_hash("refs/heads/fresh").unwrap(),
        Some(remote.fresh),
        "a branch the remote created while another was repaired got no local branch"
    );
    assert_eq!(repo.head_commit().unwrap(), remote.main);
}

/// A clone that fails leaves nothing behind: every error it returns asks for the same
/// clone again, in the directory it was given, and `Repository::init` refuses a root that
/// already has `.arche`. A repository left by a failed clone therefore turns every rerun
/// into `.arche already exists`, and one that is opened again looks like a clone that
/// finished - the user has to find and remove the directory.
///
/// The failure used here is the one a `--branch` typo gets, and it comes after the
/// repository has been made: the stub names two branches, the clone asks for a third.
#[test]
fn a_clone_that_fails_leaves_no_repository_a_rerun_cannot_get_past() {
    let origin_dir = TempDir::new().unwrap();
    let origin = Repository::init(origin_dir.path()).unwrap();
    let main = origin.head_commit().unwrap();
    let elsewhere = CommitHash(Hash32::sha256(b"a branch this clone does not ask for"));
    let address = two_branch_remote(&main.to_hex(), &elsewhere.to_hex());
    let url = format!("http://{address}/repo");
    let temp = TempDir::new().unwrap();
    let dir = temp.path().join("clone");

    let error = arche_client::clone_from(&url, &dir, Some("typo")).unwrap_err();
    assert!(
        format!("{error:#}").contains("remote branch typo not found"),
        "the clone failed for another reason: {error:#}"
    );
    assert!(
        !dir.join(".arche").exists(),
        "a failed clone left the repository it made behind"
    );
    // The rerun the error asks for: the same directory, and the same answer.
    let again = arche_client::clone_from(&url, &dir, Some("typo")).unwrap_err();
    assert!(
        format!("{again:#}").contains("remote branch typo not found"),
        "the rerun stopped at what the failed clone left behind: {again:#}"
    );
}

/// A clone holds its own lease on the `.arche` it fills for the whole clone
/// (`CloneLease`), so a rerun reads the directory a killed clone left as that clone's
/// leftover and builds the clone again - not as a repository to be answered
/// `already exists` about.
///
/// The directory here is what a kill in the middle of the transfer leaves: the
/// repository the clone's build published (bootstrap commit, head ref, both tables),
/// no remote-tracking refs at all, and the clone's lease free - an operating-system
/// lock the kernel released with the process. A rerun that read it as a clone that
/// finished would hand back a repository with none of the remote's branches, and the
/// only command that fills it - another `arche clone` - is answered `already exists`.
#[test]
fn a_clone_takes_back_the_leftover_of_a_clone_that_was_killed() {
    let origin_dir = TempDir::new().unwrap();
    let origin = Repository::init(origin_dir.path()).unwrap();
    origin.create_technical_system("on-main").unwrap();
    origin.add_all().unwrap();
    let main = origin.commit_index("on main", false).unwrap();
    let remote = origin_dir.path().to_str().unwrap().to_owned();
    let temp = TempDir::new().unwrap();
    let dir = temp.path().join("clone");

    let killed = Repository::init(&dir).unwrap();
    assert_ne!(
        killed.head_commit().unwrap(),
        main,
        "the test's leftover already holds the remote's branch tip"
    );
    // The lease a killed clone leaves: the file is there, nobody holds the lock.
    std::fs::write(dir.join(".arche/clone.lock"), b"").unwrap();

    let repo = arche_client::clone_from(&remote, &dir, None).unwrap();
    assert_eq!(repo.head_commit().unwrap(), main);
    assert_eq!(
        repo.ref_hash("refs/remotes/origin/main").unwrap(),
        Some(main),
        "the clone that took its leftover back did not point the remote-tracking ref"
    );

    // A clone that finished took its lease down, so a lease file that outlived the clone
    // (a removal that failed) says `finished` - the directory is not a leftover either: the
    // repository stays as the clone left it.
    std::fs::write(dir.join(".arche/clone.lock"), b"finished").unwrap();
    let again = arche_client::clone_from(&remote, &dir, None).unwrap_err();
    assert!(
        format!("{again:#}").contains("already exists"),
        "a finished clone was taken apart by a rerun: {again:#}"
    );
    assert_eq!(Repository::open(&dir).unwrap().head_commit().unwrap(), main);
    // The lease answers for a clone, so opening the repository takes the marker down: a
    // directory a command is working in is not the unfinished work of the clone that made
    // it, and the next clone has to answer `already exists` about it instead of taking it
    // back.
    assert!(
        !dir.join(".arche/clone.lock").exists(),
        "the marker of a finished clone outlived the command that opened the repository"
    );
    let after = arche_client::clone_from(&remote, &dir, None).unwrap_err();
    assert!(
        format!("{after:#}").contains("already exists"),
        "a rerun took the repository apart after the marker was taken down: {after:#}"
    );
    assert_eq!(Repository::open(&dir).unwrap().head_commit().unwrap(), main);
}

/// The same, for a clone from a local repository: the branch is read from the other
/// repository before the directory is made, so a branch it does not have costs nothing
/// to undo.
#[test]
fn a_local_clone_of_a_branch_that_does_not_exist_leaves_nothing_behind() {
    let origin_dir = TempDir::new().unwrap();
    let origin = Repository::init(origin_dir.path()).unwrap();
    origin.create_technical_system("on-main").unwrap();
    origin.add_all().unwrap();
    origin.commit_index("on main", false).unwrap();
    let remote = origin_dir.path().to_str().unwrap().to_owned();
    let temp = TempDir::new().unwrap();
    let dir = temp.path().join("clone");

    let error = arche_client::clone_from(&remote, &dir, Some("typo")).unwrap_err();
    assert!(
        format!("{error:#}").contains("refs/heads/typo"),
        "the clone failed for another reason: {error:#}"
    );
    assert!(
        !dir.join(".arche").exists(),
        "a failed clone left the repository it made behind"
    );
    let again = arche_client::clone_from(&remote, &dir, Some("typo")).unwrap_err();
    assert!(
        format!("{again:#}").contains("refs/heads/typo"),
        "the rerun stopped at what the failed clone left behind: {again:#}"
    );
}

/// Two clones told to make the same directory at the same time: the one that loses the
/// claim on `.arche` says so, and the repository the other one is building is still there
/// when both are done.
///
/// What a clone removes when it fails is the directory its own atomic `create_dir` made
/// (`Repository::init_claiming`), not a `.arche` that was missing when the clone looked:
/// a look is an answer the other clone invalidates by making the repository in between,
/// and a cleanup that acted on it removed a directory another process was writing into -
/// the other clone then finished against a directory that no longer existed, and its
/// error pointed at a directory the first one had just deleted. The barrier puts both
/// clones into that window together, `ROUNDS` times.
#[test]
fn two_clones_of_one_directory_do_not_take_each_others_repository_away() {
    const ROUNDS: usize = 16;
    let origin_dir = TempDir::new().unwrap();
    let origin = Repository::init(origin_dir.path()).unwrap();
    origin.create_technical_system("on-main").unwrap();
    origin.add_all().unwrap();
    let main = origin.commit_index("on main", false).unwrap();
    let remote = origin_dir.path().to_str().unwrap().to_owned();

    for round in 0..ROUNDS {
        let temp = TempDir::new().unwrap();
        let dir = temp.path().join("clone");
        let barrier = Arc::new(Barrier::new(2));
        let handle = |barrier: Arc<Barrier>, dir: &std::path::Path| {
            let remote = remote.clone();
            let dir = dir.to_path_buf();
            thread::spawn(move || {
                barrier.wait();
                arche_client::clone_from(&remote, &dir, None)
            })
        };
        let handles = [handle(Arc::clone(&barrier), &dir), handle(barrier, &dir)];
        let outcomes: Vec<String> = handles
            .into_iter()
            .map(|handle| match handle.join().unwrap() {
                Ok(repo) => format!("cloned into {}", repo.root().display()),
                Err(error) => format!("{error:#}"),
            })
            .collect();
        let clones = outcomes
            .iter()
            .filter(|outcome| outcome.starts_with("cloned"))
            .count();
        assert_eq!(
            clones, 1,
            "round {round}: one of two clones into one directory has to make it: {outcomes:?}"
        );
        let error = outcomes
            .iter()
            .find(|outcome| !outcome.starts_with("cloned"))
            .unwrap();
        assert!(
            error.contains("already exists"),
            "round {round}: the clone that lost the directory failed for another reason: {error}"
        );
        // The winner's repository, with everything a clone promises, including the
        // branch tip - a `.arche` removed and re-created under it would not have this.
        let kept = Repository::open(&dir).unwrap();
        assert_eq!(
            kept.ref_hash("refs/heads/main").unwrap(),
            Some(main),
            "round {round}: the clone that made the directory left it without the remote's \
             branch: {outcomes:?}"
        );
        assert_eq!(kept.head_commit().unwrap(), main, "round {round}");
    }
}

/// The transfer a clone starts from is taken by `clone_from` itself, not by
/// `fetch_branches`, so nothing else puts the command's name on the failure of that
/// transfer: a listing that keeps losing the names it gave ended a clone with a message
/// naming neither `clone` nor the branch, which reads as a `fetch` that nobody asked for
/// (`pull` and `clone` are the callers `carry` is shared by). The name is on the first
/// transfer for the same reason it is on `fetch`'s and `transfer_carrying`'s.
#[test]
fn a_clone_names_the_records_a_fresh_listing_keeps_losing() {
    let tip = CommitHash(Hash32::sha256(b"a tip this clone never reads"));
    let (address, listings) = vanishing_remote(format!("main\t{}\n", tip.to_hex()));
    let url = format!("http://{address}/repo");
    let temp = TempDir::new().unwrap();
    let dir = temp.path().join("clone");

    let error = arche_client::clone_from(&url, &dir, Some("main"))
        .expect_err("a remote that keeps losing the names it listed");

    let message = format!("{error:#}");
    assert!(
        message.contains("clone:"),
        "the failure does not name the command that asked: {message}"
    );
    assert!(
        !message.contains("fetch:"),
        "a clone failure is reported as a fetch one: {message}"
    );
    assert!(
        message.contains(&address.to_string()),
        "the failure does not name the remote: {message}"
    );
    assert!(
        message.contains("symbols/"),
        "the failure does not name a record that is gone: {message}"
    );
    assert!(
        message.contains("taken again 4 times"),
        "the failure does not say how often the listing was taken again: {message}"
    );
    // One listing, and the [`MAX_RELISTS`] the message names taken again.
    assert_eq!(
        listings.load(std::sync::atomic::Ordering::SeqCst),
        5,
        "the transfer did not take the listing again as often as the message says"
    );
}
