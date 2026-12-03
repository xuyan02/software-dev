//! The read direction: what a fetch carries, what it refuses, and what it points.
//!
//! The stub remotes and helpers are in `common`; a case here is about one decision the
//! transfer makes - the paging, the relist after a collection pass, the ref a
//! remote-tracking ref may name.

mod common;

use arche_core::{CommitHash, Hash32, Repository};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;
use tempfile::TempDir;

use common::*;

#[test]
fn a_stalled_fetch_does_not_hold_a_collection_pass_off() {
    let (address, gate) = stalling_remote();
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
    // Let the transfer reach the response the remote is holding.
    thread::sleep(Duration::from_millis(300));

    let (done, collected) = mpsc::channel();
    let collector = {
        let root = temp.path().to_path_buf();
        thread::spawn(move || {
            let repo = Repository::open(&root).unwrap();
            done.send(repo.gc().unwrap()).unwrap();
        })
    };
    let collected = collected.recv_timeout(Duration::from_secs(2));
    // Release the transfer either way, so a failure does not leave it stuck.
    let (lock, condvar) = &*gate;
    *lock.lock().unwrap() = true;
    condvar.notify_all();
    assert!(
        collected.is_ok(),
        "gc waited for a transfer that was still in a network read"
    );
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

/// A listing names every record the remote can serve, so a transfer takes it one
/// page at a time: a page that ends with `MORE <name>` names where the next one
/// starts. A transfer that read the first page and stopped would publish the
/// records it happened to find there and call the rest of the repository absent.
#[test]
fn a_fetch_reads_every_page_of_a_listing() {
    // A symbol record is named after its text, so each page names one text.
    let mut records = [
        "technical/page-one".to_owned(),
        "technical/page-two".to_owned(),
    ]
    .into_iter()
    .map(|text| {
        let hex = arche_core::SymbolHash::of(&text).to_hex();
        (
            format!("symbols/{}/{}/{}", &hex[..2], &hex[2..4], hex),
            text,
        )
    })
    .collect::<Vec<_>>();
    records.sort();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let served = records.clone();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let served = served.clone();
            thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request_line = String::new();
                if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
                    return;
                }
                loop {
                    let mut header = String::new();
                    if reader.read_line(&mut header).unwrap_or(0) == 0 {
                        return;
                    }
                    if header.trim().is_empty() {
                        break;
                    }
                }
                let path = request_line.split_whitespace().nth(1).unwrap_or_default();
                let route = path.split('?').next().unwrap_or_default();
                let query = path.split_once('?').map(|(_, query)| query).unwrap_or("");
                let cursor = query
                    .split('&')
                    .find_map(|pair| pair.strip_prefix("after="))
                    .unwrap_or("");
                let (status, body): (&str, Vec<u8>) = if route.ends_with("/files") {
                    // Two pages: the first names one record and where to go on,
                    // the second names the other and ends the listing.
                    let body = if cursor.is_empty() {
                        format!("{}\nMORE {}\n", served[0].0, served[0].0)
                    } else if cursor == served[0].0 {
                        format!("{}\nEND\n", served[1].0)
                    } else {
                        "END\n".to_owned()
                    };
                    ("200 OK", body.into_bytes())
                } else if let Some((_, text)) = route
                    .split_once("/files/")
                    .and_then(|(_, name)| served.iter().find(|(record, _)| record == name))
                {
                    ("200 OK", text.as_bytes().to_vec())
                } else if route.ends_with("/refs") {
                    ("200 OK", Vec::new())
                } else {
                    ("404 Not Found", Vec::new())
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(&body);
            });
        }
    });

    let temp = TempDir::new().unwrap();
    let url = format!("http://{address}/repo");
    let repo = open_with_remote(temp.path(), &url);
    arche_client::fetch(&repo).unwrap();

    for (_, text) in &records {
        assert!(
            repo.has_record(
                arche_core::pack::PackKind::Symbol,
                arche_core::SymbolHash::of(text).0,
            )
            .unwrap(),
            "the record on a later page of the listing was not carried: {text}"
        );
    }
}

/// The remote says where a page ends, but not whether the listing ever does: a page
/// whose cursor does not move would ask for the same page again, and the fetch would
/// never return - no error, no visible progress, only a growing staging area.
#[test]
fn a_listing_whose_cursor_does_not_move_is_a_failed_fetch() {
    let record = served_record();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let served = record.clone();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let record = served.clone();
            thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request_line = String::new();
                if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
                    return;
                }
                loop {
                    let mut header = String::new();
                    if reader.read_line(&mut header).unwrap_or(0) == 0 {
                        return;
                    }
                    if header.trim().is_empty() {
                        break;
                    }
                }
                let path = request_line.split_whitespace().nth(1).unwrap_or_default();
                let route = path.split('?').next().unwrap_or_default();
                let (status, body): (&str, Vec<u8>) = if route.ends_with("/files") {
                    // The same page every time: it names the record it holds and
                    // then says the listing goes on after that very name.
                    ("200 OK", format!("{record}\nMORE {record}\n").into_bytes())
                } else if let Some((_, text)) = route
                    .split_once("/files/")
                    .filter(|(_, name)| *name == record)
                {
                    ("200 OK", text.as_bytes().to_vec())
                } else if route.ends_with("/refs") {
                    ("200 OK", Vec::new())
                } else {
                    ("404 Not Found", Vec::new())
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(&body);
            });
        }
    });

    let temp = TempDir::new().unwrap();
    let url = format!("http://{address}/repo");
    let repo = open_with_remote(temp.path(), &url);
    let error = arche_client::fetch(&repo).expect_err("a listing that does not move on");
    assert!(
        format!("{error:#}").contains("not past"),
        "the fetch did not say why it stopped: {error:#}"
    );
}

/// A record listing is answered one page at a time, and each page is computed from
/// the remote's refs as they are then. A branch rewritten by `arche push --force`
/// under the walk is listed from its new history from the next page on, and the names
/// the old history had after the place the page ended at appear in no page: they are
/// never asked for, and no answer says they are missing. `complete` counts only the
/// names the transfer received, so it still says "everything this listing gave is
/// here" - and a walk whose basis moved is no listing of that branch at all. The refs
/// the listing is computed from are therefore read again when the walk ends, and no
/// ref whose tip is not the one the pages were computed under is pointed from it.
///
/// What a fetch promises is the ref listing, though, and a ref left at an earlier
/// transfer's value - or never written - is what its callers read as the remote: the
/// branch is then taken again on its own ([`arche_client::fetch`] does that for every
/// branch a transfer left). The pages of that transfer are computed from the tip the
/// branch has now, so the ref names a commit the transfer read to the end of, and the
/// listing of every record is not walked a second time for it.
#[test]
fn a_fetch_takes_the_branch_again_when_it_moved_under_the_walk() {
    // The history the rewrite drops.
    let dropped_dir = TempDir::new().unwrap();
    let dropped = Repository::init(dropped_dir.path()).unwrap();
    dropped
        .create_technical_system("dropped-by-the-rewrite")
        .unwrap();
    dropped.add_all().unwrap();
    dropped
        .commit_index("dropped by the rewrite", false)
        .unwrap();
    // The history the branch is rewritten to.
    let kept_dir = TempDir::new().unwrap();
    let kept = Repository::init(kept_dir.path()).unwrap();
    kept.create_technical_system("kept-by-the-rewrite").unwrap();
    kept.add_all().unwrap();
    let head = kept.commit_index("kept by the rewrite", false).unwrap();

    let (address, first_pages, _) = rewritten_under_the_transfer(&dropped, &kept);
    let temp = TempDir::new().unwrap();
    let url = format!("http://{address}/repo");
    let repo = open_with_remote(temp.path(), &url);

    arche_client::fetch(&repo).unwrap();

    assert_eq!(
        repo.ref_hash("refs/remotes/origin/main").unwrap(),
        Some(head),
        "the branch moved under the walk and was not taken again from the tip it has now"
    );
    // The tip the ref names is one the transfer read to the end of: every object of
    // its snapshot is here, which is what a walk whose pages came from another history
    // cannot promise.
    for (_, object) in repo.read_commit(head).unwrap().objects {
        assert!(
            repo.has_record(arche_core::pack::PackKind::Object, object.0)
                .unwrap(),
            "the ref names a commit whose snapshot was never carried"
        );
    }
    assert_eq!(
        *first_pages.lock().unwrap(),
        2,
        "the listing of every record was walked again because a branch moved, or the \
         branch that moved was not taken again on its own"
    );
}

/// A listing of every record is computed from the record trees and not from the refs,
/// so a branch another client pushes to under the walk takes none of the names the
/// walk was given away: the pages still cover every name the listing had. The
/// transfer used to read such a move as "the listing I am reading is no longer the
/// one I started from" - the listing of the whole repository was taken again, page by
/// page and name by name, and the transfer failed once that had happened `MAX_RELISTS`
/// times. Foundry prepares every task with a `clone` or a `fetch` of a project
/// repository whose tasks push their own branches all the time, so that protection
/// turned the common case into the slow path and into failed tasks.
///
/// A branch that moved is a branch that walk cannot vouch for - the pages that named
/// its records were computed from the tip it no longer has - so no ref is pointed from
/// it. What a fetch promises is the ref listing it read, though: a ref left at the
/// value an earlier transfer wrote tells its caller that the remote is at a commit it
/// is not at, and one that was never written tells it that the remote does not have the
/// branch (`agent-runtime` prepares a Foundry task by testing for that file). The
/// branch is therefore taken again on its own:
///
/// - the listing of every record is read once, although `other` moved;
/// - `main`, whose tip stayed put, is pointed from that walk;
/// - `other` is pointed from a transfer scoped to it, whose pages were computed from
///   the tip it moved to - and not by walking every record name of the remote again.
#[test]
fn a_branch_another_client_moved_under_the_walk_is_taken_again_on_its_own() {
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
    // The commit `other` is pushed to while the transfer reads.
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
    // What a transfer scoped to `other` is listed after the push: the records of the
    // tip it moved to.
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
    let repo = open_with_remote(temp.path(), &url);
    repo.set_ref("refs/remotes/origin/other", other).unwrap();

    arche_client::fetch(&repo).unwrap();

    assert_eq!(
        *first_pages.lock().unwrap(),
        vec![None, Some("other".to_owned())],
        "the listing of every record was taken again because another branch moved, or \
         the branch that moved was not taken again on its own"
    );
    assert_eq!(
        repo.ref_hash("refs/remotes/origin/main").unwrap(),
        Some(main),
        "a branch whose own tip stayed put was not pointed"
    );
    assert_eq!(
        repo.ref_hash("refs/remotes/origin/other").unwrap(),
        Some(moved),
        "a branch that moved under the walk was left at the tip an earlier transfer \
         wrote, or pointed at a commit whose pages were computed from another tip"
    );
}

/// A remote that only answers with the listing of every record - one older than
/// branch-scoped listing - gives no per-branch answer, and the fetch used to stop there:
/// the walk it took for the first branch it left returned `Ok` and the branches behind
/// that one were never taken again at all, so they kept the value an earlier transfer wrote
/// (or had no ref at all). Both are read as the remote by `agent-runtime`, which prepares a
/// Foundry task by testing whether `refs/remotes/origin/<branch>` exists: a ref left behind
/// says the remote is at that commit, and no ref says the remote does not have the branch.
///
/// The listing of every record is still not walked once for each branch: one walk answers
/// for every branch left, so what is taken again is that walk, bounded like the transfer's
/// own re-listings. Here `b` moves under the first walk and `c` under the second, so both
/// are left behind at some point and the walk taken for one of them answers for the other.
#[test]
fn a_fetch_completes_the_refs_from_the_whole_listing_a_server_without_a_branch_scope_has() {
    let origin_dir = TempDir::new().unwrap();
    let origin = Repository::init(origin_dir.path()).unwrap();
    origin.create_technical_system("on-b").unwrap();
    origin.add_all().unwrap();
    let b_before = origin.commit_index("b before", false).unwrap();
    origin.create_technical_system("on-b-again").unwrap();
    origin.add_all().unwrap();
    let b_after = origin.commit_index("b after", false).unwrap();
    origin.branch_create("c").unwrap();
    origin.checkout("c", false).unwrap();
    origin.create_technical_system("on-c").unwrap();
    origin.add_all().unwrap();
    let c_before = origin.commit_index("c before", false).unwrap();
    origin.create_technical_system("on-c-again").unwrap();
    origin.add_all().unwrap();
    let c_after = origin.commit_index("c after", false).unwrap();

    let mut listing = origin.branch_names("main").unwrap();
    listing.extend(origin.branch_names("c").unwrap());
    listing.sort();
    listing.dedup();
    let mut served = BTreeMap::new();
    for relative in &listing {
        if let Some(bytes) = origin.record_bytes(relative).unwrap() {
            served.insert(relative.clone(), bytes);
        }
    }

    let (address, first_pages) = whole_listing_moving_remote(
        vec![
            vec![("b".to_owned(), b_before), ("c".to_owned(), c_before)],
            // `b` is pushed to while the first walk reads.
            vec![("b".to_owned(), b_after), ("c".to_owned(), c_before)],
            // `c` is pushed to while the walk taken for `b` reads.
            vec![("b".to_owned(), b_after), ("c".to_owned(), c_after)],
        ],
        listing,
        served,
    );
    let temp = TempDir::new().unwrap();
    let url = format!("http://{address}/repo");
    let repo = open_with_remote(temp.path(), &url);
    repo.set_ref("refs/remotes/origin/b", b_before).unwrap();
    repo.set_ref("refs/remotes/origin/c", c_before).unwrap();

    arche_client::fetch(&repo).unwrap();

    assert_eq!(
        *first_pages.lock().unwrap(),
        vec![None, None, None],
        "the fetch did not take the listing of every record again for the branches the \
         walks left, or asked for a branch the server cannot answer for"
    );
    assert_eq!(
        repo.ref_hash("refs/remotes/origin/b").unwrap(),
        Some(b_after),
        "a branch that moved under the first walk was left at the value an earlier \
         transfer wrote"
    );
    assert_eq!(
        repo.ref_hash("refs/remotes/origin/c").unwrap(),
        Some(c_after),
        "a branch that moved under the walk taken for another branch was left at the \
         value an earlier transfer wrote"
    );
}

/// The same server, with a branch that moves under every walk of the listing of every
/// record. One walk answers for every branch, so the budget is walks and not branches, and
/// when it is spent the fetch says which branches are still not the remote instead of
/// returning success with refs an earlier transfer wrote. A ref left at the old value is
/// read by `agent-runtime` as "the remote is at this commit", and one never written as
/// "the remote does not have the branch".
#[test]
fn a_fetch_names_the_branches_a_server_without_a_branch_scope_keeps_moving() {
    let states: Vec<Vec<(String, CommitHash)>> = (0..7)
        .map(|index| {
            vec![(
                "other".to_owned(),
                CommitHash(Hash32::sha256(
                    format!("pushed while reading {index}").as_bytes(),
                )),
            )]
        })
        .collect();
    let (address, first_pages) = whole_listing_moving_remote(states, Vec::new(), BTreeMap::new());
    let temp = TempDir::new().unwrap();
    let url = format!("http://{address}/repo");
    let repo = open_with_remote(temp.path(), &url);

    let error = arche_client::fetch(&repo).expect_err("a branch that never stopped moving");

    assert!(
        format!("{error:#}").contains("did not carry origin/other"),
        "the fetch did not name the branch it could not read: {error:#}"
    );
    assert_eq!(
        repo.ref_hash("refs/remotes/origin/other").unwrap(),
        None,
        "a ref was pointed at a tip no transfer carried"
    );
    assert_eq!(
        first_pages.lock().unwrap().len(),
        6,
        "the walk of the listing of every record was not taken again within its budget"
    );
}

/// A branch another client creates while a branch the first transfer left is taken again
/// is in no work list that transfer produces: the repair is scoped to the branch it was
/// taken for, so `publish_and_point_at` skips every other ref - the new branch included -
/// and reports none of them as left. What a caller reads as the remote is the whole ref
/// listing all the same, and `agent-runtime` reads a missing `refs/remotes/origin/<branch>`
/// as "the remote does not have this branch": a fetch that ends `Ok` without that ref
/// sends a prepare after a branch the remote has, or pushes a branch it thinks is new.
///
/// The refs are judged against the listing the last transfer read, so a branch the remote
/// gained under a repair is taken again like the ones the first transfer left.
#[test]
fn a_fetch_points_a_branch_the_remote_created_while_another_was_repaired() {
    let origin_dir = TempDir::new().unwrap();
    let remote = growing_remote(origin_dir.path());
    let temp = TempDir::new().unwrap();
    let url = format!("http://{}/repo", remote.address);
    let repo = open_with_remote(temp.path(), &url);
    repo.set_ref("refs/remotes/origin/main", remote.main)
        .unwrap();
    repo.set_ref("refs/remotes/origin/other", remote.other_before)
        .unwrap();

    arche_client::fetch(&repo).unwrap();

    assert_eq!(
        *remote.first_pages.lock().unwrap(),
        vec![None, Some("other".to_owned()), Some("fresh".to_owned())],
        "the branch the remote gained under the repair was not taken again"
    );
    assert_eq!(
        repo.ref_hash("refs/remotes/origin/main").unwrap(),
        Some(remote.main)
    );
    assert_eq!(
        repo.ref_hash("refs/remotes/origin/other").unwrap(),
        Some(remote.other_after),
        "the branch the first transfer left was not taken again"
    );
    assert_eq!(
        repo.ref_hash("refs/remotes/origin/fresh").unwrap(),
        Some(remote.fresh),
        "a branch the remote created while another was repaired was left without a ref"
    );
}

/// A branch the remote creates under every repair is one transfer of that branch, not a
/// spent budget: the fetch completed a branch per transfer and failed anyway, because the
/// branch set of the remote grew more times than a branch may be taken again, and it named
/// branches as "not carried" that the next transfer would have carried. The budget is per
/// branch - how many times this client may take one branch again - so a remote that keeps
/// creating branches costs one transfer each, and a fetch that completes every one of them
/// succeeds.
#[test]
fn a_fetch_completes_the_branches_a_shared_remote_creates_under_its_repairs() {
    let origin_dir = TempDir::new().unwrap();
    let remote = growing_branch_set(origin_dir.path());
    let temp = TempDir::new().unwrap();
    let url = format!("http://{}/repo", remote.address);
    let repo = open_with_remote(temp.path(), &url);
    repo.set_ref("refs/remotes/origin/main", remote.main)
        .unwrap();
    repo.set_ref("refs/remotes/origin/other", remote.other_before)
        .unwrap();

    arche_client::fetch(&repo).unwrap();

    let mut expected = vec![None, Some("other".to_owned())];
    expected.extend(remote.fresh.iter().map(|(branch, _)| Some(branch.clone())));
    assert_eq!(
        *remote.first_pages.lock().unwrap(),
        expected,
        "the fetch did not take each branch the remote created under its repairs again"
    );
    assert_eq!(
        repo.ref_hash("refs/remotes/origin/other").unwrap(),
        Some(remote.other_after),
        "the branch the first transfer left was not taken again"
    );
    for (branch, hash) in &remote.fresh {
        assert_eq!(
            repo.ref_hash(&format!("refs/remotes/origin/{branch}"))
                .unwrap(),
            Some(*hash),
            "{branch} was created by the remote while the repairs ran and was left without a ref"
        );
    }
}

/// A completion pass whose work list the remote keeps extending is bounded as a whole.
///
/// Every transfer of this pass completes the branch it was taken for - the records are
/// all carried by the first transfer - so the per-branch budget is never spent: what keeps
/// the pass going is that the ref listing it reads next names a branch it has not taken.
/// A remote that does that - a `serve` whose refs are recomputed per request, a
/// third-party implementation, or a shared remote whose other clients keep creating
/// branches - decides how long `fetch` / `clone` runs, and the pass never returns: `fetch`
/// is a step of every Foundry prepare, and a `clone` that never returns also never drops
/// `CloneCleanup`, the only thing that reclaims the directory it made.
///
/// The pass therefore has a budget of its own, and running out of it is an error naming the
/// branches that are still not the remote's - a caller can run it again - rather than a
/// fetch that never ends.
#[test]
fn a_fetch_whose_remote_keeps_naming_branches_runs_out_of_transfers() {
    let origin_dir = TempDir::new().unwrap();
    let origin = Repository::init(origin_dir.path()).unwrap();
    origin.create_technical_system("on-main").unwrap();
    origin.add_all().unwrap();
    let head = origin.commit_index("on main", false).unwrap();
    let listing = origin.branch_names("main").unwrap();
    let mut served = BTreeMap::new();
    for relative in &listing {
        if let Some(bytes) = origin.record_bytes(relative).unwrap() {
            served.insert(relative.clone(), bytes);
        }
    }
    let remote = naming_refs_remote(listing, served, head);
    let temp = TempDir::new().unwrap();
    let url = format!("http://{}/repo", remote.address);
    let repo = open_with_remote(temp.path(), &url);

    let error = arche_client::fetch(&repo).expect_err("a remote that never stops naming branches");

    let message = format!("{error:#}");
    assert!(
        message.contains("did not carry origin/"),
        "the fetch did not name the branches it could not read: {message}"
    );
    assert!(
        message.contains("still naming branches"),
        "the fetch did not say why the pass ran out: {message}"
    );
    assert_eq!(
        message.matches("origin/").count(),
        4,
        "the error named every branch the remote had left, not a few: {message}"
    );
    // The pass did not end because one branch kept moving: ten branches were completed one
    // transfer each, and the remote was still naming new ones.
    assert_eq!(
        repo.ref_hash("refs/remotes/origin/fresh9").unwrap(),
        Some(head),
        "a transfer of the pass did not complete the branch it was taken for"
    );
    let reads = remote.refs_reads.load(Ordering::SeqCst);
    assert!(
        reads > 20,
        "the pass read the refs {reads} times: it ended before its own budget rather than \
         running it out"
    );
}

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
