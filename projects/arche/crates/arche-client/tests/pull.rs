//! `pull` and `pull --discard`: what they decide on top of a fetch.

mod common;

use arche_core::{CommitHash, Hash32, Repository};
use std::collections::BTreeMap;
use std::sync::atomic::Ordering;
use tempfile::TempDir;

use common::*;

/// A branch this repository cannot serve is a branch whose listing names a record
/// that is not here, and a pull answers from that listing: it walks the names the
/// remote gives for the branch and asks for the ones it cannot find. A record an
/// ancestor lost is therefore carried again - while a judgement taken before the
/// listing (the tips are equal, or the tip's snapshot alone) answered "nothing to
/// carry" on every later pull, so the gap never healed.
#[test]
fn a_pull_carries_a_record_an_ancestor_of_the_branch_lost() {
    let origin_dir = TempDir::new().unwrap();
    let origin = Repository::init(origin_dir.path()).unwrap();
    origin.create_technical_system("first").unwrap();
    origin.add_all().unwrap();
    origin.commit_index("first", false).unwrap();
    let (qname, dropped) = origin.create_technical_system("dropped").unwrap();
    origin.add_all().unwrap();
    origin
        .commit_index("add the dropped system", false)
        .unwrap();
    // The tip no longer names the object, only the commit before it does: a check
    // that stopped at the tip cannot see what the history lost.
    origin
        .remove_objects(&[origin.resolve(qname).unwrap()], false, false)
        .unwrap();
    origin.add_all().unwrap();
    let head = origin.commit_index("drop the system again", true).unwrap();

    let temp = TempDir::new().unwrap();
    let local = temp.path().join("local");
    // `Repository::dir` is the `.arche` tree itself, and a copy of it is the
    // repository of the directory that holds it.
    let local_arche = local.join(".arche");
    copy_dir(origin.dir(), &local_arche);
    let hex = dropped.0.to_hex();
    let record = object_record_path(dropped.0);
    std::fs::remove_file(local_arche.join(&record)).unwrap();

    // The remote serves every record `origin` lists for the branch, so the one the
    // copy lost is the one the pull has to ask for: `dropped` names a path no
    // listing carries, which leaves the remote with nothing to refuse.
    let (address, _) = collecting_a_record_of(&origin, head, format!("objects/00/00/{hex}"), false);
    let repo = Repository::open(&local).unwrap();
    repo.set_remote(&format!("http://{address}/repo")).unwrap();
    let repo = Repository::open(&local).unwrap();
    assert!(
        !repo
            .has_record(arche_core::pack::PackKind::Object, dropped.0)
            .unwrap(),
        "the record the pull had to carry was never removed from the copy"
    );

    arche_client::pull(&repo, false, false).unwrap();

    assert!(
        repo.has_record(arche_core::pack::PackKind::Object, dropped.0)
            .unwrap(),
        "a pull answered that the branch was complete and never healed the history"
    );
    assert_eq!(
        repo.ref_hash("refs/remotes/origin/main").unwrap(),
        Some(head),
        "the branch the pull carried is not pointed at its tip"
    );
}

/// `pull` asks for one branch, and a branch the remote's ref listing does not name
/// at all - one that was created locally and never pushed - has no records to
/// carry. Asking for its listing turned such a pull into a transfer of the whole
/// repository, with every origin ref written under it.
#[test]
fn a_pull_of_a_branch_the_remote_does_not_have_carries_nothing() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let head = repo.head_commit().unwrap();
    let elsewhere = CommitHash(Hash32::sha256(b"a branch this pull does not touch"));
    let (address, unscoped_asked) = listing_remote(
        format!("other\t{}\n", elsewhere.to_hex()),
        None,
        ("404 Not Found", b"branch not found".to_vec()),
        format!("{}\n", served_record()).into_bytes(),
    );
    let url = format!("http://{address}/repo");
    repo.set_remote(&url).unwrap();
    let repo = Repository::open(temp.path()).unwrap();

    assert_eq!(
        arche_client::pull(&repo, false, false).unwrap(),
        arche_client::PullOutcome::Normal
    );

    assert!(
        !unscoped_asked.load(Ordering::SeqCst),
        "a pull of a branch the remote does not have listed every record"
    );
    assert_eq!(
        repo.ref_hash("refs/remotes/origin/main").unwrap(),
        None,
        "a pull of a branch the remote does not have wrote a remote-tracking ref"
    );
    assert_eq!(repo.head_commit().unwrap(), head);
}

/// "This repository has no such branch" is an answer, not a failed request: the
/// client may not read it as "an older server, ask for everything", which would
/// transfer the whole repository and point every origin ref. A remote that deletes a
/// branch answers its ref listing with the branch for a moment after its records are
/// gone, so the transfer that read the records says the branch was left behind and the
/// branch is taken again: the ref listing read then no longer names it, its ref is
/// dropped, and the pull finds the branch the remote does not have.
#[test]
fn a_branch_the_remote_says_it_does_not_have_is_not_a_full_transfer() {
    let temp = TempDir::new().unwrap();
    let remote_tip = CommitHash(Hash32::sha256(b"a tip this repository does not have"));
    let (address, unscoped_asked) = listing_remote(
        format!("main\t{}\n", remote_tip.to_hex()),
        Some(format!("other\t{}\n", remote_tip.to_hex())),
        ("404 Not Found", b"branch not found".to_vec()),
        format!("{}\n", served_record()).into_bytes(),
    );
    let url = format!("http://{address}/repo");
    let repo = open_with_remote(temp.path(), &url);

    arche_client::pull(&repo, false, false).unwrap();

    assert!(
        !unscoped_asked.load(Ordering::SeqCst),
        "a branch the server answered as absent fell back to the whole repository"
    );
    assert_eq!(
        repo.ref_hash("refs/remotes/origin/main").unwrap(),
        None,
        "a branch the server answered as absent was pointed at its old tip"
    );
}

/// The one failure that does mean "older server" is an unknown request: a server
/// without branch-scoped listing answers the path as unknown, without the body that
/// says the branch is absent, and the transfer still gets its records from the
/// unscoped listing.
///
/// That listing is read for the whole repository and not for the branch, so what it
/// carried is not what the branch's tip names: here the tip is one whose records this
/// stub never served, and the ref is not pointed at it. The pull says which branch it
/// could not read instead of deciding from a ref that names an earlier tip or no commit
/// at all - the records are published either way, which is what a fallback listing is
/// good for.
#[test]
fn an_older_server_without_a_branch_scoped_listing_still_serves_the_records() {
    let temp = TempDir::new().unwrap();
    let remote_tip = CommitHash(Hash32::sha256(b"a tip this repository does not have"));
    let (address, unscoped_asked) = listing_remote(
        format!("main\t{}\n", remote_tip.to_hex()),
        None,
        ("404 Not Found", Vec::new()),
        format!("{}\n", served_record()).into_bytes(),
    );
    let url = format!("http://{address}/repo");
    let repo = open_with_remote(temp.path(), &url);

    let error = arche_client::pull(&repo, false, false)
        .expect_err("a branch whose tip records were never carried was read as a sync");

    assert!(
        format!("{error:#}").contains("did not carry"),
        "the pull did not say why it refused: {error:#}"
    );
    assert!(
        unscoped_asked.load(Ordering::SeqCst),
        "a server without branch-scoped listing was not asked for the records"
    );
    let relative = served_record();
    let hash = Hash32::from_hex(relative.rsplit('/').next().unwrap()).unwrap();
    assert!(
        repo.has_record(arche_core::pack::PackKind::Symbol, hash)
            .unwrap(),
        "the fallback listing's records never arrived"
    );
    assert_eq!(
        repo.ref_hash("refs/remotes/origin/main").unwrap(),
        None,
        "the ref was pointed at a tip whose records the transfer never carried"
    );
}

/// `pull` reads `refs/remotes/origin/<branch>` as the remote's tip and decides "already
/// in sync", fast-forward, rebase or reset from it. A branch that moved under the
/// transfer is one the transfer does not point (`FetchTransfer::stale`), so the ref
/// still names the commit an earlier transfer carried - and that is exactly the value a
/// local head that is in sync used to hold: the pull said "in sync" while the remote was
/// ahead, and `--rebase` rewrote the local work onto a commit the remote was not at any
/// more. The branch is taken again on its own, and the local branch is fast-forwarded to
/// the tip that transfer read.
#[test]
fn a_pull_fast_forwards_to_the_tip_the_transfer_carried() {
    let origin_dir = TempDir::new().unwrap();
    let origin = Repository::init(origin_dir.path()).unwrap();
    origin.create_technical_system("on-main").unwrap();
    origin.add_all().unwrap();
    let earlier = origin.commit_index("on main", false).unwrap();
    // The workspace of the pulling client, as the remote is before the push.
    let temp = TempDir::new().unwrap();
    copy_dir(origin_dir.path(), temp.path());
    let repo = Repository::open(temp.path()).unwrap();
    // The push that lands while the transfer reads.
    origin.create_technical_system("pushed-later").unwrap();
    origin.add_all().unwrap();
    let moved = origin.commit_index("pushed later", false).unwrap();

    let listing = origin.branch_names("main").unwrap();
    let mut served = BTreeMap::new();
    for relative in &listing {
        if let Some(bytes) = origin.record_bytes(relative).unwrap() {
            served.insert(relative.clone(), bytes);
        }
    }
    let scoped = BTreeMap::from([("main".to_owned(), listing)]);
    let (address, first_pages) = moving_remote(
        vec![("main".to_owned(), earlier)],
        vec![("main".to_owned(), moved)],
        Vec::new(),
        scoped,
        served,
    );
    let url = format!("http://{address}/repo");
    repo.set_remote(&url).unwrap();
    repo.set_ref("refs/remotes/origin/main", earlier).unwrap();
    let repo = Repository::open(temp.path()).unwrap();
    assert_eq!(
        repo.head_commit().unwrap(),
        earlier,
        "the pull did not start from the tip the ref named"
    );

    assert_eq!(
        arche_client::pull(&repo, false, false).unwrap(),
        arche_client::PullOutcome::Normal
    );

    assert_eq!(
        repo.head_commit().unwrap(),
        moved,
        "the pull read a ref the transfer left where it was and reported the branch as \
         in sync"
    );
    assert_eq!(
        repo.ref_hash("refs/remotes/origin/main").unwrap(),
        Some(moved),
        "the branch the pull read is not the one the transfer carried"
    );
    assert_eq!(
        *first_pages.lock().unwrap(),
        vec![Some("main".to_owned()), Some("main".to_owned())],
        "the pull did not take the branch again on its own"
    );
}

/// `pull --discard` throws the local branch commit, index and worktree away and moves
/// them to what it reads as the remote's tip, and nothing on disk says whether the
/// last transfer wrote that ref or left it where an earlier one put it. A branch that
/// moved under the transfer is one it does not point, so the ref still names the
/// commit the earlier transfer carried: resetting to it drops the local commits and
/// lands on a commit the remote is not at any more, silently. The transfer is taken
/// again for the branch while that is worth something, and then the command refuses
/// and moves nothing.
///
/// The transfer is also the branch's own: a discard reads one ref and moves one
/// branch, so the pages it reads are the ones that branch's history names, and a
/// collection pass on another branch - which leaves `complete` false for the whole
/// listing of every record - cannot make it refuse a reset it could carry out.
#[test]
fn pull_discard_does_not_reset_to_a_tip_the_transfer_did_not_carry() {
    let origin_dir = TempDir::new().unwrap();
    let origin = Repository::init(origin_dir.path()).unwrap();
    origin.create_technical_system("on-main").unwrap();
    origin.add_all().unwrap();
    let remote_tip = origin.commit_index("on main", false).unwrap();

    // A checkout of the branch as the earlier transfer left it, with work of its own.
    let temp = TempDir::new().unwrap();
    copy_dir(origin_dir.path(), temp.path());
    let repo = Repository::open(temp.path()).unwrap();
    repo.create_technical_system("local-work").unwrap();
    repo.add_all().unwrap();
    let local_head = repo.commit_index("local work", false).unwrap();
    let (address, first_pages) = moving_remote(
        vec![("main".to_owned(), remote_tip)],
        // The remote's branch moves to a commit this transfer is not given.
        vec![(
            "main".to_owned(),
            CommitHash(Hash32::sha256(b"pushed while reading")),
        )],
        // The earlier transfer carried everything the branch had, so nothing is asked
        // for and the only question left is whether the ref may be reset to.
        Vec::new(),
        BTreeMap::new(),
        BTreeMap::new(),
    );
    let url = format!("http://{address}/repo");
    repo.set_remote(&url).unwrap();
    repo.set_ref("refs/remotes/origin/main", remote_tip)
        .unwrap();
    let repo = Repository::open(temp.path()).unwrap();

    let error = arche_client::pull_discard(&repo).expect_err("a tip the transfer did not carry");

    assert!(
        format!("{error:#}").contains("did not carry"),
        "the command did not say why it refused: {error:#}"
    );
    assert_eq!(
        repo.head_commit().unwrap(),
        local_head,
        "the local commit was thrown away for a tip the transfer never carried"
    );
    let pages = first_pages.lock().unwrap().clone();
    assert!(
        pages.iter().all(|page| page.as_deref() == Some("main")),
        "a discard of one branch listed every record of the repository: {pages:?}"
    );
}

/// The same server, for a `pull`: what a fetch completes by walking the listing of every
/// record again was a failure here after one walk, as if the walk had been the branch's
/// own answer and asking again would ask the same question. It is not: the listing is the
/// repository's, and it is taken again for a fresh one - which is exactly what makes the
/// next answer complete. Only one walk was taken, so a branch pushed to while it read was
/// reported as having "moved under every transfer" without a second transfer ever running,
/// while a fetch of the same state succeeded.
///
/// A branch still left after [`MAX_RELISTS`] walks is still an error, and still names the
/// branches (see `a_fetch_names_the_branches_a_server_without_a_branch_scope_keeps_moving`).
#[test]
fn a_pull_completes_the_branch_from_the_whole_listing_a_server_without_a_branch_scope_has() {
    let origin_dir = TempDir::new().unwrap();
    let origin = Repository::init(origin_dir.path()).unwrap();
    origin.create_technical_system("on-main").unwrap();
    origin.add_all().unwrap();
    let before = origin.commit_index("on main", false).unwrap();
    // The workspace of the pulling client, as an earlier transfer left it.
    let temp = TempDir::new().unwrap();
    copy_dir(origin_dir.path(), temp.path());
    // The push that lands while the first walk of the pull reads.
    origin.create_technical_system("pushed-later").unwrap();
    origin.add_all().unwrap();
    let after = origin.commit_index("pushed later", false).unwrap();

    let listing = origin.branch_names("main").unwrap();
    let mut served = BTreeMap::new();
    for relative in &listing {
        if let Some(bytes) = origin.record_bytes(relative).unwrap() {
            served.insert(relative.clone(), bytes);
        }
    }
    let (address, first_pages) = whole_listing_moving_remote(
        vec![
            vec![("main".to_owned(), before)],
            vec![("main".to_owned(), after)],
        ],
        listing,
        served,
    );
    let url = format!("http://{address}/repo");
    let repo = Repository::open(temp.path()).unwrap();
    repo.set_remote(&url).unwrap();
    repo.set_ref("refs/remotes/origin/main", before).unwrap();
    let repo = Repository::open(temp.path()).unwrap();

    assert_eq!(
        arche_client::pull(&repo, false, false).unwrap(),
        arche_client::PullOutcome::Normal
    );

    assert_eq!(
        *first_pages.lock().unwrap(),
        vec![None, None],
        "the pull judged the branch from one walk of the listing of every record, although \
         the server answers every walk with a fresh listing"
    );
    assert_eq!(
        repo.ref_hash("refs/remotes/origin/main").unwrap(),
        Some(after),
        "the ref the pull read is not the tip the second walk carried"
    );
    assert_eq!(
        repo.head_commit().unwrap(),
        after,
        "the pull did not fast-forward to the tip the remote has"
    );
}

/// `pull --onto <branch>` rebases the current branch onto another branch's remote
/// tip. Merging is a fast-forward, so a task branch that fell behind the branch its
/// merge request targets can only merge after the target is an ancestor of it; a
/// plain `pull --rebase` only carries the commits of the branch itself.
#[test]
fn a_pull_onto_brings_another_branch_into_the_current_one() {
    let origin_dir = TempDir::new().unwrap();
    let origin = Repository::init(origin_dir.path()).unwrap();
    origin.create_technical_system("on-main").unwrap();
    origin.add_all().unwrap();
    let first = origin.commit_index("on main", false).unwrap();
    let remote = origin_dir.path().to_str().unwrap().to_owned();
    let temp = TempDir::new().unwrap();
    let dir = temp.path().join("clone");
    let repo = arche_client::clone_from(&remote, &dir, Some("main")).unwrap();

    // A task branch with nothing of its own yet, while the target moves on.
    repo.branch_create("task").unwrap();
    repo.checkout("task", false).unwrap();
    origin.create_technical_system("later").unwrap();
    origin.add_all().unwrap();
    let second = origin.commit_index("later on main", false).unwrap();
    assert_eq!(repo.head_commit().unwrap(), first);

    arche_client::pull_onto(&repo, "main").unwrap();

    assert_eq!(
        repo.head_commit().unwrap(),
        second,
        "the task branch did not reach the target tip, so its merge is still not a fast-forward"
    );
    assert_eq!(repo.ref_hash("refs/heads/task").unwrap(), Some(second));
    assert_eq!(
        repo.ref_hash("refs/remotes/origin/main").unwrap(),
        Some(second)
    );

    // A branch with its own objects and a target that added different objects: the
    // three-way object merge reports the object it cannot merge instead of dropping
    // one side, so the round fails on a named qname rather than silently producing a
    // branch that still cannot be fast-forwarded.
    repo.create_technical_system("on-task").unwrap();
    repo.add_all().unwrap();
    repo.commit_index("on task", false).unwrap();
    origin.create_technical_system("later-still").unwrap();
    origin.add_all().unwrap();
    origin.commit_index("later-still on main", false).unwrap();

    let error = arche_client::pull_onto(&repo, "main").unwrap_err();
    assert!(
        error.to_string().contains("rebase conflicts"),
        "a rebase that cannot merge an object must name it, got: {error}"
    );
}

/// The names a listing gave and the remote does not have are a collection pass on the
/// other end, and one fresh listing answers for a whole batch of them; a remote whose names
/// keep disappearing is what the relist budget ends ([`MAX_RELISTS`]). The answer names the
/// command that asked, the branch, the remote and the records that are missing: it used to
/// say `fetch:` and nothing else, so a `pull` (or a `pull --discard`, or a `clone`) failure
/// was read as a `fetch` one and the lost records - the only thing a caller could act on -
/// were not in it.
#[test]
fn a_pull_names_the_records_a_fresh_listing_keeps_losing() {
    let tip = CommitHash(Hash32::sha256(b"a tip this pull never reads"));
    let (address, listings) = vanishing_remote(format!("main\t{}\n", tip.to_hex()));
    let url = format!("http://{address}/repo");
    let temp = TempDir::new().unwrap();
    let repo = open_with_remote(temp.path(), &url);

    let error = arche_client::pull(&repo, false, false)
        .expect_err("a remote that keeps losing the names it listed");

    let message = format!("{error:#}");
    assert!(
        message.contains("pull:"),
        "the failure does not name the command that asked: {message}"
    );
    assert!(
        !message.contains("fetch:"),
        "a pull failure is reported as a fetch one: {message}"
    );
    assert!(
        message.contains("origin/main"),
        "the failure does not name the branch it is about: {message}"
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
    // One listing, and the [`MAX_RELISTS`] the message names taken again: the count the
    // error reports is the count of takes the transfer made.
    assert_eq!(
        listings.load(Ordering::SeqCst),
        5,
        "the transfer did not take the listing again as often as the message says"
    );
}

/// `pull --rebase --manual` keeps the local tip on a `rebase-backup/<branch>-...` branch
/// before it resets the branch. The name used to be distinguished by the second alone, so
/// two rebases of one workspace in the same second asked for the same ref: `branch_create`
/// refused the second (`pull` failed on the backup, the local work untouched and the user
/// left to guess which branch to delete), or an overwrite would have replaced the only
/// record of the earlier local work with the later one. `agent-runtime` runs
/// `pull --rebase` and `pull --rebase --manual` back to back, so this is the normal case
/// for a workspace that has to rebase twice.
///
/// The name now carries the local tip's short hash, so two different tips never collide;
/// this rebases twice with no pause between them and checks that both backups are there and
/// point at the tip each rebase replaced.
#[test]
fn two_manual_rebases_in_a_row_keep_both_backups() {
    let origin_dir = TempDir::new().unwrap();
    let origin = Repository::init(origin_dir.path()).unwrap();
    origin.create_technical_system("on-main").unwrap();
    origin.add_all().unwrap();
    origin.commit_index("on main", false).unwrap();
    let remote = origin_dir.path().to_str().unwrap().to_owned();
    let temp = TempDir::new().unwrap();
    let repo = arche_client::clone_from(&remote, temp.path().join("clone"), Some("main")).unwrap();

    // The first divergence: local work, and the remote's own commit beside it.
    repo.create_technical_system("local-one").unwrap();
    repo.add_all().unwrap();
    let local_one = repo.commit_index("local one", false).unwrap();
    origin.create_technical_system("remote-one").unwrap();
    origin.add_all().unwrap();
    let remote_one = origin.commit_index("remote one", false).unwrap();
    let first = match arche_client::pull(&repo, true, true).unwrap() {
        arche_client::PullOutcome::ManualRebase { backup, .. } => backup,
        arche_client::PullOutcome::Normal => panic!("a diverged branch was pulled as in sync"),
    };
    assert_eq!(repo.head_commit().unwrap(), remote_one);

    // The second, in the same second: the pull that used to fail on the first backup.
    repo.create_technical_system("local-two").unwrap();
    repo.add_all().unwrap();
    let local_two = repo.commit_index("local two", false).unwrap();
    origin.create_technical_system("remote-two").unwrap();
    origin.add_all().unwrap();
    let remote_two = origin.commit_index("remote two", false).unwrap();
    let second = match arche_client::pull(&repo, true, true).unwrap() {
        arche_client::PullOutcome::ManualRebase { backup, .. } => backup,
        arche_client::PullOutcome::Normal => panic!("a diverged branch was pulled as in sync"),
    };

    assert_ne!(
        first, second,
        "two rebases of different local tips asked for the same backup branch"
    );
    assert_eq!(
        repo.ref_hash(&format!("refs/heads/{first}")).unwrap(),
        Some(local_one),
        "the first rebase's local tip is not on its backup branch"
    );
    assert_eq!(
        repo.ref_hash(&format!("refs/heads/{second}")).unwrap(),
        Some(local_two),
        "the second rebase's local tip is not on its backup branch"
    );
    assert_eq!(repo.head_commit().unwrap(), remote_two);
    let backups: Vec<String> = repo
        .branch_list()
        .unwrap()
        .into_iter()
        .filter(|branch| branch.starts_with("rebase-backup/main-"))
        .collect();
    assert_eq!(
        backups.len(),
        2,
        "the two rebases left {backups:?} instead of two backups"
    );
}
