//! Arche remote client: local, HTTP and SSH transports.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use arche_core::listing::relative_record;
use arche_core::pack::{PackKind, PackRecord, PushBundle, RefCommand, encode_bundle};
use arche_core::protocol::{
    BRANCH_NOT_FOUND, encode_query_value, listing_cursor, read_ref_file, valid_record_path,
    validate_branch_name,
};
use arche_core::repo::{ARCHE_DIR, TRANSFER_SESSION_PREFIX};
use arche_core::snapshot::Snapshot;
use arche_core::util::FileLock;
use arche_core::{CommitHash, Hash32, ObjectHash, Repository, SymbolHash};

/// Emit a heartbeat line while a long fetch/pull is running.
///
/// `agentd` treats five minutes without stdout/stderr as an idle timeout.
/// Fetch and repack can be silent for longer than that.
struct Progress {
    phase: Arc<Mutex<String>>,
    stop: Option<mpsc::Sender<()>>,
    handle: Option<JoinHandle<()>>,
}

impl Progress {
    fn new(phase: &str) -> Self {
        let label = phase.to_owned();
        let phase = Arc::new(Mutex::new(label.clone()));
        let shared = Arc::clone(&phase);
        let (stop, stop_rx) = mpsc::channel();
        eprintln!("arche: {label} started");
        let handle = thread::spawn(move || {
            let started = Instant::now();
            loop {
                match stop_rx.recv_timeout(Duration::from_secs(30)) {
                    Ok(()) | Err(RecvTimeoutError::Disconnected) => break,
                    Err(RecvTimeoutError::Timeout) => {
                        let phase = shared.lock().map(|phase| phase.clone()).unwrap_or_default();
                        eprintln!(
                            "arche: {phase} still running ({}s)",
                            started.elapsed().as_secs()
                        );
                    }
                }
            }
        });
        Self {
            phase,
            stop: Some(stop),
            handle: Some(handle),
        }
    }

    fn set_phase(&self, phase: &str) {
        if let Ok(mut current) = self.phase.lock() {
            *current = phase.to_owned();
        }
    }
}

impl Drop for Progress {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn repack_quiet(repo: &Repository, context: &str) {
    if let Err(error) = repo.repack() {
        eprintln!("arche: repack after {context} failed: {error:#}");
    }
}

fn packed_identity(relative: &str) -> Option<(PackKind, Hash32)> {
    let name = relative.rsplit('/').next()?;
    if relative.starts_with("objects/") {
        ObjectHash::from_hex(name)
            .ok()
            .map(|hash| (PackKind::Object, hash.0))
    } else if relative.starts_with("symbols/") {
        SymbolHash::from_hex(name)
            .ok()
            .map(|hash| (PackKind::Symbol, hash.0))
    } else if relative.starts_with("commits/") {
        CommitHash::from_hex(name)
            .ok()
            .map(|hash| (PackKind::Commit, hash.0))
    } else {
        None
    }
}

/// A loose file already present by path, or the same record in a local pack.
///
/// A transfer's listing names records, and a record's name is the whole of what it
/// says: objects, symbols and commits are named after their content, so a local
/// pack that holds that record means the transfer has nothing to do for it. The
/// decision is per record, and that is what makes a transfer cost what the two
/// ends differ by rather than what the repository holds.
///
/// A pack named by a listing is the one name this cannot be decided from: a pack is
/// named after the record set it holds, and this repository's pack holds its own
/// records - the union of what it fetched and what it committed - which in general
/// is not the set the other end stores. Equal names are equal sets; a different
/// name says nothing, so the pack is carried. Only a server that lists the files on
/// disk names packs at all - one that lists records, as this one does, names every
/// record of the pack instead.
fn local_record_exists(repo: &Repository, relative: &str) -> Result<bool> {
    let path = repo.dir().join(relative);
    if let Some(stem) = relative
        .strip_prefix("packs/")
        .and_then(|rest| rest.strip_suffix(".pack"))
    {
        let Ok(expected) = Hash32::from_hex(stem) else {
            return Ok(false);
        };
        if !path.is_file() {
            return Ok(false);
        }
        // A pack written by a version that appended to it without renaming still
        // disagrees with its name, so the file is checked against it rather than
        // trusted for existing.
        return Ok(arche_core::pack::stored_name(&path).is_ok_and(|name| name == expected));
    }
    if path.exists() {
        return Ok(true);
    }
    let Some((kind, hash)) = packed_identity(relative) else {
        return Ok(false);
    };
    repo.has_packed_record(kind, hash)
}

struct FetchTransfer {
    source: Option<String>,
    downloaded: bool,
    /// The branches whose `refs/remotes/origin/<branch>` this transfer left at the
    /// value an earlier transfer wrote, although the remote's ref listing named a
    /// tip for them.
    ///
    /// A ref is only pointed at a commit the transfer carried and whose listing was
    /// read against the tip the ref is pointed to ([`FetchStaging::publish_and_point_at`]),
    /// so a branch that moved under the transfer - and every branch of a transfer
    /// that lost a name - keeps its old value. That ref then names the remote as an
    /// earlier transfer saw it, and nothing on disk says so: this is how it says so.
    /// A caller that reads the ref as the remote's current tip has to look here
    /// first, because it cannot tell a ref this transfer wrote from one an earlier
    /// transfer left: [`complete_every_branch`] takes every branch a transfer left again
    /// until each ref is the remote's own (which is what [`fetch`] and [`clone_from`]
    /// ask for before anything reads the refs they wrote), [`transfer_carrying`] does
    /// the same for the one branch [`pull`] and [`pull_discard`] decide on, and a
    /// branch that is still left after that is an error naming it rather than a ref
    /// for someone else to read.
    ///
    /// The branches the remote no longer lists are not here: their remote-tracking
    /// refs are dropped ([`prune_remote_refs`]), which is an answer about the remote
    /// and not a transfer that fell short.
    stale: Vec<String>,
    /// Whether the record listing this transfer read was the branch's own (`scope`)
    /// rather than the listing of every record.
    ///
    /// That is what makes a branch one a caller can ask about: a branch-scoped listing
    /// is computed from the branch's tip, so a transfer taken again for it answers for
    /// that branch and carries only what it reaches ([`transfer_carrying`]). A server
    /// that answers the branch-scoped request with the listing of every record - one
    /// older than branch-scoped listing - has no such answer, and taking it again for
    /// each branch a transfer left would read every record name of the remote once per
    /// branch, which is the walk [`listing_branch_moved`] keeps out of a transfer. What
    /// is taken again there is that walk, once for every branch left rather than once
    /// per branch ([`complete_every_branch`]), so the flag also says which of the two
    /// walks the caller may take. A local remote copies the record trees instead of
    /// reading a record listing at all, so a retake of it is not branch-scoped either:
    /// the flag is `false` there as well, and what such a transfer can leave behind is a
    /// branch whose commit record the copy did not bring (`copy_tree` is per tree, not
    /// atomic).
    scoped: bool,
    /// The ref listing this transfer last read: every branch the remote had when it read
    /// it after the walk, and the tip it named for each.
    ///
    /// What a caller reads as the remote is those tips, so this is what the refs on disk
    /// are judged against ([`refs_not_at_the_remote`]): a branch this listing names whose
    /// `refs/remotes/origin/<branch>` is not at that tip was not carried by this client
    /// yet - it moved under the walk ([`FetchTransfer::stale`]), or the transfer was
    /// taken for another branch and skipped it, or another client created it while a
    /// branch was being repaired, which is a branch no earlier listing named at all.
    refs: Vec<(String, CommitHash)>,
}

/// Drop the remote-tracking refs of branches a remote's listing no longer names.
///
/// `refs/remotes/origin/<branch>` is not only what a `checkout` of a branch the
/// repository has not worked on starts from; it is also what a push sends as the
/// value the remote branch must still have ([`build_push_bundle`] gives it as the
/// update's `expected`), and the remote compares that value strictly
/// (`update_ref_checked`): a branch the remote deleted leaves a ref here that no
/// push can satisfy, and `force` does not skip the comparison either. The error a
/// push reports for it asks for `arche pull`, and a pull that does not carry the
/// branch's records cannot change it - so the ref is dropped by the transfer that
/// reads the ref listing, which is the only place the remote's branch set is known.
///
/// The listing is the whole remote, never a slice of it: a filtered listing passed
/// here would turn every branch it left out into "the remote deleted this".
fn prune_remote_refs<'a>(
    repo: &Repository,
    listed: impl IntoIterator<Item = &'a str>,
) -> Result<()> {
    let listed: HashSet<&str> = listed.into_iter().collect();
    for (branch, _) in repo.remote_branches()? {
        if listed.contains(branch.as_str()) {
            continue;
        }
        repo.delete_ref(&format!("refs/remotes/origin/{branch}"))?;
    }
    Ok(())
}

/// Where a transfer puts the records it downloaded until it publishes them.
///
/// A transfer may not hold [`Repository::write_guard`] while it waits on the
/// remote: the guard is what a collection pass queues on, and how long a transfer
/// takes is decided by the other end, not by this repository. The records still
/// have to be in place before the refs that make them reachable, so they are
/// written into the repository's `incoming/` area during the transfer - where a
/// collection pass does not look - and moved into the record trees under the
/// guard, in one critical section with the refs.
struct FetchStaging<'a> {
    repo: &'a Repository,
    id: String,
    /// Held for as long as the transfer runs: it is what tells a sweep that this
    /// area still has an owner. Dropping it hands the area over to
    /// [`Repository::sweep_incoming`], the way a killed process does.
    lease: Option<FileLock>,
}

impl<'a> FetchStaging<'a> {
    /// A staging area of its own, so two concurrent transfers do not publish each
    /// other's records.
    fn new(repo: &'a Repository) -> Result<Self> {
        // A killed transfer leaves its records behind unpublished and cannot
        // remove them itself, so every transfer first reclaims the areas of the
        // transfers that are gone. A transfer still running keeps its lease, so
        // its area is not touched.
        repo.sweep_incoming()?;
        // The name is leased, not chosen: two transfers in one process can read
        // the same clock tick, and one of them waiting on the other's lease would
        // hold the lock the caller took to get here for the whole transfer.
        let (id, lease) = repo.lease_incoming_session(TRANSFER_SESSION_PREFIX)?;
        Ok(Self {
            repo,
            id,
            lease: Some(lease),
        })
    }

    fn stage(&self, relative: &str, bytes: &[u8]) -> Result<()> {
        // The name came from the remote listing, and this is the last place before
        // it becomes a path under the repository: the repository refuses a name
        // that is not a record path, and writes the bytes through a temporary file
        // and a rename so a half-written record is never visible under its name.
        self.repo.stage_incoming(&self.id, relative, bytes)
    }

    /// Whether this transfer has already staged the record named `relative`.
    ///
    /// A listing taken again after a collection pass names records the earlier walk
    /// already carried, and asking for them again would download what is already
    /// here. Remembering their names to answer that would make the transfer hold
    /// every name it carried - the whole repository for a `clone` - which is exactly
    /// what the paged listing exists to avoid ([`extend_pending`]: "what is left is
    /// the names of one page"). The staging area is itself the record of what this
    /// transfer staged, so the answer is one stat of that name in it, and what the
    /// transfer holds stays bounded by the page it is reading.
    fn holds(&self, relative: &str) -> Result<bool> {
        // The name came from a listing, so it is checked before it is joined: a name
        // that is not a record path is one this transfer could not have staged.
        if !valid_record_path(relative) {
            return Ok(false);
        }
        Ok(self.repo.incoming_path(&self.id)?.join(relative).is_file())
    }

    /// Move the staged records into the record trees and point the remote-tracking
    /// refs at them, as one critical section: a collection pass must not run with
    /// the records in place and the refs still pointing elsewhere.
    ///
    /// `scope` is the branch the record listing was scoped to, or `None` when the
    /// transfer asked for every record. The ref listing names every branch either
    /// way, so a transfer that carried one branch must not point the refs of the
    /// others: their tips are not here, and `refs/remotes/origin/<branch>` would
    /// then name a commit nothing can read. A later `checkout` of such a branch
    /// creates `refs/heads/<branch>` from the remote-tracking ref and only then
    /// fails to read it, leaving a branch that no command can use.
    ///
    /// A ref whose commit is missing is left where it is rather than pointed at a
    /// commit that is not here: the listing can be older or newer than the
    /// record listing, and the next transfer brings the records and the ref
    /// together.
    ///
    /// `complete` says whether the transfer carried every name its listings gave.
    /// That is what makes "the commit record is here" as strong as "the whole
    /// branch is here": a listing of a branch names every commit of the history and
    /// every object of their snapshots, so a transfer whose every listed name is
    /// now here cannot have left a ref unreadable.
    ///
    /// It counts the names of one listing, so the listing has to be one listing, and
    /// `anchored` is what says so: it is the remote's ref listing the pages of this
    /// walk were computed under. A branch whose tip is not the one `anchored` names
    /// moved under the walk, and the pages of a listing of that branch come from two
    /// histories from then on - the names the old history had after the place a page
    /// ended at are in no page at all, never asked for and never answered missing
    /// (see [`listing_branch_moved`]). Such a branch is not pointed, whatever
    /// `complete` says about the names that did arrive. A transfer therefore leaves
    /// a ref where it is, and says so ([`FetchTransfer::stale`]), when
    ///
    /// - a name went missing under it (a collection pass removed it, and the
    ///   listing taken again no longer named it: see [`MAX_RELISTS`]), or
    /// - the branch moved under the walk, or
    /// - the commit record is not here.
    ///
    /// For the first two, the commit record can be here on its own - carried before
    /// the pass, or listed from a history the branch no longer has - while the
    /// objects its snapshot names went with the branch that reached them, and "the
    /// commit record reads back" cannot tell that apart from a commit this
    /// repository can serve. Deciding it per ref would mean walking that ref's whole
    /// history and statting every entry of every snapshot, which is a
    /// repository-scale read; this is the maintenance lock, which a collection pass
    /// and every other writer queues on, so no such read may happen here. The listing
    /// that follows such a transfer names the records it no longer had, so the next
    /// transfer carries what is missing and points the ref, and a branch the remote
    /// no longer lists loses its ref instead ([`prune_remote_refs`]).
    ///
    /// The same ref listing is what says which branches the remote still has: a
    /// branch it no longer lists is one it deleted (Foundry deletes a branch after
    /// every merge), so its remote-tracking ref goes with it instead of staying
    /// here for ever ([`prune_remote_refs`]).
    ///
    /// `_remotes` is the guard of [`Repository::lock_remote_refs`], held since before
    /// `refs` was read: the listing is applied as one step with the read, so no
    /// branch this listing does not name can be a ref another transfer wrote from a
    /// newer listing. It is held for as long as this call is, which is why it is a
    /// parameter and not something this function takes itself - the read it has to
    /// cover happened in the caller.
    fn publish_and_point_at(
        &self,
        _remotes: &FileLock,
        refs: &[(String, CommitHash)],
        anchored: &[(String, CommitHash)],
        scope: Option<&str>,
        complete: bool,
    ) -> Result<Vec<String>> {
        let _records = self.repo.write_guard()?;
        self.repo.publish_incoming(&self.id)?;
        point_at_listing(self.repo, refs, anchored, scope, complete)
    }
}

/// Point `refs/remotes/origin/*` at the tips one ref listing names, and drop the refs it
/// no longer names.
///
/// This is the one rule for what a remote-tracking ref may name, and it is the same for
/// every transport: a ref is pointed only at a tip the listing being applied names *and*
/// whose commit record this repository can read. Both halves matter, and they are checked
/// here rather than once per transport:
///
/// - the listing (`refs`) is the remote's branch set, so a branch it does not name is one
///   the remote deleted ([`prune_remote_refs`], and Foundry deletes a branch after every
///   merge);
/// - `anchored` is the same listing as the transfer read it - for a paged transfer, the
///   ref listing the pages of the record walk were computed under. A branch whose tip is
///   not `anchored`'s moved under the walk, so its records were not all named by the
///   listing that was read;
/// - `complete` says the transfer carried every name its listing gave: with it, "the
///   commit record is here" is as strong as "the whole branch is here";
/// - `has_record` is what makes the ref readable at all. A ref is pointed at a commit the
///   rest of the client then reads - `pull` rebases onto it, `checkout` creates a local
///   branch from it, `agent-runtime` decides from it that the remote has the branch -, and
///   pointing one at a commit this repository cannot read leaves a branch no command can
///   use. It is the state [`publish_and_point_at`] documents as the one to avoid.
///
/// A branch that fails this is left where it is and named in the return value
/// ([`FetchTransfer::stale`]); the caller takes it again and, when no transfer can satisfy
/// it, reports it ([`complete_refs`]) instead of leaving a ref that names the remote as an
/// earlier transfer saw it. `scope` narrows the write to the branch a branch-scoped
/// transfer was taken for; a transfer whose record listing is not scoped carries the
/// records of every branch of the listing, so it may point all of them.
///
/// The caller holds [`Repository::lock_remote_refs`] and, over [`FetchStaging`],
/// [`Repository::write_guard`]: the listing is applied as one step with the read that
/// produced it, and the records the refs point at are published before they are named.
fn point_at_listing(
    repo: &Repository,
    refs: &[(String, CommitHash)],
    anchored: &[(String, CommitHash)],
    scope: Option<&str>,
    complete: bool,
) -> Result<Vec<String>> {
    let mut stale = Vec::new();
    for (branch, hash) in refs {
        if scope.is_some_and(|scope| scope != branch) {
            continue;
        }
        // A complete transfer carried every name the listing it read gave, and `anchored`
        // names this tip: the pages that named the branch's records were computed from
        // the branch as it is now. Anything else is judged by the next transfer, not by a
        // walk of this one while the maintenance lock is held.
        if !complete
            || listed_tip(anchored, branch) != Some(*hash)
            || !repo.has_record(PackKind::Commit, hash.0)?
        {
            stale.push(branch.clone());
            continue;
        }
        repo.set_ref(&format!("refs/remotes/origin/{branch}"), *hash)?;
    }
    // The ref listing is the whole remote, also for a branch-scoped transfer: what it no
    // longer names is what the remote no longer has.
    prune_remote_refs(repo, refs.iter().map(|(branch, _)| branch.as_str()))?;
    Ok(stale)
}

impl Drop for FetchStaging<'_> {
    fn drop(&mut self) {
        // The lease goes first: it is the only thing that says the area still has
        // an owner, so the area is given up before it is removed.
        self.lease.take();
        // A failed or skipped transfer leaves unpublished records behind.
        let _ = self.repo.discard_incoming(&self.id);
    }
}

pub fn push(repo: &Repository, force: bool) -> Result<()> {
    let remote_url = repo.remote_url().context("no remote configured")?;
    if is_http(remote_url) {
        http_push(repo, remote_url, force)?;
    } else if is_ssh(remote_url) {
        ssh_push(repo, remote_url, force)?;
    } else {
        let remote = Repository::open(remote_url)?;
        // The record trees land one after another and the ref that makes them
        // reachable moves last, so a collection pass on the remote must not run
        // until the whole push is done: see `Repository::write_guard`.
        let _records = remote.write_guard()?;
        for name in ["objects", "symbols", "commits", "packs"] {
            copy_tree(&repo.dir().join(name), &remote.dir().join(name))?;
        }
        // The trees were copied by hand: no store of the remote saw these records
        // arrive, so the remote says so itself, or a listing computed before the push
        // stays the answer for it (`Repository::records_changed`).
        remote.records_changed()?;
        let branch = repo.current_branch()?;
        let name = format!("refs/heads/{branch}");
        let head = repo.head_commit()?;
        let expected = remote.ref_hash(&name)?;
        remote.update_ref_checked(&name, expected, head, force)?;
        // The branch has moved on the remote, so this workspace has to record that
        // move: the next push sends this ref as the branch's `expected`. It is written
        // here - before the comments, whose failure says nothing about the branch -
        // because a push that landed its branch and then failed would otherwise leave
        // a stale value no retry can satisfy ([`record_pushed_refs`]).
        record_pushed_branch(repo, &branch, head)?;
        // The answer is the remote's store after the merge, and the ids in it are
        // the ones the remote assigned. It is merged rather than installed: a comment
        // added, or a `resolve`/`clear` written, here while the push was in flight is
        // not in that answer and has to survive (see `Repository::import_comments`).
        let merged = remote.import_comments(&repo.export_comments()?, false)?;
        repo.import_comments(&merged, true)?;
        repack_quiet(&remote, "local push");
    }
    repack_quiet(repo, "push");
    Ok(())
}

/// Bring the remote-tracking refs to the tips the remote names for its branches.
///
/// One transfer reads one listing of every record and points a ref only at a tip that
/// listing was computed under ([`FetchStaging::publish_and_point_at`]), so a branch
/// another client pushed to under the walk - and every branch of a transfer that lost
/// a record - is left where it was, and named in [`FetchTransfer::stale`]. A transfer
/// taken for one branch also skips the refs of the others
/// ([`FetchTransfer::refs`]): what it read there names no ref it may move.
///
/// A transfer that is done with the records is therefore not yet a fetch: what a fetch
/// promises is the ref listing it read, and a ref it did not point either names the
/// remote as an earlier transfer saw it or is not there at all. That is the state the
/// callers read as the remote: `agent-runtime` prepares a Foundry task by testing
/// whether `refs/remotes/origin/<branch>` exists, and [`pull`] and [`pull_discard`]
/// take its value as the tip to rebase onto or reset to. So this is where the answer is
/// completed ([`complete_every_branch`]) - and a branch that cannot be read is an error
/// here rather than a ref for someone else to read.
///
/// Taking it again per branch, and not once for the repository, is what keeps the walk
/// from being paid for twice: a branch-scoped listing names the records that branch
/// reaches, so a repair costs the branch it repairs (see [`listing_branch_moved`] for
/// why a move is not worth a listing of the whole repository).
pub fn fetch(repo: &Repository) -> Result<()> {
    let _progress = Progress::new("fetch");
    let transfer = fetch_branches(repo, None)?;
    complete_every_branch(repo, "fetch", transfer)
}

/// Complete a transfer's refs: take every branch it left until its remote-tracking ref
/// names the remote's tip, and name the branches that cannot be read.
///
/// A transfer points a ref only at a tip it carried from a listing computed from that
/// tip ([`FetchStaging::publish_and_point_at`]), so after it returns some branches are
/// not at the remote, and nothing on disk distinguishes them from the remote's own:
///
/// - the branch that moved under the walk, and every branch of a transfer that lost a
///   name ([`FetchTransfer::stale`]);
/// - every branch a transfer taken for one of them skipped, because a branch-scoped
///   transfer moves only its own refs - and a branch another client created while such
///   a repair ran is in no earlier listing at all, so a work list of "what the last
///   transfer left" is not enough on its own ([`FetchTransfer::refs`]);
/// - a branch a repair transfer itself left behind, because it moved under that repair.
///
/// Whoever reads such a ref - `agent-runtime` prepares a Foundry task by testing whether
/// that file exists at all, [`pull`] rebases onto its value, [`pull_discard`] resets to
/// it, and [`clone_from`] builds a repository around it - reads the remote as an earlier
/// transfer saw it, and nothing on disk says so. The answer is therefore completed here,
/// before any of them decides anything, rather than handed on.
///
/// What is taken again is the branch, not the listing of every record: the listing of
/// every record is computed from the record trees, so a branch that merely moved took
/// none of its names away, and re-reading it would cost every record name of the remote
/// (see [`listing_branch_moved`]). A remote that has no branch-scoped listing has no
/// per-branch answer at all - it answers the request with the listing of every record,
/// which is the question a whole fetch already asked - so what is taken again there is
/// that listing, bounded by [`MAX_RELISTS`], and one walk answers for all of them at
/// once.
///
/// A branch still left after that is an error naming it. Both states it would otherwise
/// be read as - a ref an earlier transfer wrote, or no ref at all - say something about
/// the remote that this client did not read: [`pull`] would rebase onto it,
/// [`pull_discard`] would reset to it, and `agent-runtime` would decide the remote does
/// not have the branch. None of that is worth a retry that hides which branch it is.
fn complete_every_branch(repo: &Repository, what: &str, first: FetchTransfer) -> Result<()> {
    complete_refs(repo, what, None, first)
}

/// Take the transfer a caller starts from and complete the ref of the branch it reads.
///
/// A caller that reads one ref - [`pull`] rebases onto it, [`pull_discard`] resets to
/// it - is answered by [`complete_refs`] for that branch alone: a branch it does not
/// touch is not work it asked for, and a repair costs the branch it repairs.
///
/// A branch the remote no longer lists is not an error here: the transfer drops its
/// remote-tracking ref ([`prune_remote_refs`]), there is nothing to point, and what the
/// caller then finds is a branch the remote does not have - which is what a
/// `pull --discard` of a branch Foundry deleted after a merge is.
fn transfer_carrying(repo: &Repository, branch: &str, what: &str) -> Result<()> {
    let transfer = fetch_branches(repo, Some(branch))?;
    complete_refs(repo, what, Some(branch), transfer)
}

/// Take transfers until every ref the caller is about to read names the tip the remote's
/// last ref listing names for it.
///
/// `only` is the branch whose ref one caller reads ([`transfer_carrying`]), or `None`
/// when it reads every ref the remote names ([`complete_every_branch`], which is
/// [`fetch`] and [`clone_from`]).
///
/// The judgement is the ref listing the last transfer read against the refs on disk
/// ([`refs_not_at_the_remote`]), taken again after every transfer: the branches that
/// moved under a walk, the ones a transfer taken for another branch skipped, and the
/// ones another client created while these repairs ran are all in that listing, and all
/// of them are either pointed or named in the error. A work list of the branches a
/// transfer left is not enough for the last two: a repair taken for one branch leaves
/// the branches the remote gained outside the transfer's `scope`, which is neither
/// pointed nor reported.
///
/// A remote without a branch-scoped listing answers every request with the listing of
/// every record, so one walk there answers for every branch at once: it is taken again
/// while [`MAX_RELISTS`] lasts, whether this is a `fetch` of every branch or a `pull` of
/// one, and the same one walk of that listing is what makes the next answer complete -
/// taking it again is exactly what [`fetch`] does with it.
///
/// Every other repair is the branch's own, and a branch is taken again at most
/// [`MAX_RELISTS`] times. Every transfer is charged to the branch it was taken for, so one
/// branch cannot cost more than [`MAX_RELISTS`]; the pass as a whole is bounded by the
/// branches it was handed plus [`MAX_COMPLETION_GROWTH`], which is what keeps a remote that
/// keeps naming branches from deciding how long it runs.
///
/// A branch the remote gained while the repairs ran is one of those, not a spent per-branch
/// budget: it is named by the listing the last transfer read ([`FetchTransfer::refs`]), the
/// next reading finds it pending like the branches the first transfer left, and the transfer
/// taken for it completes it. So a branch another client creates under a repair costs that
/// branch one transfer, which is the state this completion exists for, since a remote
/// written to by other clients is the one whose refs an earlier transfer leaves behind.
/// Counting each of them against [`MAX_RELISTS`] failed transfers that were completing a
/// branch per transfer (a Foundry workspace being prepared while other tasks push), and
/// named branches as not carried that the next transfer would have carried. What is counted
/// instead is the pass: many more branches than a busy remote gains under one, and a remote
/// that names more than that is one that does not settle.
///
/// Running out of a budget is therefore about this client, not about the remote: a branch
/// taken [`MAX_RELISTS`] times and still not the remote's tip - it moved under every
/// transfer taken for it - or a listing of every record walked that many times. That is an
/// error naming the branches that are still not the remote's: what is left there is a ref
/// an earlier transfer wrote, or none at all, and neither is what the caller would read it
/// as. The pass has a budget of its own for that same reason
/// ([`MAX_COMPLETION_GROWTH`]): a remote that keeps naming branches under it would
/// otherwise decide how long the pass runs, so it ends with the same kind of error instead.
fn complete_refs(
    repo: &Repository,
    what: &str,
    only: Option<&str>,
    first: FetchTransfer,
) -> Result<()> {
    // The newest ref listing this client read: the branches the remote had at that
    // moment, and the tip each of them must have here.
    let mut listing = first.refs;
    // What the transfer that read it could not point, in its own words: a branch whose
    // commit went missing under the walk names the remote's tip and is still not usable,
    // which no comparison of refs can tell.
    let mut left = first.stale;
    // How many branches this pass was handed: every one of them may be a transfer of its
    // own, because a transfer that could not carry every name it was given marks every
    // branch of its listing as left
    // ([`FetchStaging::publish_and_point_at`]).
    let handed = listing.len();
    // How many transfers were taken for one branch.
    let mut attempts: HashMap<String, usize> = HashMap::new();
    // How many walks of the listing of every record were taken: a remote without a
    // branch-scoped listing answers every request with one, and it answers for every
    // branch at once.
    let mut walks = 0;
    // How many transfers this pass may take, all branches together: the branches it was
    // handed, plus the ones that may appear while it repairs them. A pass whose work list
    // the remote keeps extending is bounded here, not by the per-branch budget
    // ([`MAX_COMPLETION_GROWTH`]).
    let budget = handed + MAX_COMPLETION_GROWTH;
    // How many transfers this pass has taken, all branches together.
    let mut transfers = 0;
    loop {
        let pending = refs_not_at_the_remote(repo, &listing, &left, only)?;
        if pending.is_empty() {
            return Ok(());
        }
        // A branch this pass has not taken yet was named on every answer: the work list
        // grew as fast as the pass retired it, so what is left here is not a branch that
        // moved under its own transfers but a remote that will not stop naming branches.
        if transfers >= budget {
            return Err(completion_out_of_transfers(what, &pending, budget));
        }
        // The first branch left: a walk that answers for every branch is taken because of
        // one of them, and its answer is judged for all of them.
        let branch = pending[0].clone();
        let transfer = fetch_branches(repo, Some(&branch))?;
        transfers += 1;
        let taken = {
            let taken = attempts.entry(branch.clone()).or_insert(0);
            *taken += 1;
            *taken
        };
        if !transfer.scoped {
            walks += 1;
        }
        // The listing this transfer read is the work list: the branches the remote names
        // now, the ones it gained under these repairs included. A branch it gained is a
        // branch the next reading takes, not one of this client's failures: the budget is
        // per branch and per walk, so what the remote's branch set costs is one transfer
        // per branch it names, never the failure of a transfer that completed its own.
        listing = transfer.refs;
        let now = refs_not_at_the_remote(repo, &listing, &transfer.stale, only)?;
        if now.is_empty() {
            // The transfer that spent the last of a budget is the one that completed the
            // refs: what the budget counts is the work taken, not the work needed.
            return Ok(());
        }
        if taken > MAX_RELISTS || walks > MAX_RELISTS {
            return Err(not_carried(what, &now));
        }
        left = transfer.stale;
    }
}

/// The branches a ref listing names whose `refs/remotes/origin/<branch>` is not the tip
/// the listing names for them.
///
/// This is the state a caller reads as the remote: a ref pointed by an earlier transfer,
/// no ref at all, and a ref a transfer taken for another branch skipped all read the same
/// way, and only the listing says which ones they are. `left` adds what the transfer that
/// read the listing could not point - a branch whose commit went missing under the walk
/// keeps its old ref even when that ref already names the remote's tip - and `only`
/// narrows the answer to the branch one caller reads.
fn refs_not_at_the_remote(
    repo: &Repository,
    listing: &[(String, CommitHash)],
    left: &[String],
    only: Option<&str>,
) -> Result<Vec<String>> {
    let mut pending = Vec::new();
    for (branch, hash) in listing {
        if only.is_some_and(|only| only != branch) {
            continue;
        }
        if repo.ref_hash(&format!("refs/remotes/origin/{branch}"))? != Some(*hash)
            || left.iter().any(|left| left == branch)
        {
            pending.push(branch.clone());
        }
    }
    Ok(pending)
}

/// The answer a caller gets when the remote names a branch and no transfer it took could
/// hand it a ref for that branch.
///
/// What is left there is a ref an earlier transfer wrote, or none at all, and neither
/// is the remote: resetting, rebasing or fast-forwarding to it, or reading it as "the
/// remote does not have the branch", all say something about the remote that this client
/// did not read. So the caller is told which branch it was and what to run.
fn branch_not_carried(what: &str, branch: &str) -> anyhow::Error {
    anyhow::anyhow!(
        "{what}: the transfer did not carry origin/{branch} although the remote names \
         it: after {MAX_RELISTS} transfers the ref it would read is still not the \
         remote's tip; run it again"
    )
}

/// The same answer for the branches a caller reads together.
///
/// [`fetch`] and [`clone_from`] complete every ref the remote names, so it is the repair
/// that ran out and not one branch: naming every branch still not the remote says what
/// is left here, and the refs of the ones it did point are the remote's. One branch -
/// what a caller that reads one ref asks for - is named by [`branch_not_carried`].
fn not_carried(what: &str, branches: &[String]) -> anyhow::Error {
    if let [branch] = branches {
        return branch_not_carried(what, branch);
    }
    anyhow::anyhow!(
        "{what}: the transfer did not carry {} although the remote names them: after \
         {MAX_RELISTS} transfers the refs they would be read as are still not the \
         remote's tips; run it again",
        named_branches(branches)
    )
}

/// The answer a caller gets when a completion pass has taken as many transfers as it may.
///
/// Each transfer completes the branch it was taken for, and the ref listing it reads is
/// where the next branch comes from, so the pass retires one branch per transfer and the
/// remote names the rest. A remote that names a branch this pass has not taken on every
/// answer is a work list that grows as fast as the pass retires it: the pass cannot end by
/// itself, and what is left after it is stopped is the same ref an earlier transfer wrote
/// or no ref at all - neither is the remote. So the caller is told which branches are
/// still not the remote's, what the remote was doing, and that running it again starts
/// over from a fresh listing.
fn completion_out_of_transfers(what: &str, branches: &[String], budget: usize) -> anyhow::Error {
    if let [branch] = branches {
        return anyhow::anyhow!(
            "{what}: the transfer did not carry origin/{branch} although the remote names \
             it: {budget} transfers were taken, one per branch, and the remote was still \
             naming branches this pass had not taken; run it again"
        );
    }
    anyhow::anyhow!(
        "{what}: the transfer did not carry {} although the remote names them: {budget} \
         transfers were taken, one per branch, and the remote was still naming branches \
         this pass had not taken; the refs they would be read as are not the remote's \
         tips; run it again",
        named_branches(branches)
    )
}

/// The branches an error names, as a caller reads them.
///
/// A pass can be stopped with thousands of branches still left, and what a caller can act
/// on is that a remote would not stop naming them: the first few are named and the rest
/// counted, so the message says which branch to look at without becoming as long as the
/// remote's branch set.
fn named_branches(branches: &[String]) -> String {
    // How many branches an error names before it counts the rest.
    const NAMED: usize = 4;
    let mut named = branches
        .iter()
        .take(NAMED)
        .map(|branch| format!("origin/{branch}"))
        .collect::<Vec<_>>()
        .join(", ");
    if branches.len() > NAMED {
        named.push_str(&format!(", and {} more", branches.len() - NAMED));
    }
    named
}

fn fetch_branches(repo: &Repository, branch: Option<&str>) -> Result<FetchTransfer> {
    let remote_url = repo.remote_url().context("no remote configured")?;
    let transfer = if is_http(remote_url) {
        http_fetch(repo, remote_url, branch)?
    } else if is_ssh(remote_url) {
        ssh_fetch(repo, remote_url, branch)?
    } else {
        let remote = Repository::open(remote_url)?;
        // The fetched records are written into this repository tree by tree and
        // the refs that make them reachable move after the last one, so a
        // concurrent collection pass has to wait: see `Repository::write_guard`.
        let _records = repo.write_guard()?;
        for name in ["objects", "symbols", "commits", "packs"] {
            copy_tree(&remote.dir().join(name), &repo.dir().join(name))?;
        }
        // The trees were copied by hand, so no store saw the records arrive: a
        // listing computed before this transfer would otherwise stay the answer for
        // this repository (`Repository::records_changed`).
        repo.records_changed()?;
        // A local remote is copied tree by tree, so every branch it names has all of
        // its records here either way - also the branch a caller asked for with
        // `branch`: what a checkout of any branch starts from is the ref, so the refs of
        // the whole branch set are pointed.
        // One read of the branch set, not one per name: a listing of a repository being
        // written is read as the branches it has ([`Repository::branch_refs`]), and the
        // refs below are pointed from the same read.
        //
        // Read under the lock that also covers writing them, so a transfer that reads a
        // newer branch set is applied after this one and not under it
        // (`Repository::lock_remote_refs`).
        //
        // What may be pointed is decided by the same rule as over HTTP and SSH
        // ([`point_at_listing`]): the copy is a transfer that carried every name (the
        // trees are here), and the listing it applies is the ref listing it just read, so
        // the one thing left to check is that the commit record of each tip is here. It
        // is not always: `copy_tree` copies the record trees one after another and is not
        // atomic, so a copy that was killed left a remote - or this repository from an
        // earlier transfer - with a branch whose commit record is missing. Pointing the
        // ref at it anyway made `fetch` succeed and the failure appear later, in `pull`
        // or `checkout`, which is the state `publish_and_point_at` rules out; such a
        // branch is now left where it is and named in `stale`, so `complete_refs` takes
        // it again or reports it.
        let held = repo.lock_remote_refs()?;
        let listing = remote.branch_refs()?;
        let stale = point_at_listing(repo, &listing, &listing, None, true)?;
        drop(held);
        // One merge rule for every transport: a comment both sides have keeps the
        // state written last, so a local resolve/clear that has not been pushed yet
        // is not reverted by the fetch, and a resolution another workspace wrote is
        // carried in here (`Repository::import_comments`).
        repo.import_comments(&remote.export_comments()?, true)?;
        FetchTransfer {
            source: None,
            downloaded: true,
            stale,
            scoped: false,
            refs: listing,
        }
    };
    if transfer.downloaded {
        repack_quiet(repo, "fetch");
    }
    Ok(transfer)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PullOutcome {
    Normal,
    /// The current branch was reset to the remote tip. Local work is preserved
    /// on `backup`; the caller should reapply it manually and commit.
    ManualRebase {
        backup: String,
        /// Qnames that differ between the common ancestor and the local tip.
        local_changes: Vec<String>,
    },
}

fn local_snapshot_changes(
    repo: &Repository,
    local: CommitHash,
    remote: CommitHash,
) -> Result<Vec<String>> {
    let base = repo
        .common_ancestor(local, remote)?
        .context("local and remote have no common ancestor")?;
    let base = Snapshot::from_entries(repo.read_commit(base)?.objects);
    let local = Snapshot::from_entries(repo.read_commit(local)?.objects);
    let mut qnames = BTreeSet::new();
    qnames.extend(base.entries().iter().map(|(qname, _)| *qname));
    qnames.extend(local.entries().iter().map(|(qname, _)| *qname));
    let root = SymbolHash::of("root");
    let mut changes = Vec::new();
    for qname in qnames {
        if qname == root || base.get(qname) == local.get(qname) {
            continue;
        }
        changes.push(repo.resolve(qname).unwrap_or_else(|_| qname.to_hex()));
    }
    Ok(changes)
}

pub fn pull(repo: &Repository, rebase: bool, manual: bool) -> Result<PullOutcome> {
    if manual && !rebase {
        bail!("--manual requires --rebase");
    }
    let head = repo.head_snapshot()?;
    if repo.index_snapshot()?.as_ref() != &head || repo.worktree_snapshot()?.as_ref() != &head {
        bail!("index or worktree has local changes; commit or reset first");
    }
    let branch = repo.current_branch()?;
    let progress = Progress::new("pull (fetch)");
    // The fetch merges the remote comment snapshot instead of installing it, so a
    // resolve/clear that has not been pushed yet survives the pull, and one another
    // workspace wrote comes in with it ([`Repository::import_comments`]).
    //
    // What follows reads `refs/remotes/origin/<branch>` as the remote's tip, and a
    // transfer that left the branch where it was has not read one: the ref is then the
    // value an earlier transfer wrote, and "equal to the local head", "ancestor of it"
    // and "descendant of it" all decide about a commit the remote is not at any more
    // ([`transfer_carrying`]).
    transfer_carrying(repo, &branch, "pull")?;
    progress.set_phase("pull (rebase)");
    let local_head = read_ref_file(repo.dir(), &format!("refs/heads/{branch}"))?;
    let Some(remote_head) = repo.ref_hash(&format!("refs/remotes/origin/{branch}"))? else {
        // A new local branch has no remote counterpart yet; the later push
        // creates it.
        return Ok(PullOutcome::Normal);
    };
    if local_head == remote_head {
        return Ok(PullOutcome::Normal);
    }
    if rebase {
        if manual {
            if repo.is_ancestor(remote_head, local_head)? {
                return Ok(PullOutcome::Normal);
            }
            if repo.is_ancestor(local_head, remote_head)? {
                repo.set_ref(&format!("refs/heads/{branch}"), remote_head)?;
                repo.adopt_commit(remote_head)?;
                return Ok(PullOutcome::Normal);
            }
            let seconds = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_secs())
                .unwrap_or_default();
            let local_changes = local_snapshot_changes(repo, local_head, remote_head)?;
            let backup = format!("rebase-backup/{branch}-{seconds}");
            repo.branch_create(&backup)?;
            repo.set_ref(&format!("refs/heads/{branch}"), remote_head)?;
            repo.adopt_commit(remote_head)?;
            repack_quiet(repo, "manual rebase");
            return Ok(PullOutcome::ManualRebase {
                backup,
                local_changes,
            });
        }
        repo.rebase_onto(remote_head)?;
        repack_quiet(repo, "pull --rebase");
        return Ok(PullOutcome::Normal);
    }
    if repo.is_ancestor(remote_head, local_head)? {
        // Local has commits the remote does not have yet. Keep them; a later
        // push will fast-forward the remote.
        return Ok(PullOutcome::Normal);
    }
    if !repo.is_ancestor(local_head, remote_head)? {
        bail!(
            "local branch {branch} and origin/{branch} have diverged; \
             rebase or reset before pulling"
        );
    }
    repo.set_ref(&format!("refs/heads/{branch}"), remote_head)?;
    repo.adopt_commit(remote_head)?;
    Ok(PullOutcome::Normal)
}

/// Fetch and move the current branch to the remote tip, discarding the local
/// branch commit, index and worktree.
///
/// "The remote does not have this branch" is an answer, not a failed read: the
/// fetch drops the remote-tracking ref of every branch the remote's ref listing no
/// longer names ([`prune_remote_refs`]), because Foundry deletes a branch after
/// every merge, so a `pull --discard` on such a branch finds no
/// `refs/remotes/origin/<branch>` at all. There is then no remote state to discard
/// the local branch for - the branch exists only here - so nothing is moved, and the
/// answer says which branch it was and that it is the remote that does not have it.
///
/// Reading the ref as one that must exist would instead fail after `fetch` already
/// changed the repository, with an error that says a ref is missing and not that
/// the branch is gone.
///
/// That answer is still a failure and not a second kind of success: the exit code of
/// `arche pull --discard` is how its caller knows the workspace is at the remote again
/// (`agent-runtime::arche_prepare::pull_before_work` runs it as the last resort for a
/// workspace `pull --rebase` could not bring there), and a command that exits 0 after
/// doing nothing hands it a workspace that is still on the local branch commit, index
/// and worktree changes. The caller is the one that can decide what to do with "the
/// remote does not have the branch" - create it again or report it - so it is told,
/// rather than being told the discard happened.
///
/// "The remote names this branch, and the transfer did not carry it" is a third
/// answer, and the one that has to be told apart: a ref is only pointed at a tip the
/// transfer carried from a listing computed from that tip
/// ([`FetchStaging::publish_and_point_at`]), so a branch that moved under the
/// transfer, and every branch of a transfer that lost a record, leave
/// `refs/remotes/origin/<branch>` at the value an earlier transfer wrote
/// ([`FetchTransfer::stale`]). Resetting the local branch, index and worktree to that
/// value would throw the local commits away and land on a commit the remote is not
/// at any more, without saying anything - so this command fails instead, and says
/// what to run again. Nothing in the repository is moved before that decision.
///
/// The transfer is also scoped to this branch ([`transfer_carrying`]): a discard
/// reads one ref and moves one branch, so a listing of every record - whose
/// `complete` answers for the repository rather than for this branch, and whose walk
/// carries branches this command does not touch - would both judge it by the wrong
/// listing and make one branch's reset pay for the whole repository.
pub fn pull_discard(repo: &Repository) -> Result<()> {
    let branch = repo.current_branch()?;
    transfer_carrying(repo, &branch, "pull --discard")?;
    let Some(remote_head) = repo.ref_hash(&format!("refs/remotes/origin/{branch}"))? else {
        bail!(
            "pull --discard: the remote does not have branch {branch}, so there is no remote \
             tip to reset to; the local branch, index and worktree are unchanged"
        );
    };
    repo.set_ref(&format!("refs/heads/{branch}"), remote_head)?;
    repo.adopt_commit(remote_head)?;
    repack_quiet(repo, "pull --discard");
    Ok(())
}

/// The directory a clone creates, while the clone may still fail.
///
/// A clone's first action is [`Repository::clone_claiming`], which makes `.arche` under
/// an initialisation's claim and takes the clone's own lease on it
/// ([`CloneLease`]); the transfer, the branches it completes and the branches it points
/// all follow that call and can fail. Every one of those errors asks the caller to run
/// the clone again, and a rerun only works in a directory that holds no repository:
/// `init` answers `.arche already exists`, and the leftover opens as a repository
/// ([`Repository::open`]), so nothing but the clone's lease tells it apart from a clone
/// that finished. What a clone that returns an error created is therefore taken back -
/// and what a clone that was killed created is taken back by the rerun, which finds the
/// lease free and reads the directory as that clone's leftover ([`CloneLease`]).
///
/// What it created is what it made itself, told by the two steps that make it: the
/// root ([`Self::claim_root`]) and the claim on `.arche` ([`Self::claimed`]), each of
/// them one atomic `create_dir` rather than a look at the directory before the clone
/// runs. A clone is not alone in a directory - `arche clone` twice, an `arche init`, or
/// a retry a preparer started next to a hand-run clone - and a look is an answer the
/// other process invalidates by making the repository in between, after which the
/// cleanup of the one that failed would remove the directory the one that is still
/// running is writing into.
///
/// A build that fails *inside* `clone_claiming` - the skeleton or the bootstrap commit
/// cannot be written - is taken back by that call's own claim, so there is nothing here
/// to record for it: this guard only holds what a *finished* build left behind when a
/// later step of the clone failed.
struct CloneCleanup {
    /// The `.arche` directory, once this clone is the one that made it.
    dir: Option<PathBuf>,
    /// The root, when the clone made that too.
    root: Option<PathBuf>,
}

impl CloneCleanup {
    /// Nothing made yet: only [`Self::claim_root`] and [`Self::claimed`] say a
    /// directory is this clone's to remove.
    fn new() -> Self {
        Self {
            dir: None,
            root: None,
        }
    }

    /// Make the target directory, when it is not there yet.
    ///
    /// `create_dir` answers "is this directory mine" in one step, so a root another
    /// clone made is never removed here. A nested target whose parents are missing is
    /// left to `init_claiming` and is not a root this clone then removes.
    fn claim_root(&mut self, path: &Path) -> Result<()> {
        match fs::create_dir(path) {
            Ok(()) => self.root = Some(path.to_path_buf()),
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::AlreadyExists | std::io::ErrorKind::NotFound
                ) => {}
            Err(error) => {
                return Err(error).with_context(|| format!("create {}", path.display()));
            }
        }
        Ok(())
    }

    /// The `.arche` directory the clone's own claim made.
    ///
    /// Reaching this is the answer "the claim this clone made is a finished
    /// repository": a claim `clone_claiming` could not fill was taken back before it
    /// returned. A claim the clone filled may have been the `.arche` a killed
    /// initialisation or a killed clone left - `clone_claiming` takes that leftover
    /// over rather than answering `already exists` - and it is the clone's to remove
    /// for the same reason: nobody else owns it.
    fn claimed(&mut self, path: &Path) {
        self.dir = Some(path.join(ARCHE_DIR));
    }

    /// Keeps what the clone created: it finished.
    fn keep(mut self) {
        self.dir = None;
        self.root = None;
    }
}

impl Drop for CloneCleanup {
    fn drop(&mut self) {
        // The root goes whether or not this clone made `.arche`: a clone that failed to
        // claim `.arche` still made the root it was to build in, and leaving that behind
        // is exactly the leftover the rerun has to get past. `remove_dir` only removes a
        // directory that is empty, so a root another process has since put a repository
        // in is left alone.
        if let Some(dir) = self.dir.take() {
            // The clone's own error is the one the caller reads: a directory that cannot
            // be removed leaves what a failed clone left before this guard existed.
            let _ = fs::remove_dir_all(&dir);
        }
        if let Some(root) = self.root.take() {
            let _ = fs::remove_dir(&root);
        }
    }
}

pub fn clone_from(
    remote_path: &str,
    dir: impl AsRef<Path>,
    branch: Option<&str>,
) -> Result<Repository> {
    let path = dir.as_ref().to_path_buf();
    // Whatever this clone creates under `path` is dropped again unless it finishes:
    // the directory it makes is not a repository anyone can use, and the error paths
    // below tell the caller to run the same clone again.
    let mut created = CloneCleanup::new();
    if is_http(remote_path) || is_ssh(remote_path) {
        created.claim_root(&path)?;
        // The clone's claim on the directory it makes, and nothing less: a `.arche`
        // that is already there is somebody else's (another clone, an `arche init`),
        // and this clone has nothing to build it around - except the leftovers of an
        // initialisation or a clone that was killed, which `clone_claiming` fills (a
        // free claim) or takes back (a clone lease no clone holds any more).
        let Some((repo, lease)) = Repository::clone_claiming(&path, None)? else {
            bail!("{} already exists", path.join(ARCHE_DIR).display());
        };
        created.claimed(&path);
        repo.set_remote(remote_path)?;
        let repo = Repository::open(&path)?;
        // The branch this clone is to be built around: a remote that does not name it
        // has nothing to build, and that is not a transfer to take again.
        let transfer = if is_http(remote_path) {
            http_fetch(&repo, remote_path, None)?
        } else {
            ssh_fetch(&repo, remote_path, None)?
        };
        if let Some(source) = transfer.source.clone() {
            repo.set_source_url(&source)?;
        }
        if let Some(branch) = branch
            && !transfer.refs.iter().any(|(name, _)| name == branch)
        {
            bail!("remote branch {branch} not found");
        }
        if branch.is_none() && transfer.refs.is_empty() {
            bail!("remote has no branches");
        }
        // The transfer is the listing of every record, so it named every branch the
        // remote had and pointed a ref only at the ones it carried. The others are taken
        // again here, before this repository is built around those refs - and so is every
        // branch the remote created while one of them was being repaired: a branch left
        // behind has no `refs/remotes/origin/<branch>` and is not in `remote_branches`,
        // and nothing in a fresh directory tells that apart from a branch the remote does
        // not have - a `checkout` of it would then say "branch <name> does not exist"
        // about a branch the remote has, and only another `arche fetch` would correct it.
        // A clone, unlike a fetch, is over at that point.
        complete_every_branch(&repo, "clone", transfer)?;
        // The branches the refs name now, after the transfers completed them: every one
        // of them is the remote's tip, which is what the local branches are pointed at.
        let branches = repo.remote_branches()?;
        let wanted = match branch {
            Some(branch) => branches.iter().find(|(name, _)| name == branch),
            None => branches.first(),
        };
        let Some((branch, hash)) = wanted.map(|(name, hash)| (name.clone(), *hash)) else {
            match branch {
                Some(branch) => bail!(
                    "clone: the remote stopped naming branch {branch} while the clone ran; \
                     run `arche clone` again"
                ),
                None => bail!(
                    "clone: the remote stopped naming every branch while the clone ran; \
                     run `arche clone` again"
                ),
            }
        };
        // Repository::init creates a bootstrap main branch. Point every local
        // branch at the remote commit so a subsequent push does not send a
        // stale, non-fast-forward branch.
        for (name, remote_hash) in &branches {
            repo.set_ref(&format!("refs/heads/{name}"), *remote_hash)?;
        }
        repo.set_ref(&format!("refs/heads/{branch}"), hash)?;
        repo.set_ref(&format!("refs/remotes/origin/{branch}"), hash)?;
        repo.set_head(&branch)?;
        repo.adopt_commit(hash)?;
        repack_quiet(&repo, "clone");
        let cloned = Repository::open(&path)?;
        // The repository it published is the one that stays: the lease says the clone
        // finished before it is taken down, so no rerun reads this directory as the
        // leftover of a clone that was killed ([`CloneLease::finish`]).
        lease.finish();
        created.keep();
        return Ok(cloned);
    }

    let remote = Repository::open(remote_path)?;
    let branch = branch.unwrap_or(&remote.current_branch()?).to_owned();
    // `branch` names `refs/heads/{branch}` below, and it comes from the command
    // line or from the other repository's HEAD.
    validate_branch_name(&branch)?;
    // The branch is one ref of the other repository, and a branch it does not have is
    // the mistake a clone is most often run with: read here, before the directory is
    // made, so that answer has nothing to undo.
    let remote_head = read_ref_file(remote.dir(), &format!("refs/heads/{branch}"))?;
    created.claim_root(&path)?;
    // The same claim as in the transport branch: the `.arche` this clone removes if it
    // fails is the one its own claim made - a filled leftover of a killed
    // initialisation included, which is nobody else's - and the clone's lease covers
    // the copy below, the longest step here and the one a kill leaves a repository
    // without the remote's refs in.
    let Some((repo, lease)) = Repository::clone_claiming(&path, remote.source_url())? else {
        bail!("{} already exists", path.join(ARCHE_DIR).display());
    };
    created.claimed(&path);
    // Same window as a fetch: the trees are copied before the refs and the
    // index/worktree that make the records reachable are published.
    let _records = repo.write_guard()?;
    for name in ["objects", "symbols", "commits", "packs"] {
        copy_tree(&remote.dir().join(name), &repo.dir().join(name))?;
    }
    // Copied by hand, so the record set of this repository changed without a store
    // writing anything: see [`Repository::records_changed`].
    repo.records_changed()?;
    // Every branch of the remote repository, as the transport branch gets them from a
    // transfer that carried every name: `copy_tree` carried every record tree, so a branch
    // left out here is one this repository has the commits of but does not name - no
    // `refs/heads`, no `refs/remotes/origin/<branch>` - which makes `arche checkout` say
    // "branch <name> does not exist" about a branch the remote has, and makes the
    // `refs/remotes/origin/<branch>` check an agent's preparation makes answer that the
    // remote does not have it. The one rule for what a ref may name holds here too
    // ([`point_at_listing`]): a branch is pointed at only when its commit record is here.
    for (name, hash) in remote.branch_refs()? {
        if !repo.has_record(PackKind::Commit, hash.0)? {
            continue;
        }
        repo.set_ref(&format!("refs/heads/{name}"), hash)?;
        repo.set_ref(&format!("refs/remotes/origin/{name}"), hash)?;
    }
    // The branch this clone was asked for is read before the copy, so its tip is the one
    // the listing above may have moved past since: it is what the caller asked for.
    repo.set_ref(&format!("refs/heads/{branch}"), remote_head)?;
    repo.set_ref(&format!("refs/remotes/origin/{branch}"), remote_head)?;
    repo.import_comments(&remote.export_comments()?, true)?;
    if branch != "main" {
        repo.set_head(&branch)?;
    }
    repo.adopt_commit(remote_head)?;
    repo.set_remote(remote_path)?;
    repack_quiet(&repo, "clone");
    let cloned = Repository::open(&path)?;
    // The repository it published is the one that stays, as in the transport branch.
    lease.finish();
    created.keep();
    Ok(cloned)
}

/// The error a failed push reports, as one rule for both transports.
///
/// Both ends answer a refused push with the server's own text, and the one judgement
/// made on it is the hint for a branch that moved under the push: the ref a client
/// compares against is the one another client changed, and the fix is to pull and push
/// again. That text is the same over HTTP and over SSH, so it is turned into an error
/// in one place instead of in each transport - the two copies had already drifted
/// into different prefixes and would drift again.
fn push_failure(context: String, answer: &str) -> anyhow::Error {
    if answer.contains("ref refs/heads/") && answer.contains("changed") {
        anyhow::anyhow!("{context}{answer}\nremote branch changed; run `arche pull` and push again")
    } else {
        anyhow::anyhow!("{context}{answer}")
    }
}

fn http_push(repo: &Repository, url: &str, force: bool) -> Result<()> {
    let bundle = build_push_bundle(repo, force)?;
    let body = encode_bundle(&bundle);
    let base = url.trim_end_matches('/');
    let response = http_client()
        .post(format!("{base}/push"))
        .body(body)
        .send()?;
    if !response.status().is_success() {
        let status = response.status();
        // The body of a failed push is the other end's text, kept only for the message
        // below, and it is bounded like every other body read here: `Response::text`
        // runs to EOF, so the peer would decide how much this process holds, and an
        // allocation failure aborts after the push has already been sent. A body over
        // the bound, or one that is not text, costs its detail, not the diagnosis.
        let body = read_http_text(response, MAX_ERROR_BODY, "push").unwrap_or_default();
        return Err(push_failure(format!("push: HTTP {status}: "), body.trim()));
    }
    // The branch has landed, so what this workspace reads as the remote tip is now
    // this bundle's `new` - including when the comments below fail, which says nothing
    // about the branch ([`record_pushed_refs`]).
    record_pushed_refs(repo, &bundle)?;
    let comments = http_client()
        .put(format!("{base}/comments"))
        .body(repo.export_comments()?)
        .send()?;
    if !comments.status().is_success() {
        bail!("push comments: HTTP {}", comments.status());
    }
    // The server's answer assigns the ids; merging it keeps a comment added - and a
    // `resolve`/`clear` written - while the push was in flight, which the whole-table
    // replacement this used to be would have dropped from both sides.
    repo.import_comments(&read_http_body(comments, "push comments")?, true)?;
    Ok(())
}

fn build_push_bundle(repo: &Repository, force: bool) -> Result<PushBundle> {
    // Push only the branch this checkout is actually publishing. Local
    // branches for other tasks may be stale; they are not part of this push.
    let branch = repo.current_branch()?;
    let new = repo
        .ref_hash(&format!("refs/heads/{branch}"))?
        .unwrap_or(CommitHash::ZERO);
    let expected = repo
        .ref_hash(&format!("refs/remotes/origin/{branch}"))?
        .unwrap_or(CommitHash::ZERO);
    let mut refs = Vec::new();
    if force || new != expected {
        refs.push(RefCommand {
            branch,
            expected,
            new,
            force,
        });
    }
    if refs.is_empty() {
        // Nothing to publish on the branch; only comments may need syncing.
        return Ok(PushBundle {
            records: Vec::new(),
            refs,
        });
    }

    // Send only commits and objects reachable from the pushed commit. The
    // remote already has everything up to `expected`, so stop there. Symbols
    // are small and shared across branches; send them all.
    let mut commits = HashSet::new();
    let mut objects = HashSet::new();
    let mut cursor = Some(new);
    while let Some(hash) = cursor {
        if hash.is_zero() || hash == expected || !commits.insert(hash) {
            break;
        }
        let commit = repo.read_commit(hash)?;
        objects.insert(commit.root);
        for (_, object) in &commit.objects {
            objects.insert(*object);
        }
        cursor = commit.parent;
    }

    // What is sent is read record by record, by name. A record is content addressed, and
    // `Repository::record_bytes` serves it through that name whether it is loose or
    // inside a pack, so the cost of a push is the difference it carries - the commits
    // and objects above - and not the size of the repository. Listing the record trees
    // and decoding every pack to filter it afterwards (what this did before) read the
    // whole record set on every push: `repack_quiet` puts it in one pack after the first
    // push, so each push read that pack end to end and decoded every record in it,
    // holding the pack and its decoded records at once, to send a few of them.
    let mut records = Vec::new();
    for hash in &commits {
        records.push(push_record(
            repo,
            &relative_record("commits", hash.0),
            PackKind::Commit,
            hash.0,
        )?);
    }
    for hash in &objects {
        records.push(push_record(
            repo,
            &relative_record("objects", hash.0),
            PackKind::Object,
            hash.0,
        )?);
    }
    // The symbols are the one part of a listing that no branch reaches, and the whole
    // set is sent: it is one answer per record set ([`Repository::symbol_record_listing`]),
    // not one walk of the symbol store per push.
    for relative in repo.symbol_record_listing()?.iter() {
        let name = relative.rsplit('/').next().unwrap_or_default();
        let hash = SymbolHash::from_hex(name)?;
        records.push(push_record(repo, relative, PackKind::Symbol, hash.0)?);
    }
    Ok(PushBundle { records, refs })
}

/// One record of a push, read under the path a listing names it at.
///
/// The bytes come from [`Repository::record_bytes`], which serves a loose record and one
/// inside a pack through the same name, so what a push holds is what it sends. An object
/// travels as the payload its pack record holds: `bundle_record` on the server puts the
/// `DSO2` prefix its loose file is stored with back on.
fn push_record(
    repo: &Repository,
    relative: &str,
    kind: PackKind,
    hash: Hash32,
) -> Result<PackRecord> {
    let bytes = repo
        .record_bytes(relative)?
        .with_context(|| format!("record {relative} is listed but cannot be read"))?;
    let payload = if kind == PackKind::Object && bytes.starts_with(b"DSO2") {
        bytes[4..].to_vec()
    } else {
        bytes
    };
    Ok(PackRecord {
        kind,
        hash,
        payload,
    })
}

/// Record the tips a push left on the remote as this workspace's remote-tracking refs.
///
/// `refs/remotes/origin/<branch>` is not only what a `checkout` of a branch this
/// repository has not worked on starts from: it is also the value a push sends as the
/// branch's `expected` ([`build_push_bundle`]), which the remote compares strictly. It
/// was written by clone/fetch/pull alone, so a push left it at the tip the branch had
/// *before* that push - and the branch's own move then looked like a move by another
/// client: the next push in the same workspace sent that stale value as `expected` and
/// was refused with `ref ... changed`, which the answer tells to repair with a
/// `pull` that only helps because the fetch it runs writes this ref. Two pushes with
/// no fetch between them are the normal case for one Foundry workspace (a review round
/// pushes once per stage), and a push whose branch landed but whose comment step failed
/// could not be retried at all.
///
/// What a push knows is exactly this: the remote applies the bundle's ref commands in
/// one transaction, so a non-2xx answer means none of them landed and a success means
/// the branch is at that command's `new`. The caller therefore records it as soon as
/// the branch has landed, and not after the comments.
///
/// The write is one step with the listing a transfer applies, so it takes
/// [`Repository::lock_remote_refs`] like [`FetchStaging::publish_and_point_at`] does: a
/// transfer holds that lock from reading the remote's branch set to writing the refs it
/// implies (including the prune of the branches it does not name), so a tip recorded
/// outside it can be overwritten with the value the listing had before this push, or
/// pruned as if the remote did not have the branch - which is the stale `expected` this
/// function exists to remove.
fn record_pushed_refs(repo: &Repository, bundle: &PushBundle) -> Result<()> {
    let _remotes = repo.lock_remote_refs()?;
    for command in &bundle.refs {
        record_pushed_branch_locked(repo, &command.branch, command.new)?;
    }
    Ok(())
}

/// Record one branch a push just published ([`record_pushed_refs`]). The local
/// transport does not build a bundle - it copies the record trees and moves the ref
/// itself - but the tip it leaves on the remote is the same fact, recorded under the
/// same lock.
fn record_pushed_branch(repo: &Repository, branch: &str, tip: CommitHash) -> Result<()> {
    let _remotes = repo.lock_remote_refs()?;
    record_pushed_branch_locked(repo, branch, tip)
}

/// [`record_pushed_branch`] with the remote-ref lock already held.
fn record_pushed_branch_locked(repo: &Repository, branch: &str, tip: CommitHash) -> Result<()> {
    repo.set_ref(&format!("refs/remotes/origin/{branch}"), tip)
}

/// Whether the remote's ref listing names the branch this transfer was asked for.
///
/// A transfer that carries one branch needs nothing when the remote does not name
/// that branch at all: a branch that was created locally and never pushed has no
/// records on the remote to carry, and asking for its listing is what used to turn
/// such a `pull` into a transfer of the whole repository.
///
/// When the branch is named, the transfer takes its listing and asks for the names
/// it does not have - that walk *is* the judgement, and it is the only one that
/// answers for what the remote lists: the listing names every commit of the parent
/// chain and every object of every one of their snapshots, so a name this
/// repository cannot serve - a record an ancestor lost - is a name the walk asks
/// for, and a branch that is already all here costs one stat per listed name and no
/// request. Deciding it beforehand by walking the history and reading every commit's
/// snapshot answers the same question with more work (a commit decode plus two
/// lookups per entry, entries repeated across commits, all of it before the listing
/// exists), and it put that work on every `pull`.
fn branch_named_by_the_remote(branch: Option<&str>, refs: &[(String, CommitHash)]) -> bool {
    let Some(branch) = branch else {
        return true;
    };
    refs.iter().any(|(name, _)| name == branch)
}

/// How many fresh listings one transfer may take after names it was given turned
/// out to be gone.
///
/// A listing and the records it names are read at two moments, and both things
/// that move records change the names: a repack writes a new pack and removes the
/// old file, and a collection pass (`Repository::gc`) removes the records no ref
/// and no table reaches, loose ones and entries inside a pack alike. A name the
/// remote no longer holds when it is asked for is therefore not a failed transfer
/// (what the pass collects is by definition not needed to point a ref), and the
/// listing taken again names what is left.
///
/// The count is of listings taken, not of names lost: a pass collects a set of
/// records at once - the commits of a deleted branch, the objects of their
/// snapshots, the qnames only they name - and every one of them was in the listing
/// that came before it. One fresh listing answers for all of them, so a transfer
/// that loses a batch costs one re-listing; charging each lost name would fail a
/// transfer whose only problem was a pass that ran while it was reading.
///
/// The budget exists so a remote whose records keep disappearing under the
/// transfer cannot turn a fetch into a loop: it may take the listing again this
/// many times, and a transfer that still has names the remote says it does not
/// have after that fails. The same number of pages is not a limit on what a
/// repository may hold: a page carries [`arche_core::protocol::LISTING_PAGE_BYTES`]
/// of names, and a pass that outlasts this many walks of the listing across a
/// whole transfer is not one a transfer can follow.
///
/// It is also what bounds the two other things a transfer may take again: a
/// branch-scoped walk whose branch moved under it ([`listing_branch_moved`]), which
/// then ends without pointing a ref rather than failing - a branch another client is
/// pushing to is a normal state of a shared repository, not an unreadable answer -
/// and the transfers a caller takes on its own behalf ([`complete_refs`]): the ones
/// [`complete_every_branch`] takes for every branch a transfer left or skipped, and
/// the ones [`transfer_carrying`] takes for the branch a caller is about to read a
/// ref for ([`FetchTransfer::stale`], [`FetchTransfer::refs`]). It is per branch a
/// repair costs, and per walk of the listing of every record when the remote has no
/// branch-scoped one. It is not charged for a branch the remote gained while the
/// repairs ran: a branch is one transfer of that branch, and the budget is what one
/// branch may cost, not how many branches a remote written to by other clients has.
/// Those callers are the only place that can ask again, because they are the ones
/// that know which branch their answer is about. Per branch is not a bound on the pass
/// itself - its work list is the ref listing the remote answers with, and a remote that
/// keeps naming branches extends it - so the pass has [`MAX_COMPLETION_GROWTH`].
const MAX_RELISTS: usize = 4;

/// How many branches a completion pass may take beyond the ones its first listing named.
///
/// The pass takes the first branch a fresh ref listing names that this repository's refs
/// do not, and its work list is always the listing the last transfer read. A budget per
/// branch ([`MAX_RELISTS`]) is therefore not a budget for the pass: a remote that names
/// one more branch on every answer - a `serve` whose refs are recomputed per request, a
/// third-party implementation, or a shared remote whose other clients keep creating
/// branches - extends that list faster than the pass retires it, and the pass never
/// returns. Each transfer it takes is a ref listing, the listing of a branch, its records
/// and the pointing of a ref, not a cheap check, so that is a remote deciding how long
/// `fetch` / `clone` runs: `fetch` is a step of every Foundry prepare, and a `clone` that
/// never returns also never drops [`CloneCleanup`], the only thing that reclaims the
/// directory it made.
///
/// What the pass is given is the branches its first ref listing named, and each of those
/// may be a transfer of its own: a transfer that could not carry every name marks every
/// branch of its listing as left ([`FetchStaging::publish_and_point_at`]), so one pass can
/// have to repair the whole branch set. This is how many branches it may take *beyond*
/// those: the ones that are created or moved while it repairs the others. A shared remote
/// gains branches under a pass - Foundry creates one per task - and each of them is one
/// more transfer of that pass, so the allowance is many times the branches that appear
/// under one pass in practice; a remote that keeps naming more than this is not a busy
/// remote but one that will not settle.
///
/// A pass that reaches it ends with an error naming the branches that are still not the
/// remote's ([`completion_out_of_transfers`]) instead of running for ever: what is left
/// there is a ref an earlier transfer wrote, or none at all, and neither is what the caller
/// would read it as. Running it again starts from a ref listing that no longer names what a
/// collection pass removed, so a pass that ran out because of a pass of `gc` under it
/// converges on the next try.
const MAX_COMPLETION_GROWTH: usize = 32;

/// How many pages one record listing may have.
///
/// A page is bounded, but how many of them a listing has is the remote's answer as
/// well: the transfer asks for the page the last one named, so a remote that keeps
/// answering "there is more" - an older version, a third-party implementation of
/// `?after=`/`PAGELIST`, a buggy `serve` - would otherwise decide how long a
/// `fetch`, `pull` or `clone` runs, and the transfer would never return. Like
/// [`MAX_RELISTS`], the budget is not a limit on the repositories a remote may
/// hold: a page carries up to `LISTING_PAGE_BYTES` of names, so this many pages is
/// far more names than a repository of records has, and it is only reached by a
/// remote that does not end its listing.
const MAX_LISTING_PAGES: usize = 1024;

/// The largest body the client accepts from the other end.
///
/// Every framed answer declares its length - `OK <len>` on stdio, a
/// `Content-Length` over HTTP - and that length belongs to the other end: a
/// server whose framing is buggy, an older version, a proxy that rewrites a
/// response or a corrupted stream can name an amount unrelated to the bytes that
/// follow. The declared number must not become an allocation before it is
/// bounded: over-allocating either waits for bytes that never come, or fails the
/// allocation, and an allocation failure in Rust aborts the process - no error is
/// returned, so `FetchStaging::drop` never runs and the staging area and its
/// lease stay behind until a later `sweep_incoming`.
///
/// The limit is the one the server puts on a request body
/// (`MAX_REQUEST_BODY`), because one push bundle is the largest thing the two
/// sides exchange.
const MAX_RESPONSE_BODY: usize = 128 * 1024 * 1024;

/// Most bytes one record or branch name in a listing may occupy.
///
/// A recorded name is a hash and a fanout directory - under a hundred bytes - and
/// a branch name is bounded by [`validate_branch_name`] and the ref path it
/// becomes. The limit is what keeps one line from deciding how much memory the
/// client holds while it reads a listing; a longer line is a peer that is not
/// speaking the protocol, not a name to carry.
const MAX_LISTED_NAME: usize = 4 * 1024;

/// Most bytes one listing answer may carry.
///
/// A listing names every record the remote can serve, so how long it is belongs to
/// the remote's repository: a clone of a big repository lists more names than a
/// small one. This is therefore not a limit on the repositories a remote may hold -
/// a server answers one page of a listing at a time, each bounded by
/// [`arche_core::protocol::LISTING_PAGE_BYTES`], and the transfer fetches the
/// records of a page before asking for the next. What is bounded here is one
/// answer: a page, or the whole listing from a server that does not page.
///
/// The answer comes from the other end, and this process holds it before it fetches
/// the first record of it, so an answer over this is refused instead of being read
/// into memory - an allocation failure in Rust aborts, no error is returned, and
/// [`FetchStaging::drop`] never runs.
const MAX_LISTING_BODY: usize = 64 * 1024 * 1024;

/// Most bytes the remote's source URL may occupy.
const MAX_SOURCE_BODY: usize = 64 * 1024;

/// Most bytes of the answer that reports a failed request that the client keeps.
///
/// The body of a non-2xx answer is the other end's text: it is kept only for the
/// message the caller reads (a failed push reports it, and looks in it for the answer
/// about a branch that changed). It is bounded like every other body read here, because
/// a body read without a bound runs to EOF and the peer would decide how much this
/// process holds - an allocation failure in Rust aborts, which for a push is a process
/// that dies after the ref update was already sent.
const MAX_ERROR_BODY: usize = 64 * 1024;

/// Read the body declared by an `OK <len>` line.
///
/// `declared` is the other end's number, so it is bounded before it is turned
/// into an allocation; the device then has to deliver all of it, because the
/// declared length frames everything the session reads after the body.
fn read_ssh_declared(stdout: &mut impl Read, declared: &str, what: &str) -> Result<Vec<u8>> {
    let len: usize = declared
        .trim()
        .parse()
        .with_context(|| format!("{what}: invalid byte count {declared:?}"))?;
    if len > MAX_RESPONSE_BODY {
        bail!("{what}: declared {len} bytes, more than {MAX_RESPONSE_BODY}");
    }
    let mut bytes = vec![0u8; len];
    stdout
        .read_exact(&mut bytes)
        .with_context(|| format!("{what}: expected {len} bytes"))?;
    Ok(bytes)
}

/// Read an HTTP response body, bounding what the response declares as well as
/// what it actually delivers.
///
/// `take` is what bounds a response whose declared length is missing or wrong:
/// the bytes that arrive are counted, and a body over the limit is refused
/// instead of being read into memory.
fn read_http_body(response: reqwest::blocking::Response, what: &str) -> Result<Vec<u8>> {
    read_http_body_at_most(response, MAX_RESPONSE_BODY, what)
}

/// Read an HTTP response body that may not exceed `limit` bytes.
fn read_http_body_at_most(
    response: reqwest::blocking::Response,
    limit: usize,
    what: &str,
) -> Result<Vec<u8>> {
    if let Some(len) = response.content_length()
        && len > limit as u64
    {
        bail!("{what}: declared {len} bytes, more than {limit}");
    }
    let mut bytes = Vec::new();
    response
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("{what}: read response body"))?;
    if bytes.len() > limit {
        bail!("{what}: body is larger than {limit} bytes");
    }
    Ok(bytes)
}

/// Read an HTTP response body that is text - a listing, a source URL - within a
/// limit the caller picks for what it is.
fn read_http_text(
    response: reqwest::blocking::Response,
    limit: usize,
    what: &str,
) -> Result<String> {
    let bytes = read_http_body_at_most(response, limit, what)?;
    String::from_utf8(bytes).with_context(|| format!("{what}: body is not UTF-8"))
}

/// Read one line of a stdio listing without letting the other end decide how much
/// this process holds.
///
/// `read_line` grows its buffer until it finds a newline, so a peer that never
/// sends one - or sends a name of any length - chooses the allocation. The line
/// is read through the buffer instead, and a line over `limit` is an error: the
/// stream is out of step and what follows cannot be read as protocol.
fn read_ssh_line(stdout: &mut impl BufRead, limit: usize, what: &str) -> Result<Option<String>> {
    let mut line = Vec::new();
    loop {
        let available = stdout.fill_buf()?;
        if available.is_empty() {
            return if line.is_empty() {
                Ok(None)
            } else {
                bail!("{what}: connection closed inside a line");
            };
        }
        let (take, terminated) = match available.iter().position(|byte| *byte == b'\n') {
            Some(index) => (index + 1, true),
            None => (available.len(), false),
        };
        if line.len() + take > limit {
            bail!("{what}: line is longer than {limit} bytes");
        }
        line.extend_from_slice(&available[..take]);
        stdout.consume(take);
        if terminated {
            if line.last() == Some(&b'\n') {
                line.pop();
            }
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            return Ok(Some(String::from_utf8_lossy(&line).into_owned()));
        }
    }
}

/// Count one page against the pages one listing may have.
///
/// Running out of the budget is a failed transfer, as with [`MAX_RELISTS`]: a
/// remote that does not end its listing is one this transfer cannot finish, and a
/// transfer that stopped reading pages would end "successfully" with refs it was
/// supposed to move left where they were.
fn count_listing_page(pages: &mut usize) -> Result<()> {
    *pages += 1;
    if *pages > MAX_LISTING_PAGES {
        bail!("fetch: the listing did not end after {MAX_LISTING_PAGES} pages");
    }
    Ok(())
}

/// Where the next page of a listing starts, checked against the page just read.
///
/// The cursor is the remote's name for a place in its listing, and a listing is
/// sorted: the next cursor has to be past the one the page was asked with, or the
/// page names nothing new and the transfer would ask for it again for ever. A page
/// whose cursor does not move is therefore a peer that is not ending its listing,
/// and the transfer fails instead of following it. See [`MAX_LISTING_PAGES`].
fn next_listing_cursor(after: Option<&str>, next: Option<String>) -> Result<Option<String>> {
    let Some(cursor) = next else {
        return Ok(None);
    };
    if let Some(after) = after
        && cursor.as_str() <= after
    {
        bail!(
            "fetch: the remote answered the page after {after:?} with the cursor {cursor:?}, \
             which is not past it"
        );
    }
    Ok(Some(cursor))
}

/// The tip a ref listing names for `branch`, or `None` when it does not name the
/// branch at all.
fn listed_tip(refs: &[(String, CommitHash)], branch: &str) -> Option<CommitHash> {
    refs.iter()
        .find(|(listed, _)| listed.as_str() == branch)
        .map(|(_, hash)| *hash)
}

/// Whether the branch a record listing was scoped to moved under its walk.
///
/// A branch-scoped listing is computed from the branch's tip
/// (`Repository::branch_record_listing` names the commits the branch reaches and the
/// objects of their snapshots), and it is answered one page at a time: the client
/// asks for the names after a place in it ([`next_listing_cursor`]), and each answer
/// is computed from the remote as it is then. The pages therefore form one listing
/// only while that tip stays put. A branch rewritten under the walk (a commit that is
/// not a descendant) is listed from its new history from the next page on, and the
/// names the old history had after the place the page ended at are in no page at all:
/// never asked for, and never answered "not found" either. `complete` would then
/// say the transfer carried every name its listing gave while a ref it points at
/// cannot be served, which is exactly what it exists to rule out: see
/// [`FetchStaging::publish_and_point_at`]. Such a walk is taken again, from the tip
/// the branch has now.
///
/// The listing of every record is deliberately not compared this way, because it is
/// not computed from the refs: it is computed from the record trees
/// (`Repository::all_record_listing`) and names every record the remote holds. A branch
/// that appears or is fast-forwarded under such a walk takes nothing away from it:
/// every name the listing had is still listed, and the pages that carry them are
/// still read. The records a collection pass takes are the ones no ref reaches any
/// more, which are the records of a branch that moved away or went: the very
/// branches this transfer must not point. Comparing the refs here would restart a
/// whole walk of the repository every time another client pushed, and fail the
/// transfer once that happened often enough, for pages that are just as valid as
/// before.
fn listing_branch_moved(
    branch: &str,
    before: &[(String, CommitHash)],
    after: &[(String, CommitHash)],
) -> bool {
    listed_tip(before, branch) != listed_tip(after, branch)
}

/// Add the names of a listing page to what the transfer still has to fetch.
///
/// A name that reached this queue once in the page is never queued twice from it,
/// so a server that lists the same record twice in one page cannot make one
/// transfer fetch it twice; a name that does not reach into a record tree is
/// dropped, as in [`listed_record_paths`], because the remote chose it. A listing
/// is sorted and a page names the names after the cursor it was asked for, so a
/// name at or before `after` is one this transfer has already passed - fetched, or
/// decided it has it - and is dropped as well: a page that repeats the names of an
/// earlier page cannot make the transfer download them again. What is left is the
/// names of one page - bounded because the page that brought them is bounded - and
/// one name may not be longer than [`MAX_LISTED_NAME`].
fn extend_pending<'a>(
    pending: &mut VecDeque<String>,
    seen: &mut HashSet<String>,
    names: impl IntoIterator<Item = &'a str>,
    after: Option<&str>,
) -> Result<()> {
    for name in names {
        if !valid_record_path(name) {
            continue;
        }
        if name.len() > MAX_LISTED_NAME {
            bail!("remote listed a record name longer than {MAX_LISTED_NAME} bytes");
        }
        if let Some(after) = after
            && name <= after
        {
            continue;
        }
        if seen.insert(name.to_owned()) {
            pending.push_back(name.to_owned());
        }
    }
    Ok(())
}

/// The record paths a listing names, in the order the remote listed them.
///
/// Every name in a listing is both the URL of a record and the path that record
/// is written to, so a name that does not reach into one of the record trees is
/// dropped rather than fetched or written: a transfer stages inside `.arche`, and
/// a `..` in a name would otherwise let the other end choose the file a fetch
/// overwrites - a ref, a table, `config`, or anything outside the repository.
fn listed_record_paths(listing: &str) -> impl Iterator<Item = &str> {
    listing
        .lines()
        .map(str::trim)
        .filter(|relative| valid_record_path(relative))
}

/// What a record listing request came back with.
enum RecordListing {
    /// The names of one page of the listing, where the next page starts, and
    /// whether the listing covered a single branch.
    Names {
        listing: String,
        next: Option<String>,
        scoped: bool,
    },
    /// The remote does not have that branch: there is nothing of it to carry.
    MissingBranch,
}

/// The path of one page of the record listing, or of every record without
/// `branch`.
///
/// The branch name is the one value here that the user chose, and `&`, `=`, `#`
/// and `%` are all legal in one while meaning something in a URL: concatenated
/// into `?branch=`, `a&b` asks about the branch `a`, `feat#x` sends everything
/// after `#` as a fragment the server never reads, and `100%` is not a valid
/// encoding at all. The name is therefore percent-encoded
/// ([`arche_core::protocol::encode_query_value`]) and decoded by the server, so a
/// listing is about the branch that was asked for. The cursor needs no encoding:
/// it is a record name the remote itself put in the listing (a path of hex under
/// `objects/`, `symbols/` or `commits/`), and sending it as it came keeps a server
/// that reads `?after=` verbatim working.
fn listing_path(base: &str, branch: Option<&str>, after: Option<&str>) -> String {
    let cursor = after.unwrap_or_default();
    match branch {
        Some(branch) => format!(
            "{base}/files?branch={}&after={cursor}",
            encode_query_value(branch)
        ),
        None => format!("{base}/files?after={cursor}"),
    }
}

/// The record listing of `branch` after `after`, or of every record when it is
/// `None`.
///
/// A listing names every record the remote can serve, so it is asked for one page
/// at a time: `after` is `None` for the first page and the cursor the previous page
/// named after that ([`arche_core::protocol::LISTING_PAGE_BYTES`]).
///
/// The `scoped` value says whether the listing that came back covered one branch.
/// A server that does not know `?branch=` answers `404` for the path - the same
/// status a `404` uses for "no such branch", which is why the two answers carry
/// different bodies - and the transfer falls back to the unscoped listing, with
/// every record the repository holds. Only that one case falls back: any other
/// failure is the server saying the listing could not be served, and treating it
/// as an older server would transfer the whole repository under it.
fn http_record_listing(
    client: &reqwest::blocking::Client,
    base: &str,
    branch: Option<&str>,
    after: Option<&str>,
) -> Result<RecordListing> {
    let Some(branch) = branch else {
        let response = client.get(listing_path(base, None, after)).send()?;
        if !response.status().is_success() {
            bail!("fetch files: HTTP {}", response.status());
        }
        let listing = read_http_text(response, MAX_LISTING_BODY, "fetch files")?;
        return Ok(RecordListing::Names {
            next: listing_cursor(&listing),
            listing,
            scoped: false,
        });
    };
    let response = client.get(listing_path(base, Some(branch), after)).send()?;
    if response.status().is_success() {
        let listing = read_http_text(response, MAX_LISTING_BODY, "fetch files")?;
        return Ok(RecordListing::Names {
            next: listing_cursor(&listing),
            listing,
            scoped: true,
        });
    }
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        // The body is either the small answer about the branch or nothing at all,
        // so it is read within a limit of that size, not the record-body one.
        let body = read_http_body_at_most(response, MAX_SOURCE_BODY, "fetch files")?;
        if body == BRANCH_NOT_FOUND.as_bytes() {
            return Ok(RecordListing::MissingBranch);
        }
        // The server does not know `?branch=` at all: it answers the path as
        // unknown, without a body. Older than branch-scoped listing, and older
        // than paged listing as well - the whole listing is what it answers.
        let response = client.get(format!("{base}/files")).send()?;
        if !response.status().is_success() {
            bail!("fetch files: HTTP {}", response.status());
        }
        let listing = read_http_text(response, MAX_LISTING_BODY, "fetch files")?;
        return Ok(RecordListing::Names {
            next: None,
            listing,
            scoped: false,
        });
    }
    bail!("fetch files: HTTP {}", response.status())
}

/// What a transfer asks a transport for.
///
/// One `fetch` is read the refs, read a listing page by page, carry the records a
/// page names, read the refs again to see whether a branch moved under the walk,
/// read the source URL and the comment store, then publish the staged records and
/// point the refs. Only two of those steps talk to the other end - a page of the
/// listing, and one record - so those are what a transport provides, and everything
/// above them is [`fetch_over`].
///
/// The two protocols used to carry their own copy of the whole transfer: the paging
/// rules, the re-list budget, the "branch moved under the walk" restart and the
/// "gone, and a fresh listing still names it" judgement were written once over HTTP
/// and once over stdio, line for line. A rule fixed in one of them stayed broken in
/// the other, and neither copy could be read as "the rule".
trait Transport {
    /// The refs the remote names right now.
    fn refs(&mut self) -> Result<Vec<(String, CommitHash)>>;

    /// The record listing of `branch` after `after`, or of every record when
    /// `branch` is `None`, one page at a time.
    fn listing(&mut self, branch: Option<&str>, after: Option<&str>) -> Result<RecordListing>;

    /// The bytes of one record, or `None` when the remote answers that it does not
    /// have that name.
    ///
    /// The two "not here" answers are the transport's: a `404` over HTTP and
    /// `ERR record not found` on stdio. Anything else is an error, because a
    /// transfer that read a failed request as "the name is gone" would drop the
    /// records it carried.
    fn record(&mut self, relative: &str) -> Result<Option<Vec<u8>>>;

    /// The source URL the remote records for the repository, if any.
    fn source(&mut self) -> Result<Option<String>>;

    /// The remote's comment store, if it has one.
    fn comments(&mut self) -> Result<Option<Vec<u8>>>;

    /// End the session, before the records are published.
    fn finish(&mut self) -> Result<()> {
        Ok(())
    }
}

/// The HTTP side of a transfer.
struct HttpTransport {
    url: String,
    base: String,
    client: reqwest::blocking::Client,
}

impl HttpTransport {
    fn new(url: &str) -> Self {
        Self {
            url: url.to_owned(),
            base: url.trim_end_matches('/').to_owned(),
            client: http_client(),
        }
    }
}

impl Transport for HttpTransport {
    fn refs(&mut self) -> Result<Vec<(String, CommitHash)>> {
        remote_refs(&self.url)
    }

    fn listing(&mut self, branch: Option<&str>, after: Option<&str>) -> Result<RecordListing> {
        http_record_listing(&self.client, &self.base, branch, after)
    }

    fn record(&mut self, relative: &str) -> Result<Option<Vec<u8>>> {
        let what = format!("fetch {relative}");
        let response = self
            .client
            .get(format!("{}/files/{relative}", self.base))
            .send()?;
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !response.status().is_success() {
            bail!("{what}: HTTP {}", response.status());
        }
        Ok(Some(read_http_body(response, &what)?))
    }

    fn source(&mut self) -> Result<Option<String>> {
        http_source(&self.url)
    }

    fn comments(&mut self) -> Result<Option<Vec<u8>>> {
        let response = self.client.get(format!("{}/comments", self.base)).send()?;
        if response.status().is_success() {
            Ok(Some(read_http_body(response, "fetch comments")?))
        } else if response.status() == reqwest::StatusCode::NOT_FOUND {
            Ok(None)
        } else {
            bail!("fetch comments: HTTP {}", response.status())
        }
    }
}

/// And the entry point every caller uses for an HTTP remote.
fn http_fetch(repo: &Repository, url: &str, branch: Option<&str>) -> Result<FetchTransfer> {
    let mut transport = HttpTransport::new(url);
    fetch_over(repo, branch, &mut transport)
}

fn fetch_over(
    repo: &Repository,
    branch: Option<&str>,
    transport: &mut dyn Transport,
) -> Result<FetchTransfer> {
    // Everything that waits on the remote runs before the write guard is taken:
    // the guard is what a collection pass queues on, so it may only cover the
    // local work that has to stay together, never a transfer whose duration the
    // remote decides (see `Repository::write_guard`).
    let mut refs = transport.refs()?;
    // `branch` is the branch the caller took this transfer for, or `None` for one that
    // reads every record: the branch a caller needs is not always the checked-out one
    // ([`fetch`] takes every branch a transfer left behind again, and a Foundry
    // workspace is reset to another branch before it pulls).
    // A branch the ref listing does not name has no records here to carry; one it
    // names is listed, and the names of that listing this repository cannot serve
    // are the records the transfer asks for.
    let carry_records = branch_named_by_the_remote(branch, &refs);
    let staging = FetchStaging::new(repo)?;
    let mut downloaded = false;
    // What this transfer reads from the remote besides its records is read here:
    // the refs it applies are read last, under the lock that also covers writing
    // them ([`Repository::lock_remote_refs`]), and what waits on the remote should
    // not sit inside that step.
    let source = transport.source()?;
    let comments = transport.comments()?;
    // What the reference pointing may cover: only a branch-scoped listing keeps
    // the transfer to one branch, and a server that answered the unscoped listing
    // as a fallback handed over every record instead.
    let mut scoped = true;
    // Whether the transfer carried every name the listings gave. A record a
    // collection pass removed, or a branch the record listing no longer has, leaves
    // what a branch listing defines incomplete: see `publish_and_point_at`.
    let mut complete = true;
    // The refs the pages of the listing this transfer read were computed under: a
    // ref is pointed only at the tip this listing named for it, so a branch that
    // moved under the walk stays where it was (see `publish_and_point_at`).
    let mut anchored = refs.clone();
    // The lock the last ref listing is read under, kept until the refs it implies
    // are written: a listing and the refs written from it are one step
    // ([`Repository::lock_remote_refs`]). It is taken for the last read only, so a
    // walk taken again releases it before it starts.
    let mut remotes: Option<FileLock> = None;
    if carry_records {
        // How many fresh listings this transfer has taken after names it was given
        // turned out to be gone: one collection pass can remove a batch of records
        // at once, so the budget counts listings taken, never names lost
        // ([`MAX_RELISTS`]).
        let mut relists = 0;
        // How many times a branch-scoped walk found its branch moved under it, so
        // the listing was taken again from the tip it has now: the same bound as
        // [`MAX_RELISTS`] and for the same reason - a transfer that cannot follow a
        // remote moving under it ends without pointing, instead of looping.
        let mut restarts = 0;
        // The names the remote answered "not found" for since the listing now being
        // read was taken. The listing taken next is what says whether they are still
        // named, and it answers for all of them at once, so one collection pass
        // costs one re-listing rather than one per record it removed.
        let mut awaiting: HashSet<String> = HashSet::new();
        // A listing taken again names records this transfer already staged. Which
        // ones is answered by the staging area itself, one stat per name
        // ([`FetchStaging::holds`]): holding their names would make the transfer
        // hold everything it carried.
        //
        // Where the next page of the listing starts: `None` asks for the first
        // page, and a page that names no next one is the last of the listing.
        let mut after: Option<String> = None;
        loop {
            // The refs this walk's pages are computed under, kept for the pointing
            // decision at the end of the transfer.
            anchored.clone_from(&refs);
            // The listing read by this walk answers for every name the previous one
            // lost. One it no longer names is what a collection pass took, and it is
            // not asked for again; one it does name is a name the remote still
            // claims to have, so a 404 for it fails the transfer below.
            let mut confirming = std::mem::take(&mut awaiting);
            // How many pages of one listing this transfer has read: the remote
            // decides where a page ends, so how many pages there are has a budget of
            // its own ([`MAX_LISTING_PAGES`]).
            let mut pages = 0;
            loop {
                count_listing_page(&mut pages)?;
                let (listing, next, listed) = match transport.listing(branch, after.as_deref())? {
                    RecordListing::Names {
                        listing,
                        next,
                        scoped: listed,
                    } => (listing, next, listed),
                    // The branch is gone between the ref listing and the record
                    // listing: there is nothing of it to carry, and none of its
                    // refs can be pointed at a commit this transfer did not bring.
                    RecordListing::MissingBranch => {
                        // A branch the ref listing named was not listed, so what
                        // it defines was not carried either: the ref is only
                        // pointed at a commit this repository can serve in full
                        // (see `publish_and_point_at`).
                        complete = false;
                        (String::new(), None, scoped)
                    }
                };
                scoped = listed;
                let mut pending: VecDeque<String> = VecDeque::new();
                let mut seen: HashSet<String> = HashSet::new();
                extend_pending(
                    &mut pending,
                    &mut seen,
                    listed_record_paths(&listing),
                    after.as_deref(),
                )?;
                while let Some(relative) = pending.pop_front() {
                    // A name this listing gave: whatever the remote answers for it,
                    // this listing is not what lost it.
                    let listed_now = confirming.remove(&relative);
                    if staging.holds(&relative)? || local_record_exists(repo, &relative)? {
                        continue;
                    }
                    // The one step that talks to the other end for a record. The
                    // transport answers `None` for "the remote does not have that
                    // name" and an error for anything else, and the judgement below
                    // is the same over both protocols: a name from the listing can
                    // be gone by the time it is asked for (a repack replaces the
                    // pack that held it, a collection pass removes what no ref and
                    // no table reaches), and only that answer may be followed with a
                    // fresh listing. A 500, a 403 or a refused path is about the
                    // request, and treating it as a stale name would drop the
                    // records it carried and let the transfer end as if it had
                    // succeeded.
                    let Some(bytes) = transport.record(&relative)? else {
                        // The listing taken again still names it: nothing a
                        // collection pass took is named by the listing that
                        // follows it, so this is a listing no transfer can
                        // satisfy. Asking again would never end, and dropping it
                        // would end the transfer as if it had carried everything
                        // it was given.
                        if listed_now {
                            bail!("fetch {relative}: gone, and a fresh listing still names it");
                        }
                        // One fresh listing answers for every name lost under
                        // this one, so the walk goes on and the listing is taken
                        // again after it ends.
                        complete = false;
                        awaiting.insert(relative);
                        continue;
                    };
                    staging.stage(&relative, &bytes)?;
                    downloaded = true;
                }
                match next_listing_cursor(after.as_deref(), next)? {
                    Some(cursor) => after = Some(cursor),
                    None => break,
                }
            }
            // What the remote's refs say now, read under the lock that also covers
            // writing them: the branches this transfer prunes are the ones this
            // listing does not name, and a listing read before another transfer wrote
            // the ref of a branch the remote gained would delete that branch's ref
            // (`Repository::lock_remote_refs`).
            //
            // The pages of a branch-scoped listing
            // are computed from the branch's tip, so a branch that moved under the
            // walk gave it two listings: the walk is taken again from the tip the
            // branch has now, while the budget lasts, and ends without pointing
            // when it does not - never as a failed transfer, because a branch
            // another client is pushing to is not an unreadable answer.
            //
            // The listing of every record is not read against the refs at all: it
            // is computed from the record trees, and a branch that moved under it
            // takes none of its names away - see [`listing_branch_moved`]. Such a
            // branch is simply not pointed, which the pages the walk did read say
            // (`publish_and_point_at` reads each tip against the listing they were
            // computed under), so the walk is never taken again because another
            // client pushed.
            let held = repo.lock_remote_refs()?;
            refs = transport.refs()?;
            if complete
                && scoped
                && let Some(branch) = branch
                && listing_branch_moved(branch, &anchored, &refs)
            {
                restarts += 1;
                if restarts > MAX_RELISTS {
                    // No ref can be pointed at a tip whose listing this transfer could
                    // not read to the end, and the records it did carry are still
                    // worth having: the transfer ends, says which branches it left, and
                    // the next one carries what is missing.
                    complete = false;
                    remotes = Some(held);
                    break;
                }
                // A walk taken again reads the remote's refs again, so this listing
                // is not the one that gets written: the lock goes with it.
                after = None;
                continue;
            }
            if awaiting.is_empty() {
                remotes = Some(held);
                break;
            }
            relists += 1;
            if relists > MAX_RELISTS {
                bail!(
                    "fetch: names the listing gave were gone, and the listing was taken \
                     again {MAX_RELISTS} times"
                );
            }
            after = None;
        }
    }
    if remotes.is_none() {
        // Nothing was carried, so no ref listing was read after a walk: read it here,
        // under the same lock, because the refs written from it are one step with it
        // (`Repository::lock_remote_refs`).
        let held = repo.lock_remote_refs()?;
        refs = transport.refs()?;
        remotes = Some(held);
    }
    // The session is done before the maintenance guard is taken: waiting on the
    // remote must not be part of the critical section a collection pass queues on.
    // It is inside the ref lock, which only another transfer queues on and which
    // covers the ref listing being written. Over HTTP the session has nothing to
    // close; a stdio child is waited for here.
    transport.finish()?;
    let Some(held) = remotes.as_ref() else {
        bail!("fetch: the refs were not read under the lock that writes them");
    };
    // Only what this transfer carried may move a ref: see `publish_and_point_at`.
    let scope = if scoped { branch } else { None };
    let stale = staging.publish_and_point_at(held, &refs, &anchored, scope, complete)?;
    // The refs the remote's branch set implies are written: another transfer may read
    // that branch set and apply it now.
    drop(remotes);
    if let Some(bytes) = comments {
        repo.import_comments(&bytes, true)?;
    }
    Ok(FetchTransfer {
        source,
        downloaded,
        stale,
        scoped,
        refs,
    })
}

fn http_source(url: &str) -> Result<Option<String>> {
    let base = url.trim_end_matches('/');
    let response = http_client().get(format!("{base}/source")).send()?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !response.status().is_success() {
        bail!("fetch source: HTTP {}", response.status());
    }
    let source = read_http_text(response, MAX_SOURCE_BODY, "fetch source")?
        .trim_end_matches(['\r', '\n'])
        .to_owned();
    Ok((!source.is_empty()).then_some(source))
}

/// One `name<TAB>hash` line of a ref listing.
///
/// The name is a branch name this end turns into a ref path -
/// `refs/remotes/origin/{name}`, and `refs/heads/{name}` for a clone - so it is
/// checked here, where the other end's text stops being text. `Path::join` keeps
/// `..`, so a listing line naming `../../../HEAD` would otherwise be written as
/// `.arche/HEAD` instead of a remote-tracking ref.
fn remote_ref(branch: &str, hash: &str) -> Result<(String, CommitHash)> {
    validate_branch_name(branch)
        .with_context(|| format!("remote listed an invalid branch name {branch}"))?;
    Ok((branch.to_owned(), CommitHash::from_hex(hash)?))
}

fn remote_refs(url: &str) -> Result<Vec<(String, CommitHash)>> {
    let base = url.trim_end_matches('/');
    let response = http_client().get(format!("{base}/refs")).send()?;
    if !response.status().is_success() {
        bail!("fetch refs: HTTP {}", response.status());
    }
    let listing = read_http_text(response, MAX_LISTING_BODY, "fetch refs")?;
    listed_refs(listing.lines())
}

/// Parse the `name<TAB>hash` lines of a ref listing.
///
/// A ref listing is a listing like the record one: the lines come from the other
/// end, so one line may not be longer than [`MAX_LISTED_NAME`] and the listing as a
/// whole is bounded by the body it arrives in ([`MAX_LISTING_BODY`]).
fn listed_refs<'a>(lines: impl IntoIterator<Item = &'a str>) -> Result<Vec<(String, CommitHash)>> {
    let mut refs = Vec::new();
    for line in lines {
        if line.len() > MAX_LISTED_NAME {
            bail!("remote listed a branch name longer than {MAX_LISTED_NAME} bytes");
        }
        let Some((branch, hash)) = line.split_once('\t') else {
            continue;
        };
        refs.push(remote_ref(branch, hash)?);
    }
    Ok(refs)
}

fn ssh_push(repo: &Repository, url: &str, force: bool) -> Result<()> {
    let (mut child, mut stdin, mut stdout) = ssh_connect(url)?;
    let bundle = build_push_bundle(repo, force)?;
    let bytes = encode_bundle(&bundle);
    writeln!(stdin, "BUNDLE {}", bytes.len())?;
    stdin.write_all(&bytes)?;
    stdin.flush()?;
    let Some(line) = read_ssh_line(&mut stdout, MAX_LISTED_NAME, "ssh push")? else {
        bail!("ssh push failed: connection closed before response");
    };
    if line != "OK" {
        let error = line.strip_prefix("ERR").map(str::trim).unwrap_or(&line);
        return Err(push_failure("ssh push failed: ".to_owned(), error));
    }
    // As over HTTP: the branch has landed, so this workspace's remote-tracking ref
    // names it now, before the comments whose failure says nothing about the branch
    // ([`record_pushed_refs`]).
    record_pushed_refs(repo, &bundle)?;
    let comments = repo.export_comments()?;
    writeln!(stdin, "COMMENTS {}", comments.len())?;
    stdin.write_all(&comments)?;
    stdin.flush()?;
    let Some(header) = read_ssh_line(&mut stdout, MAX_LISTED_NAME, "ssh push comments")? else {
        bail!("ssh push comments: connection closed before response");
    };
    let len = header
        .strip_prefix("OK ")
        .with_context(|| format!("ssh push comments: {header}"))?;
    let bytes = read_ssh_declared(&mut stdout, len, "ssh push comments")?;
    // As over HTTP: the answer assigns the ids, and a comment added while the push
    // was in flight is not in it, so it is merged into the local store rather than
    // replacing it.
    repo.import_comments(&bytes, true)?;
    drop(stdin);
    let _ = child.wait();
    Ok(())
}

/// The record listing of `branch` after `after`, or of every record when it is
/// `None`, one page at a time.
///
/// `PAGELIST` takes the branch (empty for every record) and the cursor, and answers
/// one page. The first answer is either the page, or which of the two answers that
/// are not a listing this is: a server that has no such branch says so
/// ([`BRANCH_NOT_FOUND`]), and a server that does not know `PAGELIST` answers an
/// unknown command - the one case that falls back to the whole listing, the way
/// that server has always answered `LIST`. Any other error is the server saying the
/// listing failed, and following it as a fallback would carry the whole repository
/// past it.
fn ssh_record_listing(
    stdin: &mut ChildStdin,
    stdout: &mut BufReader<ChildStdout>,
    branch: Option<&str>,
    after: Option<&str>,
) -> Result<RecordListing> {
    writeln!(
        stdin,
        "PAGELIST\t{}\t{}",
        branch.unwrap_or_default(),
        after.unwrap_or_default()
    )?;
    stdin.flush()?;
    let Some(first) = read_ssh_line(stdout, MAX_LISTED_NAME, "ssh fetch file list")? else {
        bail!("ssh fetch: connection closed while reading file list");
    };
    if first == format!("ERR {BRANCH_NOT_FOUND}") {
        return Ok(RecordListing::MissingBranch);
    }
    if first.starts_with("ERR unknown command") {
        // Older server without paged listings.
        return ssh_record_listing_whole(stdin, stdout, branch);
    }
    if first.starts_with("ERR") {
        bail!("ssh fetch: {first}");
    }
    let (listing, next) = read_ssh_page(
        stdout,
        Some(&first),
        MAX_LISTING_BODY,
        "ssh fetch file list",
    )?;
    Ok(RecordListing::Names {
        listing,
        next,
        scoped: branch.is_some(),
    })
}

/// The whole record listing, for a server that does not page.
fn ssh_record_listing_whole(
    stdin: &mut ChildStdin,
    stdout: &mut BufReader<ChildStdout>,
    branch: Option<&str>,
) -> Result<RecordListing> {
    let Some(branch) = branch else {
        writeln!(stdin, "LIST")?;
        stdin.flush()?;
        let listing = read_ssh_file_list(stdout)?;
        return Ok(RecordListing::Names {
            listing,
            next: None,
            scoped: false,
        });
    };
    writeln!(stdin, "LIST {branch}")?;
    stdin.flush()?;
    let Some(first) = read_ssh_line(stdout, MAX_LISTED_NAME, "ssh fetch file list")? else {
        bail!("ssh fetch: connection closed while reading file list");
    };
    if first == format!("ERR {BRANCH_NOT_FOUND}") {
        return Ok(RecordListing::MissingBranch);
    }
    if first.starts_with("ERR unknown command") {
        // Older server without branch-scoped listing.
        writeln!(stdin, "LIST")?;
        stdin.flush()?;
        let listing = read_ssh_file_list(stdout)?;
        return Ok(RecordListing::Names {
            listing,
            next: None,
            scoped: false,
        });
    }
    if first.starts_with("ERR") {
        bail!("ssh fetch: {first}");
    }
    let listing = read_ssh_file_list_after(stdout, Some(&first))?;
    Ok(RecordListing::Names {
        listing,
        next: None,
        scoped: true,
    })
}

/// Read one page of a stdio listing.
///
/// A page ends with `END` on the last of them and `MORE <cursor>` when the listing
/// goes on, so what the caller gets is the names of this page and where the next
/// one starts. The names come from the other end, and one page is held before the
/// first record of it is fetched: one line may not be longer than
/// [`MAX_LISTED_NAME`] and the page as a whole not larger than `bytes`.
fn read_ssh_page(
    stdout: &mut impl BufRead,
    first: Option<&str>,
    bytes: usize,
    what: &str,
) -> Result<(String, Option<String>)> {
    let mut listing = String::new();
    let mut pending_line = first.map(str::to_owned);
    loop {
        let line = match pending_line.take() {
            Some(line) => Some(line),
            None => read_ssh_line(stdout, MAX_LISTED_NAME, what)?,
        };
        let Some(line) = line else {
            bail!("{what}: connection closed before END");
        };
        if line == "END" {
            return Ok((listing, None));
        }
        if let Some(cursor) = line.strip_prefix("MORE ") {
            return Ok((listing, Some(cursor.to_owned())));
        }
        if listing.len() + line.len() + 1 > bytes {
            bail!("{what}: listing is larger than {bytes} bytes");
        }
        listing.push_str(&line);
        listing.push('\n');
    }
}

/// Read a stdio record listing up to its `END`.
///
/// This is the whole listing, which is what a server that does not page answers:
/// one that does is asked page by page ([`read_ssh_page`]).
fn read_ssh_file_list(stdout: &mut impl BufRead) -> Result<String> {
    read_ssh_file_list_after(stdout, None)
}

/// Read a stdio listing to its `END`, with `first` (when given) already read.
///
/// One name may not be longer than [`MAX_LISTED_NAME`] and the listing as a whole
/// not larger than [`MAX_LISTING_BODY`]: the names come from the other end, and the
/// transfer holds all of them before it fetches the first record.
fn read_ssh_file_list_after(stdout: &mut impl BufRead, first: Option<&str>) -> Result<String> {
    read_ssh_listing(stdout, first, MAX_LISTING_BODY, "ssh fetch file list")
}

/// Read an `END`-terminated stdio listing within `bytes` bytes.
///
/// The per-name bound keeps one line from choosing an allocation, and the byte
/// bound keeps a peer that sends many short names from choosing how much this
/// process holds - the way [`MAX_LISTING_BODY`] bounds a listing that arrives over
/// HTTP.
fn read_ssh_listing(
    stdout: &mut impl BufRead,
    first: Option<&str>,
    bytes: usize,
    what: &str,
) -> Result<String> {
    let mut listing = String::new();
    let mut pending_line = first.map(str::to_owned);
    loop {
        let name = match pending_line.take() {
            Some(name) => Some(name),
            None => read_ssh_line(stdout, MAX_LISTED_NAME, what)?,
        };
        let Some(name) = name else {
            bail!("{what}: connection closed before END");
        };
        if name == "END" {
            break;
        }
        if listing.len() + name.len() + 1 > bytes {
            bail!("{what}: listing is larger than {bytes} bytes");
        }
        listing.push_str(&name);
        listing.push('\n');
    }
    Ok(listing)
}

/// The SSH (stdio) side of a transfer.
///
/// The session is a child process speaking `REFS` / `PAGELIST` / `GET` / `SOURCE` /
/// `COMMENTS`; the transfer above asks the same questions over it as over HTTP, and
/// what differs is only how one answer is encoded.
struct SshTransport {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
}

impl SshTransport {
    fn connect(url: &str) -> Result<Self> {
        let (child, stdin, stdout) = ssh_connect(url)?;
        Ok(Self {
            child,
            stdin: Some(stdin),
            stdout,
        })
    }
}

impl Transport for SshTransport {
    fn refs(&mut self) -> Result<Vec<(String, CommitHash)>> {
        {
            let stdin = self.stdin.as_mut().context("ssh session closed")?;
            writeln!(stdin, "REFS")?;
            stdin.flush()?;
        }
        // A ref listing is a listing like the record one: the same bounds keep the
        // other end from choosing how much this process holds for it.
        let listing = read_ssh_listing(&mut self.stdout, None, MAX_LISTING_BODY, "ssh fetch refs")?;
        listed_refs(listing.lines())
    }

    fn listing(&mut self, branch: Option<&str>, after: Option<&str>) -> Result<RecordListing> {
        let Self { stdin, stdout, .. } = self;
        let stdin = stdin.as_mut().context("ssh session closed")?;
        ssh_record_listing(stdin, stdout, branch, after)
    }

    fn record(&mut self, relative: &str) -> Result<Option<Vec<u8>>> {
        let Self { stdin, stdout, .. } = self;
        let stdin = stdin.as_mut().context("ssh session closed")?;
        let what = format!("ssh fetch {relative}");
        writeln!(stdin, "GET {relative}")?;
        stdin.flush()?;
        let Some(header) = read_ssh_line(stdout, MAX_LISTED_NAME, &what)? else {
            bail!("{what}: connection closed before response");
        };
        let Some(len) = header.strip_prefix("OK ") else {
            if header == "ERR record not found" {
                return Ok(None);
            }
            bail!("{what}: {header}");
        };
        Ok(Some(read_ssh_declared(stdout, len, &what)?))
    }

    fn source(&mut self) -> Result<Option<String>> {
        let Self { stdin, stdout, .. } = self;
        let stdin = stdin.as_mut().context("ssh session closed")?;
        writeln!(stdin, "SOURCE")?;
        stdin.flush()?;
        let Some(header) = read_ssh_line(stdout, MAX_LISTED_NAME, "ssh fetch source")? else {
            bail!("ssh fetch: connection closed before source response");
        };
        let len = header
            .strip_prefix("OK ")
            .with_context(|| format!("ssh fetch source: {header}"))?;
        let bytes = read_ssh_declared(stdout, len, "ssh fetch source")?;
        if bytes.is_empty() {
            return Ok(None);
        }
        Ok(Some(
            String::from_utf8(bytes).context("ssh source URL is not UTF-8")?,
        ))
    }

    fn comments(&mut self) -> Result<Option<Vec<u8>>> {
        let Self { stdin, stdout, .. } = self;
        let stdin = stdin.as_mut().context("ssh session closed")?;
        writeln!(stdin, "COMMENTS")?;
        stdin.flush()?;
        let Some(header) = read_ssh_line(stdout, MAX_LISTED_NAME, "ssh fetch comments")? else {
            bail!("ssh fetch comments: connection closed before response");
        };
        let len = header
            .strip_prefix("OK ")
            .with_context(|| format!("ssh fetch comments: {header}"))?;
        Ok(Some(read_ssh_declared(stdout, len, "ssh fetch comments")?))
    }

    fn finish(&mut self) -> Result<()> {
        // Closing the session is what lets the child finish; the transfer does not
        // wait on the other end while it holds the maintenance guard.
        drop(self.stdin.take());
        let _ = self.child.wait();
        Ok(())
    }
}

/// And the entry point every caller uses for an SSH remote.
fn ssh_fetch(repo: &Repository, url: &str, branch: Option<&str>) -> Result<FetchTransfer> {
    let mut transport = SshTransport::connect(url)?;
    fetch_over(repo, branch, &mut transport)
}
fn http_client() -> reqwest::blocking::Client {
    let mut headers = reqwest::header::HeaderMap::new();
    if let Some(token) = auth_token()
        && let Ok(value) = reqwest::header::HeaderValue::from_str(&format!("Bearer {token}"))
    {
        headers.insert(reqwest::header::AUTHORIZATION, value);
    }
    reqwest::blocking::Client::builder()
        .default_headers(headers)
        .build()
        .unwrap_or_else(|_| reqwest::blocking::Client::new())
}

fn auth_token() -> Option<String> {
    if let Ok(token) = std::env::var("ARCHE_TOKEN") {
        return Some(token);
    }
    let mut paths = vec![PathBuf::from("/run/foundry/arche_token")];
    if let Ok(config) = std::env::var("XDG_CONFIG_HOME") {
        paths.push(PathBuf::from(config).join("arche/token"));
    }
    if let Ok(home) = std::env::var("HOME") {
        paths.push(PathBuf::from(home).join(".config/arche/token"));
    }
    for path in paths {
        if let Ok(token) = fs::read_to_string(path) {
            let token = token.trim();
            if !token.is_empty() {
                return Some(token.to_owned());
            }
        }
    }
    None
}

fn is_http(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}

fn is_ssh(url: &str) -> bool {
    url.starts_with("ssh://")
}

fn ssh_connect(url: &str) -> Result<(Child, ChildStdin, BufReader<ChildStdout>)> {
    let (authority, port, path) = parse_ssh_url(url)?;
    let mut command = Command::new("ssh");
    if let Some(port) = port {
        command.args(["-p", &port]);
    }
    command
        .arg(authority)
        .arg("arche")
        .arg("serve")
        .arg("--stdio")
        .arg("--root")
        .arg(path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    let mut child = command.spawn().context("spawn ssh")?;
    let stdin = child.stdin.take().context("ssh stdin")?;
    let stdout = child.stdout.take().context("ssh stdout")?;
    Ok((child, stdin, BufReader::new(stdout)))
}

fn parse_ssh_url(url: &str) -> Result<(String, Option<String>, String)> {
    let rest = url.strip_prefix("ssh://").context("invalid ssh url")?;
    let (authority, path) = rest.split_once('/').context("ssh url has no path")?;
    if path.is_empty() {
        bail!("ssh url has an empty path");
    }
    let (authority, port) = if let Some((host, port)) = authority.rsplit_once(':') {
        (host.to_owned(), Some(port.to_owned()))
    } else {
        (authority.to_owned(), None)
    };
    Ok((authority, port, format!("/{path}")))
}

fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    if !from.exists() {
        return Ok(());
    }
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let source = entry.path();
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_tree(&source, &target)?;
        } else if !target.exists() {
            fs::copy(&source, &target)
                .with_context(|| format!("copy {} to {}", source.display(), target.display()))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    /// A branch name is a query value, and `&`, `=`, `#` and `%` are legal in one
    /// while meaning something else in a URL: concatenated into the request, `a&b`
    /// asks about the branch `a`, `feat#x` sends `branch=feat` and drops `after=`,
    /// and `100%` is not even a valid encoding. The name therefore crosses the wire
    /// encoded, and the cursor - a record name the remote itself listed - as it
    /// came.
    #[test]
    fn a_branch_name_that_holds_a_query_character_crosses_the_wire_encoded() {
        assert_eq!(
            listing_path("http://host/project", Some("a&b"), Some("objects/aa/bb/cc")),
            "http://host/project/files?branch=a%26b&after=objects/aa/bb/cc",
            "a branch name was concatenated into the query"
        );
        assert_eq!(
            listing_path("http://host/project", Some("feat#x"), None),
            "http://host/project/files?branch=feat%23x&after=",
            "a branch name was sent as a fragment"
        );
        assert_eq!(
            listing_path("http://host/project", None, None),
            "http://host/project/files?after="
        );
    }

    #[test]
    fn reads_the_whole_file_list_before_getting_files() {
        let mut text = String::new();
        for index in 0..500 {
            text.push_str(&format!("objects/{index:04}/record\n"));
        }
        text.push_str("END\n");
        let mut reader = Cursor::new(text.into_bytes());
        let listing = read_ssh_file_list(&mut reader).unwrap();
        let files = listing.lines().collect::<Vec<_>>();
        assert_eq!(files.len(), 500);
        assert_eq!(files.last().unwrap(), &"objects/0499/record");
    }

    /// A listing line is read through the buffer, so a peer that never sends a
    /// newline - or names a record with a line of any length - cannot decide how
    /// much this process allocates for it.
    #[test]
    fn a_listing_line_beyond_the_limit_is_refused() {
        let mut reader = Cursor::new(format!("{}\n", "a".repeat(MAX_LISTED_NAME + 1)).into_bytes());
        let error = read_ssh_file_list(&mut reader).expect_err("an unbounded line was accepted");
        assert!(format!("{error:#}").contains("longer than"), "{error:#}");
    }

    #[test]
    fn rejects_a_file_list_that_ends_without_end() {
        let mut reader = Cursor::new(b"objects/0001/record\n".to_vec());
        assert!(read_ssh_file_list(&mut reader).is_err());
    }

    /// The line bound and the name count are two limits whose product the other
    /// end still decides, and the HTTP side bounds the same names by the body that
    /// brings them. A listing of many short names is refused here for the same
    /// reason: what is read is held as one listing, then queued, then checked
    /// against the names already seen.
    #[test]
    fn a_listing_beyond_the_byte_budget_is_refused() {
        let name = format!("objects/ab/cd/{}\n", "ab".repeat(32));
        let mut text = String::new();
        while text.len() <= 1024 {
            text.push_str(&name);
        }
        text.push_str("END\n");
        let mut reader = Cursor::new(text.into_bytes());
        let error = read_ssh_listing(&mut reader, None, 1024, "ssh fetch file list")
            .expect_err("a listing larger than its budget was accepted");
        assert!(format!("{error:#}").contains("larger than"), "{error:#}");
    }

    /// A listing that fits the budget is read whole, including the first line when
    /// the caller has already read it.
    #[test]
    fn a_listing_within_the_budget_is_read_whole() {
        let text = "objects/ab/cd/first\nsymbols/ab/cd/second\nEND\n";
        let mut reader = Cursor::new(text.as_bytes());
        let mut already = Cursor::new(text.as_bytes());
        let mut first = String::new();
        already.read_line(&mut first).unwrap();
        let listing =
            read_ssh_listing(&mut reader, None, MAX_LISTING_BODY, "ssh fetch file list").unwrap();
        assert_eq!(listing.lines().count(), 2);
        let listing = read_ssh_listing(
            &mut already,
            Some(first.trim_end()),
            MAX_LISTING_BODY,
            "ssh fetch file list",
        )
        .unwrap();
        assert_eq!(
            listing, "objects/ab/cd/first\nsymbols/ab/cd/second\n",
            "the first line the caller read was not part of the listing"
        );
    }

    /// The remote names where a page ends, so the transfer checks that the place
    /// actually moved: a page whose cursor does not go past the one it was asked
    /// with would ask for itself again, for ever.
    #[test]
    fn a_listing_cursor_that_does_not_move_is_refused() {
        let first = "objects/ab/cd/one".to_owned();
        assert_eq!(
            next_listing_cursor(None, Some(first.clone())).unwrap(),
            Some(first.clone())
        );
        assert_eq!(
            next_listing_cursor(
                Some("objects/ab/cd/one"),
                Some("objects/ab/cd/two".to_owned())
            )
            .unwrap(),
            Some("objects/ab/cd/two".to_owned())
        );
        assert_eq!(
            next_listing_cursor(Some("objects/ab/cd/one"), None).unwrap(),
            None
        );

        let error = next_listing_cursor(Some("objects/ab/cd/one"), Some(first))
            .expect_err("a cursor that did not move was followed");
        assert!(format!("{error:#}").contains("not past"), "{error:#}");
        let error = next_listing_cursor(
            Some("objects/ab/cd/two"),
            Some("objects/ab/cd/one".to_owned()),
        )
        .expect_err("a cursor that moved backwards was followed");
        assert!(format!("{error:#}").contains("not past"), "{error:#}");
    }

    /// A peer that keeps answering "there is more" must not decide how long the
    /// transfer runs: the pages of one listing have a budget, and running out of it
    /// fails the transfer instead of ending it early.
    #[test]
    fn a_listing_that_does_not_end_runs_out_of_pages() {
        let mut pages = 0;
        for _ in 0..MAX_LISTING_PAGES {
            count_listing_page(&mut pages).unwrap();
        }
        let error = count_listing_page(&mut pages).expect_err("a listing that never ended");
        assert!(format!("{error:#}").contains("did not end"), "{error:#}");
    }

    /// A page names the names after the cursor it was asked with, so a name at or
    /// before that cursor is one the transfer has already passed - fetched, or
    /// found it has - and a page that lists such names again cannot make it fetch
    /// them a second time.
    #[test]
    fn a_name_the_transfer_has_passed_is_not_queued_again() {
        let mut pending = VecDeque::new();
        let mut seen = HashSet::new();
        extend_pending(
            &mut pending,
            &mut seen,
            [
                "objects/aa/one",
                "objects/bb/two",
                "objects/cc/three",
                "objects/cc/three",
            ],
            Some("objects/bb/two"),
        )
        .unwrap();
        assert_eq!(
            pending.iter().map(String::as_str).collect::<Vec<_>>(),
            ["objects/cc/three"],
            "a name the transfer had passed was queued, or a name of the page twice"
        );
    }

    /// What a pull decides before it reads a listing is only whether the remote has
    /// the branch at all; everything else - which of its records are here - is
    /// answered by walking that branch's listing (`Repository::branch_record_listing`
    /// names every commit of the chain and every object of their snapshots), one stat
    /// per name, asking only for what is missing. A judgement taken before the
    /// listing cannot answer for that set: walking the history instead decodes every
    /// commit and looks up every entry of every snapshot, entries repeated across
    /// commits included, on every pull.
    #[test]
    fn a_branch_the_remote_does_not_name_has_nothing_to_carry() {
        let head = CommitHash(Hash32::sha256(b"a tip the remote lists"));
        let refs = vec![("main".to_owned(), head)];
        assert!(branch_named_by_the_remote(Some("main"), &refs));
        assert!(
            !branch_named_by_the_remote(Some("feature"), &refs),
            "a branch the remote does not name was given a listing to read"
        );
        assert!(
            branch_named_by_the_remote(None, &refs),
            "a transfer that asked for every record was told there is nothing to carry"
        );
    }

    /// A branch-scoped listing is one listing only while the branch it is computed
    /// from stays put, and a ref is pointed only at a tip the listing it was read
    /// against names. The first is a branch's own tip and never another branch's; the
    /// second is what keeps a branch that moved under a walk - or a walk of every
    /// record, which is computed from the record trees and not from the refs - from
    /// being pointed at a tip whose records may have been listed by no page.
    #[test]
    fn a_listing_is_the_one_it_was_computed_from() {
        let first = CommitHash(Hash32::sha256(b"the tip the pages started from"));
        let second = CommitHash(Hash32::sha256(b"the tip the branch was rewritten to"));
        let before = vec![("main".to_owned(), first), ("other".to_owned(), first)];
        assert!(!listing_branch_moved("main", &before, &before));
        assert_eq!(listed_tip(&before, "main"), Some(first));

        let mut tip_moved = before.clone();
        tip_moved[0].1 = second;
        assert!(
            listing_branch_moved("main", &before, &tip_moved),
            "a branch listing whose tip moved was read as the same listing"
        );
        assert!(
            listed_tip(&tip_moved, "main") != Some(first),
            "a tip that moved was read as the tip the pages were computed under"
        );

        let mut other_moved = before.clone();
        other_moved[1].1 = second;
        assert!(
            !listing_branch_moved("main", &before, &other_moved),
            "a branch-scoped walk was restarted because another branch moved"
        );
        assert_eq!(
            listed_tip(&other_moved, "main"),
            Some(first),
            "a branch whose own tip stayed put was not pointed because another moved"
        );

        let branch_gone = vec![("main".to_owned(), first)];
        assert!(
            listing_branch_moved("other", &before, &branch_gone),
            "a branch the listing no longer names was read as unchanged"
        );
        assert_eq!(
            listed_tip(&branch_gone, "other"),
            None,
            "a branch the listing does not name was pointed from another branch's tip"
        );
    }

    /// A listing taken again after a collection pass names the records the earlier
    /// walk already staged. Which ones is read from the staging area itself, one stat
    /// per name: holding their names would make the transfer hold every name it
    /// carried - the whole repository for a `clone` - which is what the paged listing
    /// exists to avoid.
    #[test]
    fn a_record_this_transfer_staged_is_not_asked_for_again() {
        use tempfile::TempDir;

        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let staging = FetchStaging::new(&repo).unwrap();
        let relative = format!("symbols/ab/{}", "ab".repeat(32));
        assert!(!staging.holds(&relative).unwrap(), "nothing was staged yet");
        staging.stage(&relative, b"a staged record").unwrap();
        assert!(
            staging.holds(&relative).unwrap(),
            "a record this transfer staged was asked for again"
        );
        assert!(!staging.holds("symbols/cd/cd").unwrap());
        assert!(
            !staging.holds("../config").unwrap(),
            "a name outside the record trees was answered as staged"
        );
    }

    /// A branch the remote deleted - Foundry deletes one after every merge - used to
    /// leave `refs/remotes/origin/<branch>` behind, and that ref is the value a push
    /// sends as the one the remote branch must still have: every later push of the
    /// branch failed with "ref changed", and the `arche pull` that error asks for
    /// touched nothing, because a pull only moves the refs its listing names. What the
    /// listing no longer names goes with the branch.
    #[test]
    fn a_branch_the_remote_no_longer_lists_loses_its_remote_tracking_ref() {
        use tempfile::TempDir;

        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let head = repo.head_commit().unwrap();
        repo.set_ref("refs/remotes/origin/merged", head).unwrap();
        repo.set_ref("refs/remotes/origin/main", head).unwrap();

        let staging = FetchStaging::new(&repo).unwrap();
        // The listing is applied under the lock it is read under; a test takes it the
        // same way the transfer does.
        let remotes = repo.lock_remote_refs().unwrap();
        let stale = staging
            .publish_and_point_at(
                &remotes,
                &[("main".to_owned(), head)],
                &[("main".to_owned(), head)],
                None,
                true,
            )
            .unwrap();
        drop(staging);

        assert!(
            stale.is_empty(),
            "a branch whose listing was read against its own tip was left behind: {stale:?}"
        );
        assert_eq!(
            repo.ref_hash("refs/remotes/origin/merged").unwrap(),
            None,
            "a branch the remote no longer has kept its remote-tracking ref"
        );
        assert_eq!(
            repo.ref_hash("refs/remotes/origin/main").unwrap(),
            Some(head),
            "a branch the remote still lists lost its remote-tracking ref"
        );
    }

    /// A transfer reads the ref listing it applies under the lock that also covers
    /// writing the refs: that is what keeps a listing older than another transfer's
    /// write from pruning the branch ref that transfer just wrote.
    #[test]
    fn a_transfer_reads_the_refs_under_the_lock_that_writes_them() {
        struct LockedTransport {
            head: CommitHash,
            lock: PathBuf,
            reads: usize,
        }

        impl Transport for LockedTransport {
            fn refs(&mut self) -> Result<Vec<(String, CommitHash)>> {
                self.reads += 1;
                // The refs this transfer applies are the last ones it reads, and that
                // read is the step with writing them.
                if self.reads > 1 {
                    assert!(
                        arche_core::util::try_lock_file(&self.lock)?.is_none(),
                        "the refs were read without the lock that writes them"
                    );
                }
                Ok(vec![("main".to_owned(), self.head)])
            }

            fn listing(
                &mut self,
                _branch: Option<&str>,
                _after: Option<&str>,
            ) -> Result<RecordListing> {
                Ok(RecordListing::Names {
                    listing: String::new(),
                    next: None,
                    scoped: true,
                })
            }

            fn record(&mut self, relative: &str) -> Result<Option<Vec<u8>>> {
                bail!("a listing with no names asked for {relative}")
            }

            fn source(&mut self) -> Result<Option<String>> {
                Ok(None)
            }

            fn comments(&mut self) -> Result<Option<Vec<u8>>> {
                Ok(None)
            }
        }

        use tempfile::TempDir;

        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let head = repo.head_commit().unwrap();
        let mut transport = LockedTransport {
            head,
            lock: repo.dir().join("remotes.lock"),
            reads: 0,
        };
        fetch_over(&repo, None, &mut transport).unwrap();
        assert_eq!(
            transport.reads, 2,
            "the transfer did not read the refs twice"
        );
        assert_eq!(
            repo.ref_hash("refs/remotes/origin/main").unwrap(),
            Some(head),
            "the branch the remote names was not pointed"
        );
    }

    /// A push publishes a branch and records the tip it left on the remote: that ref is
    /// what the next push sends as the branch's `expected`, so a workspace that pushed
    /// and did not fetch in between would otherwise judge its own move as another
    /// client's and be refused.
    #[test]
    fn a_local_push_records_the_tip_it_left_on_the_remote() {
        use tempfile::TempDir;

        let remote_dir = TempDir::new().unwrap();
        let remote = Repository::init(remote_dir.path()).unwrap();
        remote.create_technical_system("app").unwrap();
        remote.add_all().unwrap();
        remote.commit_index("init", true).unwrap();
        let workspace = TempDir::new().unwrap();
        let repo = clone_from(
            remote_dir.path().to_str().unwrap(),
            workspace.path().join("clone"),
            Some("main"),
        )
        .unwrap();
        repo.create_technical_system("main").unwrap();
        repo.add_all().unwrap();
        let head = repo.commit_index("init", true).unwrap();

        push(&repo, false).unwrap();
        assert_eq!(
            remote.ref_hash("refs/heads/main").unwrap(),
            Some(head),
            "the push did not move the remote branch"
        );
        assert_eq!(
            repo.ref_hash("refs/remotes/origin/main").unwrap(),
            Some(head),
            "the push did not record the tip it left on the remote"
        );

        // A second push with no fetch in between publishes nothing and is not refused.
        repo.comment_add("technical/main", "一条评论").unwrap();
        push(&repo, false).unwrap();
    }

    /// The tip a push records is another answer about the remote's branch set, so it is
    /// written in the same step a transfer applies a listing: a lock held by a transfer
    /// from reading the refs to writing them keeps the push waiting, instead of letting
    /// the transfer overwrite (or prune) a tip the push has already published.
    #[test]
    fn recording_a_pushed_tip_waits_for_the_lock_the_refs_are_read_under() {
        use std::sync::mpsc;
        use std::time::Duration;
        use tempfile::TempDir;

        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let head = repo.head_commit().unwrap();

        // A transfer holds the lock from the moment it reads the remote's refs.
        let remotes = repo.lock_remote_refs().unwrap();
        let (done, finished) = mpsc::channel();
        let writer = repo.clone();
        let push = std::thread::spawn(move || {
            let result = record_pushed_branch(&writer, "code/task", head);
            done.send(()).unwrap();
            result
        });
        assert!(
            finished.recv_timeout(Duration::from_millis(200)).is_err(),
            "the pushed tip was recorded while a transfer held the lock it reads refs under"
        );
        drop(remotes);
        finished
            .recv_timeout(Duration::from_secs(30))
            .expect("the pushed tip was never recorded once the lock was released");
        push.join().unwrap().unwrap();
        assert_eq!(
            repo.ref_hash("refs/remotes/origin/code/task").unwrap(),
            Some(head),
            "the tip the push published was not recorded"
        );
    }

    #[test]
    fn push_bundle_only_contains_the_current_branch() {
        use tempfile::TempDir;

        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        repo.create_technical_system("main").unwrap();
        repo.add_all().unwrap();
        let main_commit = repo.commit_index("main", false).unwrap();
        repo.set_ref("refs/remotes/origin/main", main_commit)
            .unwrap();

        repo.branch_create("unrelated").unwrap();
        repo.checkout("unrelated", false).unwrap();
        let (other_qname, _) = repo.create_technical_system("other").unwrap();
        repo.add_all().unwrap();
        let unrelated_commit = repo.commit_index("unrelated", false).unwrap();
        let unrelated_object = repo
            .find_by_qname(&repo.resolve(other_qname).unwrap())
            .unwrap();

        repo.checkout("main", false).unwrap();
        repo.create_technical_system("local").unwrap();
        repo.add_all().unwrap();
        let local_commit = repo.commit_index("local", false).unwrap();

        let bundle = build_push_bundle(&repo, false).unwrap();
        assert_eq!(bundle.refs.len(), 1);
        assert_eq!(bundle.refs[0].branch, "main");
        assert_eq!(bundle.refs[0].new, local_commit);
        assert!(
            bundle
                .records
                .iter()
                .any(|record| record.kind == PackKind::Commit && record.hash == local_commit.0)
        );
        assert!(
            !bundle
                .records
                .iter()
                .any(|record| record.kind == PackKind::Commit && record.hash == unrelated_commit.0)
        );
        assert!(!bundle.records.iter().any(|record| {
            record.kind == PackKind::Object && record.hash == unrelated_object.0
        }));
    }

    /// A push reads the records it sends by name, so a record that lives in a pack - what
    /// every record of a repository that has been pushed or fetched is - is carried
    /// without the pack: what the bundle holds is the commits and objects the branch
    /// reaches and the symbol store, and nothing of the repository's size.
    #[test]
    fn a_push_bundle_is_read_by_record_name_out_of_the_pack() {
        use tempfile::TempDir;

        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        repo.create_technical_system("packed").unwrap();
        repo.add_all().unwrap();
        let tip = repo.commit_index("packed", false).unwrap();
        // Every record of the commit is in one pack from here on: the loose files the old
        // bundle builder scanned are gone.
        repo.repack().unwrap();
        let (qname, object) = {
            let qname = SymbolHash::of("technical/packed");
            (
                qname,
                repo.find_by_qname(&repo.resolve(qname).unwrap()).unwrap(),
            )
        };

        let bundle = build_push_bundle(&repo, false).unwrap();
        assert_eq!(bundle.refs.len(), 1);
        assert_eq!(bundle.refs[0].new, tip);
        let record = |kind: PackKind, hash: Hash32| {
            bundle
                .records
                .iter()
                .find(|record| record.kind == kind && record.hash == hash)
                .unwrap_or_else(|| panic!("{kind:?} {hash:?} is not in the bundle"))
        };
        assert!(!record(PackKind::Commit, tip.0).payload.is_empty());
        assert!(!record(PackKind::Object, object.0).payload.is_empty());
        assert!(
            bundle
                .records
                .iter()
                .any(|record| record.kind == PackKind::Symbol && record.hash == qname.0),
            "the symbol store is sent whole"
        );
        // An object travels as the payload of its pack record, not as the loose file:
        // the server puts the `DSO2` prefix back on (`bundle_record`).
        assert!(
            !bundle
                .records
                .iter()
                .any(|record| record.payload.starts_with(b"DSO2")),
            "an object payload carried its loose file prefix"
        );
        assert!(
            !bundle
                .records
                .iter()
                .any(|record| record.kind == PackKind::Pack),
            "the pack itself was sent instead of the records it holds"
        );
        // What the bundle encodes is what the remote decodes: the same records arrive
        // under the same names.
        let decoded = arche_core::pack::decode_bundle(&encode_bundle(&bundle)).unwrap();
        assert_eq!(decoded.records.len(), bundle.records.len());
    }
}
