//! Walking a listing: the pages a transfer asks for, the cursor it follows, and the
//! refs it completes from what the pages named.
//!
//! The stub remotes and helpers are in `common`; a case here is about one rule the walk
//! follows - what makes a page end, what a listing computed under a moved basis means, and
//! which refs a walk may point.
mod common;

use arche_core::{CommitHash, Hash32, Repository};
use std::collections::BTreeMap;
use std::sync::atomic::Ordering;
use tempfile::TempDir;

use common::*;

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

    // Two pages: the first names one record and where to go on, the second
    // names the other and ends the listing.
    let first = records[0].0.clone();
    let second = records[1].0.clone();
    let pages = if first == second {
        format!("{first}\nEND\n")
    } else {
        format!("{first}\nMORE {first}\n")
    };
    let after_first = format!("{second}\nEND\n");
    let served = records
        .iter()
        .map(|(name, text)| (name.clone(), text.as_bytes().to_vec()))
        .collect::<BTreeMap<_, _>>();
    let address = paged_remote(served, move |cursor| {
        if cursor.is_empty() {
            pages.clone()
        } else {
            after_first.clone()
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
    // The same page every time: it names the record it holds and then says the
    // listing goes on after that very name.
    let served = BTreeMap::from([(record.clone(), SERVED_TEXT.as_bytes().to_vec())]);
    let address = paged_remote(served, {
        let record = record.clone();
        move |_| format!("{record}\nMORE {record}\n")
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
    // The pass's first transfer, and the [`MAX_RELISTS`] takes again it is allowed: the
    // budget counts every take, the first one included.
    assert_eq!(
        first_pages.lock().unwrap().len(),
        5,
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

/// A transfer whose record listing is not scoped points every branch its listing names
/// (`finish` gives `point_at_listing` no scope), so the refs it leaves are not the ref of
/// the branch it was taken for: a completion pass that updated its map of
/// `refs/remotes/origin/*` for that branch alone kept every other branch at the value the
/// pass started with, although the transfer had just pointed them. Those branches were
/// then pending to [`not_at_the_remote`], so the pass took one more transfer of the listing
/// of every record for each of them - and with more branches left than the walk budget, a
/// fetch whose refs were all the remote's ended as an error naming branches that were
/// already pointed. That is the state any remote without a branch-scoped listing puts a
/// fetch in (an older server, or a local remote, which always answers with the whole
/// record tree), so the fix is in the pass and not in the transport.
#[test]
fn a_fetch_does_not_retake_the_branches_one_whole_listing_transfer_pointed() {
    let origin_dir = TempDir::new().unwrap();
    let origin = Repository::init(origin_dir.path()).unwrap();
    origin.create_technical_system("on-main").unwrap();
    origin.add_all().unwrap();
    let before = origin.commit_index("on main", false).unwrap();
    // Branches a shared remote has one of per task, all of them at `before` as an earlier
    // transfer left them here.
    let mut branches = Vec::new();
    for index in 0..6 {
        let branch = format!("code/task-{index}");
        origin.branch_create(&branch).unwrap();
        branches.push(branch);
    }
    origin.create_technical_system("pushed-later").unwrap();
    origin.add_all().unwrap();
    let after = origin.commit_index("pushed later", false).unwrap();

    let mut listing = origin.branch_names("main").unwrap();
    listing.sort();
    listing.dedup();
    let mut served = BTreeMap::new();
    for relative in &listing {
        if let Some(bytes) = origin.record_bytes(relative).unwrap() {
            served.insert(relative.clone(), bytes);
        }
    }
    // The first transfer reads the refs before every branch moved, the walk of the listing
    // of every record moves them, and the repair that follows reads the state it left: one
    // transfer of that listing answers for all six branches at once.
    let state = |tip: CommitHash| {
        let mut refs = vec![("main".to_owned(), after)];
        refs.extend(branches.iter().map(|branch| (branch.clone(), tip)));
        refs
    };
    let (address, first_pages) = whole_listing_moving_remote(
        vec![state(before), state(after), state(after)],
        listing,
        served,
    );
    let temp = TempDir::new().unwrap();
    let url = format!("http://{address}/repo");
    let repo = open_with_remote(temp.path(), &url);
    repo.set_ref("refs/remotes/origin/main", after).unwrap();
    for branch in &branches {
        repo.set_ref(&format!("refs/remotes/origin/{branch}"), before)
            .unwrap();
    }

    arche_client::fetch(&repo).unwrap();

    assert_eq!(
        *first_pages.lock().unwrap(),
        vec![None, None],
        "the pass took the listing of every record again for branches the first repair had \
         already pointed"
    );
    assert_eq!(
        repo.ref_hash("refs/remotes/origin/main").unwrap(),
        Some(after)
    );
    for branch in &branches {
        assert_eq!(
            repo.ref_hash(&format!("refs/remotes/origin/{branch}"))
                .unwrap(),
            Some(after),
            "{branch} was pointed by the repair transfer and then taken for pending again"
        );
    }
}

/// `prune_remote_refs` removes the refs a transfer's listing no longer names, so a pass may
/// not keep them as pointed in its map: a branch the remote deletes and recreates at the
/// same tip under one pass - and the pass reads the recreated branch through a transfer
/// taken for another one, which skips its ref - would be judged ready while its ref file is
/// gone. A missing `refs/remotes/origin/<branch>` is read by `agent-runtime` as "the remote
/// does not have this branch", so the fetch would end `Ok` in exactly the state the
/// completion pass exists to rule out; the branch is taken again here.
#[test]
fn a_fetch_points_a_branch_the_remote_deleted_and_recreated_under_one_pass() {
    let origin_dir = TempDir::new().unwrap();
    let origin = Repository::init(origin_dir.path()).unwrap();
    origin.create_technical_system("on-main").unwrap();
    origin.add_all().unwrap();
    let main_before = origin.commit_index("on main", false).unwrap();
    origin.branch_create("x").unwrap();
    origin.checkout("x", false).unwrap();
    origin.create_technical_system("on-x").unwrap();
    origin.add_all().unwrap();
    let x_tip = origin.commit_index("on x", false).unwrap();
    origin.checkout("main", false).unwrap();
    origin.branch_create("other").unwrap();
    origin.checkout("other", false).unwrap();
    origin.create_technical_system("on-other").unwrap();
    origin.add_all().unwrap();
    let other_before = origin.commit_index("on other", false).unwrap();
    origin.create_technical_system("pushed-later").unwrap();
    origin.add_all().unwrap();
    let other_after = origin.commit_index("pushed later", false).unwrap();
    origin.checkout("main", false).unwrap();
    origin.create_technical_system("on-main-again").unwrap();
    origin.add_all().unwrap();
    let main_after = origin.commit_index("main again", false).unwrap();

    let mut listing = origin.branch_names("main").unwrap();
    listing.extend(origin.branch_names("x").unwrap());
    listing.extend(origin.branch_names("other").unwrap());
    listing.sort();
    listing.dedup();
    let mut served = BTreeMap::new();
    for relative in &listing {
        if let Some(bytes) = origin.record_bytes(relative).unwrap() {
            served.insert(relative.clone(), bytes);
        }
    }
    let scoped = BTreeMap::from([
        ("main".to_owned(), origin.branch_names("main").unwrap()),
        ("x".to_owned(), origin.branch_names("x").unwrap()),
        ("other".to_owned(), origin.branch_names("other").unwrap()),
    ]);
    let (address, first_pages) = stepping_remote(
        vec![
            vec![
                ("main".to_owned(), main_before),
                ("other".to_owned(), other_before),
                ("x".to_owned(), x_tip),
            ],
            // The first transfer's walk moves `other` and leaves `x` and `main` where the
            // pages were computed from, so the refs it points are the ones it carried.
            vec![
                ("main".to_owned(), main_before),
                ("other".to_owned(), other_after),
                ("x".to_owned(), x_tip),
            ],
            // The repair taken for `other` reads a ref listing the remote no longer names
            // `x` in: its ref is pruned, and `main` moved while that walk was reading.
            vec![
                ("main".to_owned(), main_after),
                ("other".to_owned(), other_after),
            ],
            // `x` is back at the tip the pass's map still has, named by a listing read by
            // the repair taken for `main` - which points `main` and skips `x`.
            vec![
                ("main".to_owned(), main_after),
                ("other".to_owned(), other_after),
                ("x".to_owned(), x_tip),
            ],
        ],
        listing,
        scoped,
        served,
    );
    let temp = TempDir::new().unwrap();
    let url = format!("http://{address}/repo");
    let repo = open_with_remote(temp.path(), &url);
    repo.set_ref("refs/remotes/origin/main", main_before)
        .unwrap();
    repo.set_ref("refs/remotes/origin/other", other_before)
        .unwrap();
    repo.set_ref("refs/remotes/origin/x", x_tip).unwrap();

    arche_client::fetch(&repo).unwrap();

    assert_eq!(
        *first_pages.lock().unwrap(),
        vec![
            None,
            Some("other".to_owned()),
            Some("main".to_owned()),
            Some("x".to_owned())
        ],
        "the branch the remote deleted and recreated under the pass was not taken again"
    );
    assert_eq!(
        repo.ref_hash("refs/remotes/origin/x").unwrap(),
        Some(x_tip),
        "the ref of a branch the remote names was left at the value the pass started with, \
         which the prune had removed from disk"
    );
    assert_eq!(
        repo.ref_hash("refs/remotes/origin/main").unwrap(),
        Some(main_after)
    );
    assert_eq!(
        repo.ref_hash("refs/remotes/origin/other").unwrap(),
        Some(other_after)
    );
}
