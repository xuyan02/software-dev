//! The read direction: read a listing, carry the records it names, publish and point the
//! refs - one implementation for both transports.

use std::collections::{HashMap, HashSet, VecDeque};

use anyhow::{Context, Result, bail};
use arche_core::pack::PackKind;
use arche_core::protocol::valid_record_path;
use arche_core::repo::TRANSFER_SESSION_PREFIX;
use arche_core::util::{FileLock, Lease};
use arche_core::{CommitHash, Repository};

use crate::local::LocalCopy;
use crate::local::repack_quiet;
use crate::progress::Progress;
use crate::transport::Failure;
use crate::transport::RecordListing;
use crate::transport::Transport;
use crate::transport::count_listing_page;
use crate::transport::extend_pending;
use crate::transport::http::http_fetch;
use crate::transport::is_http;
use crate::transport::is_ssh;
use crate::transport::listed_record_paths;
use crate::transport::listed_tip;
use crate::transport::next_listing_cursor;
use crate::transport::retry_while_busy;
use crate::transport::ssh::ssh_fetch;

pub(crate) struct FetchTransfer {
    pub(crate) source: Option<String>,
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
    pub(crate) stale: Vec<String>,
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
    pub(crate) scoped: bool,
    /// The ref listing this transfer last read: every branch the remote had when it read
    /// it after the walk, and the tip it named for each.
    ///
    /// What a caller reads as the remote is those tips, so this is what the refs on disk
    /// are judged against ([`not_at_the_remote`]): a branch this listing names whose
    /// `refs/remotes/origin/<branch>` is not at that tip was not carried by this client
    /// yet - it moved under the walk ([`FetchTransfer::stale`]), or the transfer was
    /// taken for another branch and skipped it, or another client created it while a
    /// branch was being repaired, which is a branch no earlier listing named at all.
    pub(crate) refs: Vec<(String, CommitHash)>,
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
///
/// What is compared is names, not tips: this asks which refs exist and the listing says
/// which branches exist, so neither side reads a ref's content
/// ([`arche_core::protocol::ref_names_under`]). Reading every remote-tracking ref to answer
/// it made one directory of B branches cost B file reads per transfer that read a listing,
/// which a repair pass - one transfer per branch the remote names - paid per branch.
pub(crate) fn prune_remote_refs<'a>(
    repo: &Repository,
    listed: impl IntoIterator<Item = &'a str>,
) -> Result<()> {
    let listed: HashSet<&str> = listed.into_iter().collect();
    for branch in arche_core::protocol::ref_names_under(repo.dir(), "refs/remotes/origin")? {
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
pub(crate) struct FetchStaging<'a> {
    repo: &'a Repository,
    id: String,
    /// Held for as long as the transfer runs: it is what tells a sweep that this
    /// area still has an owner. Dropping it hands the area over to
    /// [`Repository::sweep_incoming`], the way a killed process does.
    lease: Option<Lease>,
}

impl<'a> FetchStaging<'a> {
    /// A staging area of its own, so two concurrent transfers do not publish each
    /// other's records.
    pub(crate) fn new(repo: &'a Repository) -> Result<Self> {
        // A killed transfer leaves its records behind unpublished and cannot
        // remove them itself, so every transfer first reclaims the areas of the
        // transfers that are gone. A transfer still running keeps its lease, so
        // its area is not touched.
        repo.sweep_incoming();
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

    pub(crate) fn stage(&self, relative: &str, bytes: &[u8]) -> Result<()> {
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
    pub(crate) fn holds(&self, relative: &str) -> Result<bool> {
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
    pub(crate) fn publish_and_point_at(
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
pub(crate) fn point_at_listing(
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

/// Bring the remote-tracking refs to the tips the remote names for its branches.
///
/// One transfer reads one listing of every record and points a ref only at a tip that
/// listing was computed under (`FetchStaging::publish_and_point_at`), so a branch
/// another client pushed to under the walk - and every branch of a transfer that lost
/// a record - is left where it was, and named in `FetchTransfer::stale`. A transfer
/// taken for one branch also skips the refs of the others
/// (`FetchTransfer::refs`): what it read there names no ref it may move.
///
/// A transfer that is done with the records is therefore not yet a fetch: what a fetch
/// promises is the ref listing it read, and a ref it did not point either names the
/// remote as an earlier transfer saw it or is not there at all. That is the state the
/// callers read as the remote: `agent-runtime` prepares a Foundry task by testing
/// whether `refs/remotes/origin/<branch>` exists, and `pull` and `pull_discard`
/// take its value as the tip to rebase onto or reset to. So this is where the answer is
/// completed (`complete_every_branch`) - and a branch that cannot be read is an error
/// here rather than a ref for someone else to read.
///
/// Taking it again per branch, and not once for the repository, is what keeps the walk
/// from being paid for twice: a branch-scoped listing names the records that branch
/// reaches, so a repair costs the branch it repairs (see `listing_branch_moved` for
/// why a move is not worth a listing of the whole repository).
pub fn fetch(repo: &Repository) -> Result<()> {
    let _progress = Progress::new("fetch");
    // The transfer this command starts from is not one a completion pass takes, so it is
    // named here: what a transfer fails at is a record its listing gave, and the command
    // that asked for it says so in the message.
    let transfer = fetch_branches(repo, None).context("fetch: read the remote's listing")?;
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
pub(crate) fn complete_every_branch(
    repo: &Repository,
    what: &str,
    first: FetchTransfer,
) -> Result<()> {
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
pub(crate) fn transfer_carrying(repo: &Repository, branch: &str, what: &str) -> Result<()> {
    // The command and the branch are named here: the transfer below reports the records a
    // listing handed it that the remote does not have, and a message that hardcoded one
    // command name read a `pull` or `pull --discard` failure as a `fetch` one.
    let transfer = fetch_branches(repo, Some(branch))
        .with_context(|| format!("{what}: read origin/{branch}"))?;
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
/// ([`not_at_the_remote`]), taken again after every transfer: the branches that
/// moved under a walk, the ones a transfer taken for another branch skipped, and the
/// ones another client created while these repairs ran are all in that listing, and all
/// of them are either pointed or named in the error. A work list of the branches a
/// transfer left is not enough for the last two: a repair taken for one branch leaves
/// the branches the remote gained outside the transfer's `scope`, which is neither
/// pointed nor reported.
///
/// What is compared is kept in memory. The refs are read once, at the start of the pass,
/// and from then on the pass updates that map with what its own transfers pointed - a
/// transfer taken for `branch` points `branch`'s ref or names it in `stale`, and no other
/// ref. Reading the whole `refs/remotes/origin` directory again after every transfer made
/// one `fetch` of a repository with B branches read B refs B times, once per branch the
/// repair pass had to take a transfer for; that is what made a fetch whose remote reclaimed
/// one name cost a repository-scale walk per branch.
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
    // Whether the transfer this pass starts from was scoped to one branch, read before
    // the transfer is taken apart below: it decides how the counters start.
    let first_scoped = first.scoped;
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
    // How many transfers were taken for one branch, the first one included: `>` below reads
    // that as [`MAX_RELISTS`] takes again (see there for the rule).
    let mut attempts: HashMap<String, usize> = HashMap::new();
    if let Some(branch) = only {
        // The transfer this pass starts from was taken for this branch
        // ([`transfer_carrying`]), so it is that branch's first take and not the first
        // one taken again: counted from zero here, `>` below would allow one take again
        // more than [`MAX_RELISTS`] documents and the message would undercount them.
        attempts.insert(branch.to_owned(), 1);
    }
    // How many walks of the listing of every record were taken, this pass's first transfer
    // included: a remote without a branch-scoped listing answers every request with one,
    // and it answers for every branch at once. `>` below reads the count the same way
    // [`MAX_RELISTS`] documents.
    let mut walks = usize::from(!first_scoped);
    // How many transfers this pass may take, all branches together: the branches it was
    // handed, plus the ones that may appear while it repairs them. A pass whose work list
    // the remote keeps extending is bounded here, not by the per-branch budget
    // ([`MAX_COMPLETION_GROWTH`]).
    let budget = handed + MAX_COMPLETION_GROWTH;
    // How many transfers this pass has taken, all branches together.
    let mut transfers = 0;
    // What `refs/remotes/origin/*` hold, read once for the whole pass: the pass changes
    // exactly the refs its own transfers point, and it knows which those are
    // ([`not_at_the_remote`] is judged against this map rather than the directory).
    let mut here: HashMap<String, CommitHash> = repo.remote_branches()?.into_iter().collect();
    loop {
        let pending = not_at_the_remote(&listing, &here, &left, only);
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
        let transfer = fetch_branches(repo, Some(&branch))
            .with_context(|| format!("{what}: read origin/{branch}"))?;
        transfers += 1;
        let taken = {
            let taken = attempts.entry(branch.clone()).or_insert(0);
            *taken += 1;
            *taken
        };
        if !transfer.scoped {
            walks += 1;
        }
        // What this transfer left on disk, in the map ([`update_here`]): a transfer taken
        // for one branch points that branch's ref or names it in `stale`, and a transfer
        // whose listing is not scoped points every branch the listing names. What the map
        // may not keep is an entry the transfer changed - the branches it pointed would be
        // taken for pending, and the pass would spend its walk budget taking refs again
        // that already name the remote's tips.
        update_here(&mut here, &transfer, &branch);
        // The listing this transfer read is the work list: the branches the remote names
        // now, the ones it gained under these repairs included. A branch it gained is a
        // branch the next reading takes, not one of this client's failures: the budget is
        // per branch and per walk, so what the remote's branch set costs is one transfer
        // per branch it names, never the failure of a transfer that completed its own.
        listing = transfer.refs;
        let now = not_at_the_remote(&listing, &here, &transfer.stale, only);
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

/// Bring the pass's map of `refs/remotes/origin/*` to what one transfer left on disk.
///
/// A branch-scoped transfer points the branch it was taken for and skips every other ref
/// of its listing ([`point_at_listing`] is given `scope`), so the others are still what
/// the directories said at the start of the pass. A transfer whose record listing is not
/// scoped carries every branch of its listing - over HTTP and SSH because the server
/// answered the branch-scoped request with the listing of every record, and on a local
/// remote because it copies the record trees rather than reading a record listing -
/// and `finish` then passes no `scope` at all, so it points every branch the listing
/// names. What the map has to say is what the transfer wrote, not the branch it was taken
/// for: a branch a transfer pointed while the map kept its pass-start value is pending to
/// [`not_at_the_remote`], so the pass takes another transfer for it - one that points the
/// same refs again - and enough of them walk the listing of every record past
/// [`MAX_RELISTS`], which ends a fetch that had every ref right with an
/// [`not_carried`] error naming branches that are the remote's.
///
/// Every transfer, scoped or not, prunes the refs its listing does not name
/// ([`prune_remote_refs`] runs on the whole ref listing), so a branch the listing dropped
/// is dropped here too: the map kept it as ready because it was at the start of the pass,
/// and a branch the remote deletes and recreates at the same tip in one pass would then
/// be read as pointed while its ref file is gone.
fn update_here(here: &mut HashMap<String, CommitHash>, transfer: &FetchTransfer, branch: &str) {
    // The refs of a branch the listing does not name went with the prune.
    let named: HashSet<&str> = transfer
        .refs
        .iter()
        .map(|(name, _)| name.as_str())
        .collect();
    here.retain(|name, _| named.contains(name.as_str()));
    if transfer.scoped {
        // One branch was asked for, so one branch was pointed or left: every other ref of
        // the listing is what the pass already had, and is judged against it.
        match transfer.refs.iter().find(|(name, _)| name == branch) {
            Some((_, tip)) if !transfer.stale.iter().any(|left| left == branch) => {
                here.insert(branch.to_owned(), *tip);
            }
            // A branch the transfer could not point is one whose ref this pass may not
            // claim to have: it is taken again or reported, and the map says so.
            _ => {
                here.remove(branch);
            }
        }
        return;
    }
    // The listing was the whole remote and the transfer pointed all of it: what it named
    // is at the tip it named, except the branches it could not point, and nothing else is
    // on disk.
    for (name, tip) in &transfer.refs {
        if transfer.stale.iter().any(|left| left == name) {
            here.remove(name);
        } else {
            here.insert(name.clone(), *tip);
        }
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
fn not_at_the_remote(
    listing: &[(String, CommitHash)],
    here: &HashMap<String, CommitHash>,
    left: &[String],
    only: Option<&str>,
) -> Vec<String> {
    let mut pending = Vec::new();
    for (branch, hash) in listing {
        if only.is_some_and(|only| only != branch) {
            continue;
        }
        if here.get(branch) != Some(hash) || left.contains(branch) {
            pending.push(branch.clone());
        }
    }
    pending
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
         it: after taking it again {MAX_RELISTS} times the ref it would read is still \
         not the remote's tip; run it again"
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
         taking them again {MAX_RELISTS} times the refs they would be read as are still \
         not the remote's tips; run it again",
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

/// The records an error names, as a caller reads them.
///
/// What a transfer lost is a set: one collection pass takes every record of a branch it
/// collected, so the first few names say which pass it was and the rest are counted.
fn named_records(missing: &HashSet<String>) -> String {
    // How many records an error names before it counts the rest.
    const NAMED: usize = 4;
    let mut names: Vec<&str> = missing.iter().map(String::as_str).collect();
    names.sort_unstable();
    let mut named = names
        .iter()
        .take(NAMED)
        .copied()
        .collect::<Vec<_>>()
        .join(", ");
    if names.len() > NAMED {
        named.push_str(&format!(", and {} more", names.len() - NAMED));
    }
    named
}

/// The answer a transfer gives when the names a listing handed it keep being gone.
///
/// A name a listing gives that the remote does not have is a collection pass on the other
/// end, and one fresh listing answers for a whole batch of them ([`MAX_RELISTS`]): the
/// listing taken again no longer names what the pass took, and the transfer goes on. What
/// is left here is a remote whose names keep disappearing under the transfer, so no
/// listing it takes can be followed, and the records that are missing are named with the
/// remote they were asked of. The command the transfer was taken for names itself
/// ([`complete_refs`], [`transfer_carrying`]) - the message does not pick one of
/// `fetch`/`pull`/`clone`, which is what made a `pull` failure read as a `fetch` one.
fn names_gone(repo: &Repository, branch: Option<&str>, missing: &HashSet<String>) -> anyhow::Error {
    let count = missing.len();
    let records = if count == 1 { "record" } else { "records" };
    let verb = if count == 1 { "was" } else { "were" };
    let remote = repo.remote_url().unwrap_or("<no remote>");
    // The branch is the one this transfer was scoped to, and a transfer that read the
    // listing of every record is not scoped to one: what it asked for is the record set,
    // and the branch a caller reads the answer for is the one the caller names.
    let asked = match branch {
        Some(branch) => format!("origin/{branch}"),
        None => "the remote".to_owned(),
    };
    anyhow::anyhow!(
        "{count} {records} the listing gave for {asked} ({remote}) {verb} gone, and the \
         listing was taken again {MAX_RELISTS} times: {}; run it again",
        named_records(missing)
    )
}

/// Read the remote's listing and carry it, choosing the transport by the remote's URL.
///
/// `branch` is what a caller that reads one ref asks for: only that branch's records are
/// carried, and the ref listing is scoped to it (see [`transfer_carrying`]). `None` is a
/// whole-repository transfer, which is what [`fetch`] runs, and carries every branch the
/// remote names. `clone_from` asks for the same transfer with `None` but takes it itself
/// rather than through this function, so that a clone's failure reads as the clone's (see
/// `clone.rs`). The transport is picked by the URL alone: `http(s)` is
/// [`http_fetch`], an `ssh` URL is [`ssh_fetch`], and anything else is a path on this
/// machine, which is the same-host copy ([`LocalCopy`]) rather than a network transfer.
fn fetch_branches(repo: &Repository, branch: Option<&str>) -> Result<FetchTransfer> {
    let remote_url = repo.remote_url().context("no remote configured")?;
    let transfer = if is_http(remote_url) {
        http_fetch(repo, remote_url, branch)?
    } else if is_ssh(remote_url) {
        ssh_fetch(repo, remote_url, branch)?
    } else {
        // A local remote is a same-host transfer, and what that is - the other end
        // opened, the two locks taken in the one order every transport takes them in, the
        // record trees copied rather than copied byte for byte - has one owner
        // ([`LocalCopy`]); this direction only decides which refs it then points.
        let copy = LocalCopy::reading(repo, Repository::open(remote_url)?)?;
        let remote = copy.remote();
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
        let listing = remote.branch_refs()?;
        let stale = point_at_listing(repo, &listing, &listing, None, true)?;
        // A local transfer carries the remote's source URL like a network one: an answer
        // that depends on the transport makes the same repository disagree with itself
        // depending on how it was reached.
        let source = remote.source_url().map(str::to_owned);
        // One merge rule for every transport, and the locks the copy ran under are given
        // back before the comments are merged: a comment both sides have keeps the state
        // written last, so a local resolve/clear that has not been pushed yet is not
        // reverted by the fetch ([`Repository::import_comments`]).
        copy.finish_reading(repo)?;
        FetchTransfer {
            source,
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

/// Whether this transfer's ref listing is an answer about `branch`.
///
/// `None` - a transfer that reads every record - is always `true`: there is no one branch
/// being judged, so a listing that does not name a particular one says nothing about what to
/// carry. With a branch, the answer is whether the listing names it, which is the question
/// [`fetch_over`] asks before it carries anything: a branch the remote does not name has no
/// records here to take.
pub(crate) fn branch_named_by_the_remote(
    branch: Option<&str>,
    refs: &[(String, CommitHash)],
) -> bool {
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
/// keeps naming it extends it - so the pass has [`MAX_COMPLETION_GROWTH`].
///
/// The rule every counter that spends this budget follows, written once so the four of
/// them cannot drift apart again: **a thing is taken again at most this many times**. A
/// transfer reads its listing once and takes a fresh one for each batch of names the
/// remote says it no longer has (`relists`, in [`carry`]); a branch a completion pass
/// repairs is taken once and at most this many times again (`taken`, in
/// [`complete_refs`]); a listing of every record is walked once and at most this many
/// times again in one pass (`walks`, the same place); and a branch-scoped walk whose
/// branch moved under it is taken again at most this many times (`restarts`, in
/// [`carry`]). Every one of them is compared with `>` against this value.
///
/// Two of them count the takes again (`relists`, `restarts`), so the take after
/// [`MAX_RELISTS`] is the one refused; the other two count every take of the pass
/// (`taken`, `walks`, whose first take is the pass's own first transfer), so the take
/// that spends the last of the budget still happens and what it left decides whether the
/// pass ends as complete or as an error ([`not_carried`]). Both readings allow
/// [`MAX_RELISTS`] takes again, which is why the messages say "taken again
/// {MAX_RELISTS} times": counting transfers instead is what made "after {MAX_RELISTS}
/// transfers" one short of the transfers actually taken.
pub(crate) const MAX_RELISTS: usize = 4;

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
pub(crate) fn listing_branch_moved(
    branch: &str,
    before: &[(String, CommitHash)],
    after: &[(String, CommitHash)],
) -> bool {
    listed_tip(before, branch) != listed_tip(after, branch)
}

/// One transfer: carry what the remote's listing names, then point the refs at it.
pub(crate) fn fetch_over(
    repo: &Repository,
    branch: Option<&str>,
    transport: &mut dyn Transport,
) -> Result<FetchTransfer> {
    // Everything that waits on the remote runs before the write guard is taken:
    // the guard is what a collection pass queues on, so it may only cover the
    // local work that has to stay together, never a transfer whose duration the
    // remote decides (see `Repository::write_guard`). A server that answers
    // `503` is waited out here for the same reason, and no lock of this workspace
    // is held while it happens ([`retry_while_busy`]).
    // This read is the one that may explain itself: no lock of this workspace is held, so
    // the sentence of a failed answer - the one a misspelt remote is reported with - costs
    // no wait anyone else queues on ([`Failure`]).
    let refs = retry_while_busy(|| transport.refs(Failure::Explained))?;
    // `branch` is the branch the caller took this transfer for, or `None` for one that
    // reads every record: the branch a caller needs is not always the checked-out one
    // ([`fetch`] takes every branch a transfer left behind again, and a Foundry
    // workspace is reset to another branch before it pulls).
    // A branch the ref listing does not name has no records here to carry; one it
    // names is listed, and the names of that listing this repository cannot serve
    // are the records the transfer asks for.
    let carry_records = branch_named_by_the_remote(branch, &refs);
    let staging = FetchStaging::new(repo)?;
    // What this transfer reads from the remote besides its records is read here:
    // the refs it applies are read last, under the lock that also covers writing
    // them ([`Repository::lock_remote_refs`]), and what waits on the remote should
    // not sit inside that step.
    let source = transport.source()?;
    let comments = transport.comments()?;
    let carried = if carry_records {
        carry(repo, branch, transport, &staging, refs)?
    } else {
        // Nothing is carried, so no walk reads the refs the pointing is decided from:
        // they are read here, under the lock the refs written from them go in, and the
        // listing this transfer began from is what its pointing is anchored to.
        let anchored = refs.clone();
        let (held, refs) = refs_under_lock(repo, transport)?;
        Carried {
            refs,
            anchored,
            scoped: true,
            complete: true,
            downloaded: false,
            held,
        }
    };
    finish(repo, branch, transport, &staging, carried, source, comments)
}

/// What one transfer carried, and what it read to decide where its refs may point.
///
/// This is the one interface between the two halves of a transfer: the walk of the
/// record listing and the refs read under the lock that writes them. What the walk found
/// is a value ([`Walk`]), and whether the transfer may point a ref, take the listing again
/// or end as complete is decided from that value and the refs - so neither half has to know
/// what the other is doing, and the budget of a transfer has one place to be counted in
/// ([`carry`]).
struct Carried {
    /// The refs of the remote, as the last read under the lock saw them.
    refs: Vec<(String, CommitHash)>,
    /// The refs the pages the walk read were computed under: a ref is pointed only at the
    /// tip this listing named for it, so a branch that moved under the walk stays where it
    /// was (see [`FetchStaging::publish_and_point_at`]).
    anchored: Vec<(String, CommitHash)>,
    /// Whether the listing this transfer read was the branch's own (`scope`) rather than
    /// the listing of every record, which is what says how far its pointing may go.
    scoped: bool,
    /// Whether the transfer carried every name the listings gave.
    complete: bool,
    /// Whether anything was downloaded, which is what decides whether the arrival is
    /// packed afterwards.
    downloaded: bool,
    /// The lock the last ref listing was read under, kept until the refs it implies are
    /// written: a listing and the refs written from it are one step
    /// ([`Repository::lock_remote_refs`]).
    held: FileLock,
}

/// What one walk of the record listing carried.
///
/// A walk is one pass of the pages of one listing: the names it read, the records of them
/// this repository could not serve, and what that says about the transfer - never the refs,
/// which are read by the transfer around it.
struct Walk {
    /// The refs this walk's pages were computed under, kept for the pointing decision.
    anchored: Vec<(String, CommitHash)>,
    /// Whether the listing was the branch's own, as the remote answered it.
    scoped: bool,
    /// Whether the walk carried every name its listing gave: a record a collection pass
    /// removed, or a branch the record listing no longer has, leaves what a branch listing
    /// defines incomplete (see [`FetchStaging::publish_and_point_at`]).
    complete: bool,
    /// The names the remote answered "not found" for during this walk. The listing taken
    /// next is what says whether they are still named, and it answers for all of them at
    /// once, so one collection pass costs one re-listing rather than one per record.
    awaiting: HashSet<String>,
    /// Whether this walk downloaded anything.
    downloaded: bool,
}

/// Carry the records of the remote's listing, and read the refs the pointing is decided
/// from.
///
/// A walk and the refs it is checked against are two steps of one attempt, and an attempt
/// that has to be taken again - because the branch moved under it, or because the listing
/// lost names - is taken from a fresh listing. The two budgets of a transfer are counted
/// here, next to the decisions they bound: `restarts` for a branch-scoped walk whose branch
/// moved under it, and `relists` for listings taken again after names turned out to be gone
/// ([`MAX_RELISTS`] each).
fn carry(
    repo: &Repository,
    branch: Option<&str>,
    transport: &mut dyn Transport,
    staging: &FetchStaging<'_>,
    refs: Vec<(String, CommitHash)>,
) -> Result<Carried> {
    let mut refs = refs;
    let mut awaiting: HashSet<String> = HashSet::new();
    let mut downloaded = false;
    // How many fresh listings this transfer has taken again after names it was given turned
    // out to be gone: one collection pass can remove a batch of records at once, so the
    // budget counts listings taken again, never names lost - [`MAX_RELISTS`] of them, its
    // rule read the way that counter is documented there.
    let mut relists = 0;
    // How many times a branch-scoped walk found its branch moved under it, so the listing
    // was taken again from the tip it has now: [`MAX_RELISTS`] takes again, the same bound
    // and the same rule as `relists` - a transfer that cannot follow a remote moving under
    // it ends without pointing, instead of looping.
    let mut restarts = 0;
    loop {
        let walk = walk(
            repo,
            branch,
            transport,
            staging,
            &refs,
            std::mem::take(&mut awaiting),
        )?;
        downloaded |= walk.downloaded;
        awaiting = walk.awaiting;
        // What the remote's refs say now, read under the lock that also covers writing
        // them: the branches this transfer prunes are the ones this listing does not name,
        // and a listing read before another transfer wrote the ref of a branch the remote
        // gained would delete that branch's ref (`Repository::lock_remote_refs`).
        let (held, now) = refs_under_lock(repo, transport)?;
        refs = now;
        // The pages of a branch-scoped listing are computed from the branch's tip, so a
        // branch that moved under the walk gave it two listings: the walk is taken again
        // from the tip the branch has now, while the budget lasts, and ends without
        // pointing when it does not - never as a failed transfer, because a branch another
        // client is pushing to is not an unreadable answer.
        //
        // The listing of every record is not read against the refs at all: it is computed
        // from the record trees, and a branch that moved under it takes none of its names
        // away - see [`listing_branch_moved`]. Such a branch is simply not pointed, which
        // the pages the walk did read say (`publish_and_point_at` reads each tip against
        // the listing they were computed under), so the walk is never taken again because
        // another client pushed.
        if walk.complete
            && walk.scoped
            && let Some(branch) = branch
            && listing_branch_moved(branch, &walk.anchored, &refs)
        {
            restarts += 1;
            if restarts > MAX_RELISTS {
                // No ref can be pointed at a tip whose listing this transfer could not read
                // to the end, and the records it did carry are still worth having: the
                // transfer ends, says which branches it left, and the next one carries what
                // is missing.
                return Ok(Carried {
                    refs,
                    anchored: walk.anchored,
                    scoped: walk.scoped,
                    complete: false,
                    downloaded,
                    held,
                });
            }
            // A walk taken again reads the remote's refs again, so this listing is not the
            // one that gets written: the lock goes with it.
            continue;
        }
        if awaiting.is_empty() {
            return Ok(Carried {
                refs,
                anchored: walk.anchored,
                scoped: walk.scoped,
                complete: walk.complete,
                downloaded,
                held,
            });
        }
        relists += 1;
        if relists > MAX_RELISTS {
            return Err(names_gone(repo, branch, &awaiting));
        }
    }
}

/// Walk the record listing once, staging every record of it this repository cannot serve.
fn walk(
    repo: &Repository,
    branch: Option<&str>,
    transport: &mut dyn Transport,
    staging: &FetchStaging<'_>,
    refs: &[(String, CommitHash)],
    awaiting: HashSet<String>,
) -> Result<Walk> {
    // The refs this walk's pages are computed under, kept for the pointing decision at the
    // end of the transfer.
    let anchored = refs.to_vec();
    // The listing read by this walk answers for every name the previous one lost. One it no
    // longer names is what a collection pass took, and it is not asked for again; one it
    // does name is a name the remote still claims to have, so a 404 for it fails the
    // transfer below.
    let mut confirming = awaiting;
    let mut awaiting: HashSet<String> = HashSet::new();
    let mut downloaded = false;
    // Whether the transfer carried every name the listing gave. A record a collection pass
    // removed, or a branch the record listing no longer has, leaves what a branch listing
    // defines incomplete: see `publish_and_point_at`.
    let mut complete = true;
    // What the reference pointing may cover: only a branch-scoped listing keeps the
    // transfer to one branch, and a server that answered the unscoped listing as a fallback
    // handed over every record instead.
    let mut scoped = true;
    // Where the next page of the listing starts: `None` asks for the first page, and a page
    // that names no next one is the last of the listing.
    let mut after: Option<String> = None;
    // How many pages of one listing this walk has read: the remote decides where a page
    // ends, so how many pages there are has a budget of its own (`MAX_LISTING_PAGES`,
    // counted by `count_listing_page`).
    let mut pages = 0;
    loop {
        count_listing_page(&mut pages)?;
        let (listing, next, listed) = match transport.listing(branch, after.as_deref())? {
            RecordListing::Names {
                listing,
                next,
                scoped: listed,
            } => (listing, next, listed),
            // The branch is gone between the ref listing and the record listing: there is
            // nothing of it to carry, and none of its refs can be pointed at a commit this
            // transfer did not bring.
            RecordListing::MissingBranch => {
                // A branch the ref listing named was not listed, so what it defines was not
                // carried either: the ref is only pointed at a commit this repository can
                // serve in full (see `publish_and_point_at`).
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
            // A name this listing gave: whatever the remote answers for it, this listing is
            // not what lost it.
            let listed_now = confirming.remove(&relative);
            // What is asked is whether this repository *serves* the name, and not whether a
            // file stands on it: a loose file that names a record without being it is
            // repaired by carrying the record, the way the local transport repairs it by
            // taking every record it copies (`Repository::serves_listed`).
            if staging.holds(&relative)? || repo.serves_listed(&relative)? {
                continue;
            }
            // The one step that talks to the other end for a record. The transport answers
            // `None` for "the remote does not have that name" and an error for anything
            // else, and the judgement below is the same over both protocols: a name from the
            // listing can be gone by the time it is asked for (a repack replaces the pack
            // that held it, a collection pass removes what no ref and no table reaches), and
            // only that answer may be followed with a fresh listing. A 500, a 403 or a
            // refused path is about the request, and treating it as a stale name would drop
            // the records it carried and let the transfer end as if it had succeeded.
            let Some(bytes) = transport.record(&relative)? else {
                // The listing taken again still names it: nothing a collection pass took is
                // named by the listing that follows it, so this is a listing no transfer can
                // satisfy. Asking again would never end, and dropping it would end the
                // transfer as if it had carried everything it was given.
                if listed_now {
                    // The caller this transfer was taken for names the command it is part
                    // of, so a message that hardcoded one of them read a `pull` or a
                    // `clone` failure as a `fetch` one.
                    bail!("{relative}: gone, and a fresh listing still names it");
                }
                // One fresh listing answers for every name lost under this one, so the walk
                // goes on and the listing is taken again after it ends.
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
    Ok(Walk {
        anchored,
        scoped,
        complete,
        awaiting,
        downloaded,
    })
}

/// Point the refs at what the transfer carried, and answer what it did.
fn finish(
    repo: &Repository,
    branch: Option<&str>,
    transport: &mut dyn Transport,
    staging: &FetchStaging<'_>,
    carried: Carried,
    source: Option<String>,
    comments: Option<Vec<u8>>,
) -> Result<FetchTransfer> {
    let Carried {
        refs,
        anchored,
        scoped,
        complete,
        downloaded,
        held,
    } = carried;
    // Only what this transfer carried may move a ref: see `publish_and_point_at`.
    let scope = if scoped { branch } else { None };
    let stale = staging.publish_and_point_at(&held, &refs, &anchored, scope, complete)?;
    // The refs the remote's branch set implies are written: another transfer may read that
    // branch set and apply it now.
    drop(held);
    // The session is closed only once the ref lock is given back. `finish` waits for the
    // `ssh` child to exit - a wait whose length the remote decides, with no timeout - and the
    // ref lock is behind every `fetch`, `pull` and `push` of this workspace: a peer that
    // stops answering after its last byte would otherwise stop all of them, with no output
    // (the heartbeat says nothing while it waits in the lock). The lock covers "read the
    // remote's listing, then point and prune from it", which is over by here; closing a pipe
    // is not part of it. Over HTTP the session has nothing to close.
    transport.finish()?;
    // The remote's source URL is read by every transfer, so every transfer writes it
    // back: only `clone` consumed it before, which made the request pointless on
    // `fetch`/`pull` and left an existing workspace reading the URL its remote had when
    // it was cloned (`arche source set-url` on the remote never reached it). Writing the
    // same value `clone` writes is what makes the two agree.
    if let Some(source) = source.as_deref()
        && repo.source_url() != Some(source)
    {
        repo.set_source_url(source)?;
    }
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

/// The remote's refs, read under the lock the refs written from them go in.
///
/// The last ref listing of a transfer and the refs it implies are one step
/// ([`Repository::lock_remote_refs`]), so the read is made while that lock is held. A server
/// that answers `503` is a wait whose length the remote decides, though, and no such wait may
/// be spent inside the lock: another `fetch`, `pull` or `push` of this workspace queues on it
/// while it is held, whatever repository the busy server serves. Every attempt therefore
/// takes the lock, asks once, and gives the lock back as it returns - so the wait
/// [`retry_while_busy`] takes between two attempts is taken with nothing held, and what the
/// lock's waiters wait for is one ref request rather than the remote's whole retry schedule.
///
/// The body of a failed answer is the same kind of wait, and it is not read here: this read
/// asks with [`Failure::Status`], so a peer that sends its status and then stops cannot hold
/// the lock open with it. Nothing is lost by that, because this is the *second* ref listing of
/// the transfer - the first one, made before any lock was taken, is where a remote that names
/// no repository is explained - and a listing read here only happens after that one was
/// answered.
fn refs_under_lock(
    repo: &Repository,
    transport: &mut dyn Transport,
) -> Result<(FileLock, Vec<(String, CommitHash)>)> {
    retry_while_busy(|| {
        let held = repo.lock_remote_refs()?;
        // A busy answer gives `held` back with the early return, before the wait.
        let refs = transport.refs(Failure::Status)?;
        Ok((held, refs))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use arche_core::Hash32;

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
}
