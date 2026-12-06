//! The read direction: what a fetch carries, what it refuses, and what it points.
//!
//! The stub remotes and helpers are in `common`; a case here is about one decision the
//! transfer makes - the paging, the relist after a collection pass, the ref a
//! remote-tracking ref may name.

mod common;

use arche_core::{CommitHash, Hash32, Repository};
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;
use tempfile::TempDir;

use common::*;

/// The maintenance lock is what a collection pass queues on, so it may only cover the local
/// work that has to stay together - never a transfer whose duration the remote decides. A
/// fetch stalled in a read must not stop `gc`.
#[test]
fn a_stalled_fetch_does_not_hold_a_collection_pass_off() {
    let (address, gate, arrived) = stalling_remote_signalling_arrival();
    let temp = TempDir::new().unwrap();
    let url = format!("http://{address}/repo");
    open_with_remote(temp.path(), &url);

    let fetcher = {
        let root = temp.path().to_path_buf();
        thread::spawn(move || {
            let repo = Repository::open(&root).unwrap();
            arche_client::fetch(&repo)
        })
    };
    // The transfer is in the answer the remote holds, not "300 ms in": how long a machine
    // takes to get there is not something this test may guess. With a sleep, a machine
    // that was slower than the sleep let `gc` run before the transfer had asked for
    // anything, so the assertion below held without the property having been exercised
    // once - a false pass, which is harder to notice than a false failure.
    assert_eq!(
        arrived
            .recv_timeout(Duration::from_secs(30))
            .expect("the transfer never reached the answer the remote holds"),
        StalledRead::Arrived,
        "the transfer is not stalled in the read this test is about"
    );
    // A bounded look for the answer the remote must not have written yet: the gate is
    // closed, so a stub that honours it cannot answer, and one that does not says so here -
    // this is the negative half of the case, not the way the test waits for the transfer.
    assert!(
        arrived.recv_timeout(Duration::from_millis(200)).is_err(),
        "the remote answered without waiting: the transfer was not stalled in its read, so \
         the pass below would not have competed for anything"
    );

    let (done, collected) = mpsc::channel();
    let collector = {
        let root = temp.path().to_path_buf();
        thread::spawn(move || {
            let repo = Repository::open(&root).unwrap();
            done.send(repo.gc().unwrap()).unwrap();
        })
    };
    let collected = collected.recv_timeout(Duration::from_secs(2));
    assert!(
        collected.is_ok(),
        "gc waited for a transfer that was still in a network read"
    );
    // The gate is still closed, so the transfer cannot have finished: the pass that
    // returned did so while the transfer was still in the remote's read. That is the
    // property, and it is what a stub that answers without waiting takes away - the
    // transfer is then done before the pass starts, and this assertion is what says the
    // test would have measured nothing.
    assert!(
        !fetcher.is_finished(),
        "the collection pass returned after the transfer it was supposed not to wait for \
         had already finished"
    );
    // Release the transfer either way, so a failure does not leave it stuck.
    let (lock, condvar) = &*gate;
    *lock.lock().unwrap() = true;
    condvar.notify_all();
    fetcher.join().unwrap().unwrap();
    collector.join().unwrap();
}

/// The downloaded records are staged outside the record trees and published
/// under the maintenance lock, so a finished transfer leaves them in the tree
/// and nothing behind in `incoming/`.
#[test]
fn a_fetch_publishes_what_it_staged() {
    let (address, gate) = stalling_remote();
    *gate.0.lock().unwrap() = true;
    let temp = TempDir::new().unwrap();
    let url = format!("http://{address}/repo");
    let repo = open_with_remote(temp.path(), &url);

    arche_client::fetch(&repo).unwrap();

    let relative = served_record();
    let hash = arche_core::Hash32::from_hex(relative.rsplit('/').next().unwrap()).unwrap();
    assert!(
        repo.has_record(arche_core::pack::PackKind::Symbol, hash)
            .unwrap(),
        "the fetched record never reached the record tree"
    );
    let staged = std::fs::read_dir(repo.dir().join("incoming"))
        .map(|entries| entries.count())
        .unwrap_or(0);
    assert_eq!(staged, 0, "the finished transfer left a staging area");
}

/// The names in a listing come from the remote, so one that leaves the record
/// trees is not written: the staging area is inside `.arche`, and `..` would let
/// the other end overwrite a ref, a table or `config` instead of a record. The
/// records the listing does name still arrive.
#[test]
fn a_listing_name_outside_the_record_trees_is_not_written() {
    let address = traversing_remote();
    let temp = TempDir::new().unwrap();
    let url = format!("http://{address}/repo");
    let repo = open_with_remote(temp.path(), &url);
    let head = repo.head_commit().unwrap();

    arche_client::fetch(&repo).unwrap();

    assert_eq!(
        repo.head_commit().unwrap(),
        head,
        "a listing name reached HEAD outside the record trees"
    );
    let relative = served_record();
    let hash = arche_core::Hash32::from_hex(relative.rsplit('/').next().unwrap()).unwrap();
    assert!(
        repo.has_record(arche_core::pack::PackKind::Symbol, hash)
            .unwrap(),
        "the record the listing named was dropped with the name that did not"
    );
}

/// A transfer that is killed cannot discard its own staging area, and nothing
/// else looks inside `incoming/`: the next transfer reclaims it, because its
/// lease has no holder left.
#[test]
fn a_fetch_reclaims_the_staging_area_of_a_killed_transfer() {
    let (address, gate) = stalling_remote();
    *gate.0.lock().unwrap() = true;
    let temp = TempDir::new().unwrap();
    let url = format!("http://{address}/repo");
    let repo = open_with_remote(temp.path(), &url);

    let incoming = repo.dir().join("incoming");
    let abandoned = incoming.join("fetch-1-1");
    std::fs::create_dir_all(abandoned.join("objects/ab/cd")).unwrap();
    std::fs::write(
        abandoned.join("objects/ab/cd").join("ab".repeat(32)),
        b"DSO2x",
    )
    .unwrap();
    std::fs::write(incoming.join("fetch-1-1.lock"), b"").unwrap();

    arche_client::fetch(&repo).unwrap();

    assert!(
        !abandoned.exists(),
        "the transfer left the area of a killed transfer in place"
    );
    assert!(
        !incoming.join("fetch-1-1.lock").exists(),
        "the transfer left the lease of a killed transfer in place"
    );
}

/// Reclaiming off an area that is still being written would lose the records its
/// transfer has already downloaded: the lease of a running transfer keeps them.
#[test]
fn a_fetch_leaves_a_staging_area_that_still_has_an_owner() {
    let (address, gate) = stalling_remote();
    *gate.0.lock().unwrap() = true;
    let temp = TempDir::new().unwrap();
    let url = format!("http://{address}/repo");
    let repo = open_with_remote(temp.path(), &url);

    let incoming = repo.dir().join("incoming");
    let running = incoming.join("fetch-2-2");
    std::fs::create_dir_all(running.join("symbols/ab/cd")).unwrap();
    let staged = running.join("symbols/ab/cd").join("ab".repeat(32));
    std::fs::write(&staged, b"staged").unwrap();
    let lease = arche_core::util::lock_file(&incoming.join("fetch-2-2.lock")).unwrap();

    arche_client::fetch(&repo).unwrap();

    assert!(
        staged.exists(),
        "the transfer removed the staging area of a transfer that is still running"
    );
    drop(lease);
}

/// A branch name in a listing becomes `refs/remotes/origin/{name}`, a path under
/// `.arche`: one holding `..` would overwrite `HEAD` instead of a remote-tracking
/// ref. The transfer refuses it before anything is written.
#[test]
fn a_listed_branch_name_outside_the_refs_tree_is_refused() {
    let address = ref_traversing_remote();
    let temp = TempDir::new().unwrap();
    let url = format!("http://{address}/repo");
    let repo = open_with_remote(temp.path(), &url);
    let head = repo.head_commit().unwrap();

    let error = arche_client::fetch(&repo).expect_err("a branch name that leaves the refs tree");

    assert!(
        format!("{error:#}").contains("invalid branch name"),
        "{error:#}"
    );
    assert_eq!(
        repo.head_commit().unwrap(),
        head,
        "a listed branch name wrote HEAD"
    );
    assert!(
        !repo.dir().join("refs/remotes/origin/HEAD").exists(),
        "a listed branch name wrote outside refs/remotes/origin"
    );
}

/// The lease of a killed transfer can outlive its area - the area is removed
/// before the lease goes - so a sweep that only looked at areas would leave the
/// lease in place for the life of the repository.
#[test]
fn a_fetch_reclaims_a_lease_whose_area_is_already_gone() {
    let (address, gate) = stalling_remote();
    *gate.0.lock().unwrap() = true;
    let temp = TempDir::new().unwrap();
    let url = format!("http://{address}/repo");
    let repo = open_with_remote(temp.path(), &url);

    let incoming = repo.dir().join("incoming");
    let orphan = incoming.join("fetch-3-3.lock");
    std::fs::create_dir_all(&incoming).unwrap();
    std::fs::write(&orphan, b"").unwrap();

    arche_client::fetch(&repo).unwrap();

    assert!(
        !orphan.exists(),
        "the transfer left the lease of a killed transfer in place"
    );
}

/// `pull` fetches one branch, while the ref listing it uses names every branch of
/// the remote. Pointing all of them leaves `refs/remotes/origin/<branch>` at a
/// commit this repository never received: `arche checkout <branch>` creates the
/// local branch from that ref and only then fails to read it, and the branch stays
/// unusable because nothing repairs a ref whose commit is not here.
#[test]
fn a_branch_scoped_fetch_points_only_the_branch_it_carried() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let head = repo.head_commit().unwrap();
    let elsewhere = CommitHash(Hash32::sha256(b"a branch this fetch does not carry"));
    let address = two_branch_remote(&head.to_hex(), &elsewhere.to_hex());
    let url = format!("http://{address}/repo");
    repo.set_remote(&url).unwrap();
    let repo = Repository::open(temp.path()).unwrap();

    arche_client::pull(&repo, false, false).unwrap();

    assert_eq!(
        repo.ref_hash("refs/remotes/origin/main").unwrap(),
        Some(head),
        "the branch this fetch carried was not pointed"
    );
    assert_eq!(
        repo.ref_hash("refs/remotes/origin/other").unwrap(),
        None,
        "a branch whose records were not carried was pointed at its remote tip"
    );
    assert!(
        !repo
            .has_record(arche_core::pack::PackKind::Commit, elsewhere.0)
            .unwrap(),
        "the test served a commit it meant to leave out"
    );
}

/// A pack name in a listing is where records were stored when the listing was
/// made, not a record of its own: `arche-server` repacks after every push, which
/// writes a new pack file and removes the old one. A transfer that treats such a
/// name as a record stops at the 404 and fails as a whole, so `arche clone` or
/// `arche fetch` fails at random on a server with push traffic. Asking for the
/// listing again names the pack that holds those records now.
#[test]
fn a_fetch_follows_a_pack_that_a_repack_replaced() {
    // A pack with one symbol in it, as the remote would have written it.
    let source = TempDir::new().unwrap();
    let origin = Repository::init(source.path()).unwrap();
    let qname = origin.intern("technical/repacked").unwrap();
    origin.repack().unwrap();
    let packs = arche_core::util::list_files(&origin.dir().join("packs")).unwrap();
    assert_eq!(packs.len(), 1, "repack left {packs:?}");
    let pack = std::fs::read(&packs[0]).unwrap();
    let fresh = arche_core::pack::stored_name(&packs[0]).unwrap().to_hex();
    let stale = Hash32::sha256(b"the pack the listing named before the repack").to_hex();

    let address = repacking_remote(stale, fresh, pack);
    let temp = TempDir::new().unwrap();
    let url = format!("http://{address}/repo");
    let repo = open_with_remote(temp.path(), &url);

    arche_client::fetch(&repo).unwrap();

    assert!(
        repo.has_packed_record(arche_core::pack::PackKind::Symbol, qname.0)
            .unwrap(),
        "the record in the pack the repack replaced never arrived"
    );
}

/// Only a 404 says the name itself is gone. A 500, a 403 or a 400 is the server
/// saying the request failed, and following it as a stale pack name would drop the
/// records that pack holds and let the transfer finish as if it had succeeded:
/// `arche pull` would report success with `refs/remotes/origin/<branch>` still at
/// its old commit, and `arche clone` would report "remote has no branches" instead
/// of the error the server actually answered.
#[test]
fn a_fetch_does_not_read_a_server_error_as_a_repacked_pack() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let head = repo.head_commit().unwrap();
    let address = failing_remote(head.to_hex());
    let url = format!("http://{address}/repo");
    repo.set_remote(&url).unwrap();
    let repo = Repository::open(temp.path()).unwrap();

    let error = arche_client::fetch(&repo).expect_err("a failed record read was taken as success");

    assert!(
        format!("{error:#}").contains("HTTP 500"),
        "the transfer hid the server's answer: {error:#}"
    );
}

/// A body the remote declares is bounded before it becomes an allocation, the
/// same way the server bounds what a client declares: the fetch fails with the
/// limit instead of waiting for a size the remote chose, and the staging area is
/// reclaimed because the failure is an error, not an aborted process.
#[test]
fn a_declared_body_beyond_the_limit_is_refused_before_it_is_allocated() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let address = oversized_record_remote(64 * 1024 * 1024 * 1024);
    let url = format!("http://{address}/repo");
    repo.set_remote(&url).unwrap();
    let repo = Repository::open(temp.path()).unwrap();

    let error = arche_client::fetch(&repo).expect_err("an unbounded body was accepted");

    assert!(
        format!("{error:#}").contains("more than"),
        "the transfer trusted the declared length: {error:#}"
    );
    let staged = std::fs::read_dir(repo.dir().join("incoming"))
        .map(|entries| entries.count())
        .unwrap_or(0);
    assert_eq!(staged, 0, "the refused transfer left a staging area");
}

/// A collection pass removes the records no ref and no table reaches, and it runs
/// while a transfer is in flight: a name one listing gave can be gone by the time
/// it is asked for, loose or inside a pack. That is not a failed transfer - what a
/// pass collects is by definition not needed to point a ref - so the listing is
/// taken again, and what it no longer names is simply not asked for.
#[test]
fn a_fetch_carries_on_after_a_record_a_collection_pass_removed() {
    let gone = symbol_record_path("collected-between-the-listing-and-the-request");
    let kept_text = "kept-by-the-collection";
    let kept = symbol_record_path(kept_text);
    let (address, _) = collecting_remote(vec![gone], kept, kept_text.as_bytes().to_vec(), false);
    let temp = TempDir::new().unwrap();
    let url = format!("http://{address}/repo");
    let repo = open_with_remote(temp.path(), &url);

    arche_client::fetch(&repo).unwrap();

    assert!(
        repo.has_record(
            arche_core::pack::PackKind::Symbol,
            arche_core::SymbolHash::of(kept_text).0
        )
        .unwrap(),
        "the record the fresh listing still named never arrived"
    );
}

/// A collection pass removes a set of records at once - the commits of a rejected
/// push, the objects of their snapshots, the qnames only they named - and every one
/// of them was in the listing taken before it. One fresh listing answers for all of
/// them, so a pass costs a transfer one re-listing however many records went away: a
/// transfer may not fail because a pass removed more records than the re-listing
/// budget, and it may not take one listing per lost name either.
#[test]
fn one_fresh_listing_answers_for_a_batch_a_collection_pass_removed() {
    let collected: Vec<String> = (0..8)
        .map(|index| symbol_record_path(&format!("collected-in-a-batch-{index}")))
        .collect();
    let kept_text = "kept-through-the-batch";
    let kept = symbol_record_path(kept_text);
    let (address, listings) =
        collecting_remote(collected, kept, kept_text.as_bytes().to_vec(), false);
    let temp = TempDir::new().unwrap();
    let url = format!("http://{address}/repo");
    let repo = open_with_remote(temp.path(), &url);

    arche_client::fetch(&repo).unwrap();

    assert!(
        repo.has_record(
            arche_core::pack::PackKind::Symbol,
            arche_core::SymbolHash::of(kept_text).0
        )
        .unwrap(),
        "the record the fresh listing still named never arrived"
    );
    assert_eq!(
        *listings.lock().unwrap(),
        2,
        "the transfer took one listing per record a pass removed"
    );
}

/// A remote that keeps naming a record it does not have is one this transfer
/// cannot satisfy: nothing a collection pass takes is named by the listing taken
/// after it, so a name that survives that listing is a broken listing. Asking
/// again would never end, and dropping it would end the transfer as if it had
/// carried everything it was given.
#[test]
fn a_fetch_refuses_a_name_its_fresh_listing_still_carries() {
    let gone = symbol_record_path("named-but-never-served");
    let kept_text = "served-alongside-it";
    let kept = symbol_record_path(kept_text);
    let (address, _) = collecting_remote(vec![gone], kept, kept_text.as_bytes().to_vec(), true);
    let temp = TempDir::new().unwrap();
    let url = format!("http://{address}/repo");
    let repo = open_with_remote(temp.path(), &url);

    let error = arche_client::fetch(&repo).expect_err("a listing named a record it did not have");

    assert!(
        format!("{error:#}").contains("fresh listing still names it"),
        "the transfer hid why it could not carry the record: {error:#}"
    );
}

/// A pass can remove an object of a branch's snapshot while a transfer is reading
/// it, after the commit record of that branch has already been carried: the commit
/// record is then here without the objects its snapshot names. `has_record(Commit)`
/// cannot tell that apart from a commit this repository can serve, and pointing
/// `refs/remotes/origin/<branch>` at it would name a commit nothing can check out,
/// show or diff. Nothing that is left of the branch says it, either: what a pass takes
/// is what no ref reaches any more, so the branch that lost the record is one the
/// remote has moved away from or deleted, and the ref listing read at the end of the
/// walk is what says so. The ref is therefore not pointed at the half-carried commit -
/// and the branch taken again on its own finds it gone, so what is left is no ref at
/// all.
#[test]
fn a_fetch_does_not_point_a_ref_at_a_commit_a_pass_left_half_carried() {
    let origin_dir = TempDir::new().unwrap();
    let origin = Repository::init(origin_dir.path()).unwrap();
    origin.create_technical_system("main").unwrap();
    origin.add_all().unwrap();
    let head = origin.commit_index("first", false).unwrap();
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    // An object of the snapshot the fetching repository does not have on its own,
    // so the one the pass takes is a record of this branch and not something an
    // initialized repository already holds.
    let dropped = origin
        .read_commit(head)
        .unwrap()
        .objects
        .iter()
        .map(|(_, object)| *object)
        .find(|object| {
            !repo
                .has_record(arche_core::pack::PackKind::Object, object.0)
                .unwrap()
        })
        .expect("the origin's snapshot names an object the fetching repository lacks");
    let (address, _) = collecting_a_record_of(&origin, head, object_record_path(dropped.0), true);
    let url = format!("http://{address}/repo");
    repo.set_remote(&url).unwrap();
    let repo = Repository::open(temp.path()).unwrap();

    arche_client::fetch(&repo).unwrap();

    assert!(
        repo.has_record(arche_core::pack::PackKind::Commit, head.0)
            .unwrap(),
        "the transfer did not carry the commit record of the branch"
    );
    assert_eq!(
        repo.ref_hash("refs/remotes/origin/main").unwrap(),
        None,
        "the remote-tracking ref names a commit whose snapshot was collected"
    );
}

/// A listing name is the other end's text: one line may not be longer than the
/// client accepts, or a peer that never ends a name decides how much this process
/// holds.
#[test]
fn a_listing_name_longer_than_the_limit_is_refused() {
    let temp = TempDir::new().unwrap();
    let huge = format!("objects/{}", "a".repeat(8 * 1024));
    let (address, _) = listing_remote(
        String::new(),
        None,
        ("404 Not Found", Vec::new()),
        format!("{huge}\n").into_bytes(),
    );
    let url = format!("http://{address}/repo");
    let repo = open_with_remote(temp.path(), &url);

    let error = arche_client::fetch(&repo).expect_err("an unbounded listing line was accepted");

    assert!(
        format!("{error:#}").contains("longer than"),
        "the transfer trusted the length of a listing line: {error:#}"
    );
}

/// A pack file's name is the name of the record set it holds, so "a file with that
/// name exists" only means "these records are here" if the name describes what is
/// inside. A pack left under a name its records do not earn - what a version that
/// appended without renaming produced - is not evidence: the transfer carries the
/// pack the listing names, and its records become readable.
#[test]
fn a_fetch_does_not_trust_a_pack_name_its_records_do_not_earn() {
    let source = TempDir::new().unwrap();
    let origin = Repository::init(source.path()).unwrap();
    origin.create_technical_system("stale-name").unwrap();
    origin.add_all().unwrap();
    origin.commit_index("main", false).unwrap();
    origin.repack().unwrap();
    let packs = arche_core::util::list_files(&origin.dir().join("packs")).unwrap();
    assert_eq!(packs.len(), 1, "repack left {packs:?}");
    let pack = std::fs::read(&packs[0]).unwrap();
    let name = arche_core::pack::stored_name(&packs[0]).unwrap().to_hex();
    let carried = arche_core::pack::decode(&pack).unwrap();
    assert!(
        carried
            .iter()
            .any(|record| record.kind == arche_core::pack::PackKind::Symbol),
        "the pack carries no symbol to check for"
    );
    let address = single_pack_remote(name.clone(), pack);

    let temp = TempDir::new().unwrap();
    let url = format!("http://{address}/repo");
    let repo = open_with_remote(temp.path(), &url);
    // A pack stored under that name that holds other records: the name says
    // nothing about what is under it, so a file with the listed name is not
    // evidence that the listing's records are here.
    let other = TempDir::new().unwrap();
    let other_repo = Repository::init(other.path()).unwrap();
    other_repo
        .create_technical_system("something-else")
        .unwrap();
    other_repo.add_all().unwrap();
    other_repo.commit_index("main", false).unwrap();
    other_repo.repack().unwrap();
    let other_packs = arche_core::util::list_files(&other_repo.dir().join("packs")).unwrap();
    assert_ne!(
        arche_core::pack::stored_name(&other_packs[0])
            .unwrap()
            .to_hex(),
        name,
        "the test built the same record set twice"
    );
    let local = repo.dir().join("packs").join(format!("{name}.pack"));
    std::fs::create_dir_all(local.parent().unwrap()).unwrap();
    std::fs::copy(&other_packs[0], &local).unwrap();
    assert_eq!(
        arche_core::pack::stored_name(&local).unwrap().to_hex(),
        arche_core::pack::stored_name(&other_packs[0])
            .unwrap()
            .to_hex(),
        "the local pack under the listed name does not hold the other records"
    );

    arche_client::fetch(&repo).unwrap();

    for record in carried
        .iter()
        .filter(|record| record.kind == arche_core::pack::PackKind::Symbol)
    {
        assert!(
            repo.has_packed_record(record.kind, record.hash).unwrap(),
            "the fetch skipped the pack the listing named because a file had its name"
        );
    }
}

/// What a transfer has to answer is "do I have these records", and a record's name
/// says that for the record: a second fetch of records that are already here
/// carries nothing at all. A repository that committed anything holds more than the
/// remote does, so a listing that named the pack holding those records - whose name
/// is the whole set it holds - could never answer that question, and every fetch
/// would carry the remote's whole pack again.
#[test]
fn a_second_fetch_of_the_same_records_carries_nothing() {
    let temp = TempDir::new().unwrap();
    let (address, asked) = counting_remote(
        format!("{}\n", served_record()),
        SERVED_TEXT.as_bytes().to_vec(),
    );
    let url = format!("http://{address}/repo");
    let repo = open_with_remote(temp.path(), &url);

    arche_client::fetch(&repo).unwrap();
    let carried = asked.load(Ordering::SeqCst);
    assert_eq!(carried, 1, "the first fetch did not carry the record");
    let hash = Hash32::from_hex(served_record().rsplit('/').next().unwrap()).unwrap();
    assert!(
        repo.has_packed_record(arche_core::pack::PackKind::Symbol, hash)
            .unwrap(),
        "the record the remote served is not here"
    );

    arche_client::fetch(&repo).unwrap();

    assert_eq!(
        asked.load(Ordering::SeqCst),
        carried,
        "a fetch carried records that are already here"
    );
}

/// A `503` is the server saying it is busy with normal work, not that the transfer failed:
/// every connection slot in use, the process's body budget full, or the push-session table
/// full is a state that ends by itself, and the server says so on each of them. The client's
/// answer is the one the server asks for - send the request again - so a fetch that runs into
/// a busy server still finishes.
#[test]
fn a_fetch_that_runs_into_a_busy_server_is_tried_again() {
    let (address, requests) = busy_remote(2);
    let temp = TempDir::new().unwrap();
    let url = format!("http://{address}/repo");
    let repo = open_with_remote(temp.path(), &url);

    arche_client::fetch(&repo).unwrap();

    assert!(
        requests.load(Ordering::SeqCst) > 2,
        "the transfer did not send the requests the server answered as busy again"
    );
    let relative = served_record();
    let hash = arche_core::Hash32::from_hex(relative.rsplit('/').next().unwrap()).unwrap();
    assert!(
        repo.has_record(arche_core::pack::PackKind::Symbol, hash)
            .unwrap(),
        "the request that was answered as busy left the record behind"
    );
}

/// A server that stays busy is not a server that broke: after the retries are used up the
/// error says which it was - the busy answer, its text, and the fact that the command is one
/// to run again - instead of a status the caller can only read as a failure.
#[test]
fn a_server_that_stays_busy_says_so() {
    let (address, _) = busy_remote(usize::MAX / 2);
    let temp = TempDir::new().unwrap();
    let url = format!("http://{address}/repo");
    let repo = open_with_remote(temp.path(), &url);

    let error = arche_client::fetch(&repo)
        .expect_err("a server that stayed busy was reported as a success");
    let message = format!("{error:#}");
    assert!(
        message.contains("busy"),
        "the error did not say the server was busy: {message}"
    );
    assert!(
        message.contains("too many connections"),
        "the error dropped the server's own answer: {message}"
    );
    assert!(
        message.contains("run the command again"),
        "the error did not say the command is one to run again: {message}"
    );
}
