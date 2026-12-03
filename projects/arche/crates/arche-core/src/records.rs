//! The version of a repository's record set.
//!
//! A listing of a repository names every record it holds, and computing it walks
//! the commit chain, the record trees and the pack indexes ([`crate::listing`]).
//! Serving the pages of one listing therefore needs to know whether the answer it
//! already has still describes the repository in front of it, and that has to cost
//! one read, not a walk: a page is bounded, the number of pages is not.
//!
//! None of the trees a record lives in can answer that on its own. A record is
//! stored under a three-level fanout path (`objects/<aa>/<bb>/<hash>`), so adding,
//! removing or renaming one inside a leaf directory changes that directory - and
//! nothing above it, once the 256 first-level directories are there. The pack
//! directory is no better: the records of a repository are in four directories
//! (`objects/`, `symbols/`, `commits/` and `packs/`), a change to the set moves
//! what is in several of them at once - a publication renames a pack in, a repack
//! renames the set it built in and removes the loose files it collected - and none
//! of the four says "the set changed": each says what is in it. The packs
//! directory does answer for the packs it holds, which is what a lookup of one
//! record is confirmed by ([`crate::pack::hashes`], [`crate::pack::contains`]); it is
//! the set of records across every tree that no one directory answers for.
//!
//! So the record set carries its own version: a file of three numbers - the identity of
//! the record set it describes (written when the file is made), how many changes have
//! been recorded on it, and how many operations are changing it right now. The identity
//! is what keeps a repository that was removed and built again in the same directory from
//! being read as the version of the one it replaced; the change count only ever grows, so
//! the version is never handed out twice; and the third number is what answers "is any of
//! this still moving", in the same read ([`Version::settled`]).
//!
//! The count is a number in the file, not the length of the file. What a version has
//! to answer is "does this differ from the one a listing was computed at", and a
//! count that lives in a fixed-size slot answers that for a file that never grows:
//! counting by appending a byte would make the file's size the sum of every record
//! a repository ever moved, which is far more than the number of records it holds
//! and has no way back down.
//!
//! A change is one *operation*, not one record. An edit, a commit, a publication, a
//! repack or a collection pass writes many records, and a listing computed before it is
//! stale whatever the number written, so the operation records one change when it starts
//! writing ([`Operation`]) instead of one per record - which is what a push of ten
//! thousand records used to pay, three system calls and an exclusive lock at a time.
//!
//! One change for a whole operation is only sound because an operation also says it is
//! *running*: it counts itself into the same file, with its change, before the first of
//! its records lands, and gives the count back once the last one is in the tree
//! ([`Operation::writing`], [`InFlight`]). [`Version::settled`] is that count read out of
//! the version, and it answers whether any operation is between the two states the
//! version stands for. A listing computed while one is running describes a record set
//! halfway through a publication or a collection - neither the state before the operation
//! nor the one after it - so it must not be kept as the answer for the version it read
//! ([`crate::listing`] drops such an answer instead of storing it), and a request that
//! comes in while an operation runs is answered from a fresh walk. Without that, a
//! collection pass would leave a re-read listing naming the records it has just removed,
//! which is exactly what a transfer asks a fresh listing to repair.
//!
//! A count in a file outlives the process that wrote it, and an operation that is killed
//! never gives its count back. So an operation also holds a lease, an operating system
//! lock on a file of its own, for as long as it writes: the kernel releases that lock when
//! the holder ends however it ends, so a count that nothing holds the lease for is the
//! count of an operation whose process is gone, and the reader that finds it clears it
//! ([`settle`]). Nothing has to be reaped for that answer to be right, and no reader queues:
//! the lease is only *probed*, and only when the count says an operation is running. The
//! names collect themselves as well, without a pass of their own: an operation removes its
//! own when it ends, a reader removes the ones whose count it cleared ([`clear`]), and one a
//! kill left before the operation counted itself goes when the next operation begins
//! ([`sweep_leases`]) - so a repository that is only ever read keeps them until its next
//! write, and the single lease file an earlier version shared goes when the repository is
//! opened ([`retire_legacy_lease`]).
//!
//! That probe is not how an operation is *detected* - the count is - and it is asked with
//! the side that excludes nobody: each operation has a lease file of its own and holds it
//! exclusively, so a reader asks "is anybody there" with the *shared* side, which any
//! number of readers take at the same time. Two readers probing together get the same
//! answer, and neither of them is taken for an operation by the other - which is what the
//! exclusive side would make of them, on the very lock the writers hold. A lease file also
//! only gets its name once the lock is there ([`crate::util::Lease`]), so a lease file is
//! never found half-made.
//!
//! Several operations run at the same time and each has its own lease, which is why no
//! operation waits for a reader's probe: the file a reader looks at belongs to one
//! operation that already holds it, and the one an operation is about to take does not
//! exist yet.
//!
//! Every producer of records records its change through [`Operation`], which is what an
//! operation - an edit, a commit, a publication of a staging area, a repack, a collection
//! pass, a transfer that copies record trees into a local remote - holds for as long as it
//! writes: the loose stores record their writes through it ([`Operation::writing`]), the
//! passes do the same for the files they move, and a same-machine transfer takes every
//! record it carries through those same calls
//! ([`Repository::adopt_record`](crate::object::repo::Repository::adopt_record),
//! [`Repository::publish_packs_of`](crate::object::repo::Repository::publish_packs_of)), so
//! it has nothing of its own to report. A producer that forgets it leaves the version
//! standing at a change that did not happen: nothing fails, and a listing computed before
//! the change stays the answer for it - so this is where a new way of writing records has
//! to look.
//!
//! Writing the version is a read and a write of the same slots, so it is one step: two
//! writers that read the same count and both wrote it back would hand the same
//! version out twice, and a listing computed before the second change would match it.
//! The step is taken under a lock file of its own, and the file is published whole
//! ([`crate::util::write_atomic`]), so a reader sees the old numbers or the new ones.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};

use crate::util::{Lease, LeaseState, lock_file, unique_session_id, write_atomic};

/// The file that counts the changes to the record set of the same directory.
const VERSION_FILE: &str = "records.version";

/// The lock that makes one change out of two writers of that file.
const VERSION_LOCK: &str = "records.lock";

/// The directory of the leases operations hold while they change the record set: one file
/// per operation, named after the operation and held exclusively by it.
const LEASES_DIR: &str = "records.leases";

/// The name an operation's lease carries. It is also what tells a lease from anything else
/// that ends up in [`LEASES_DIR`] - the lock that serialises the names of its leases.
const LEASE_PREFIX: &str = "pass-";

/// The one lease file an earlier version kept, shared by every operation of a record set.
/// This version reads nothing from it and holds nothing on it: all that is left of it is the
/// name to remove ([`retire_legacy_lease`]).
const LEGACY_PASS_FILE: &str = "records.pass";

/// One number of a record set file: its identity, its change count or its operation count.
const NUMBER_BYTES: usize = 8;

/// How many bytes one record set file holds: its identity, its change count and how many
/// operations are changing it.
///
/// Fixed, so the file a long-lived repository keeps is the same size as the one a new
/// repository writes, whatever either of them has been through.
const VERSION_BYTES: usize = 3 * NUMBER_BYTES;

fn version_path(dir: &Path) -> PathBuf {
    dir.join(VERSION_FILE)
}

fn leases_dir(dir: &Path) -> PathBuf {
    dir.join(LEASES_DIR)
}

/// The version of a repository's record set.
///
/// `changes` is what a listing is keyed on: how many changes were recorded, which
/// only ever grows. `identity` is the record set the count belongs to, so a
/// repository that was removed and built again in the same directory cannot be read
/// as the version of the one before it. `moving` is how many operations are changing
/// the set right now, which is the other half of what a listing has to know
/// ([`Version::settled`]).
///
/// The three are one file and one read, so the two halves of that answer are never about
/// two different moments: an operation that started and ended in between cannot leave a
/// version with a "settled" that belongs to the state around it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Version {
    identity: u64,
    changes: u64,
    moving: u64,
}

impl Version {
    /// The version of a record set no change was ever recorded for.
    const UNWRITTEN: Self = Self {
        identity: 0,
        changes: 0,
        moving: 0,
    };

    /// How many changes to this record set have been recorded.
    pub fn changes(&self) -> u64 {
        self.changes
    }

    /// Whether an operation is counted as changing this record set right now.
    ///
    /// This is the count the version carries, without the lease probe [`Version::settled`]
    /// makes: what it answers is whether this version is one a writer is between. A count
    /// whose operation was killed reads the same as a live one, so this is no answer to
    /// "is this record set standing still" - every reader that keeps an answer computed at
    /// a version asks [`Version::settled`] ([`crate::listing`], [`crate::pack`]), which
    /// compares the count and, only when it names operations, the leases.
    pub(crate) fn moving(&self) -> bool {
        self.moving > 0
    }

    /// Whether this version and `other` name the same record set at the same change,
    /// whatever either of them says about the operations changing it.
    ///
    /// Clearing the count a killed operation left behind writes the version again with the
    /// same identity and the same changes ([`settle`]), so this is what tells a version
    /// read before that from one read after it.
    pub(crate) fn same_records_as(&self, other: Self) -> bool {
        self.identity == other.identity && self.changes == other.changes
    }

    /// Whether the record set this version names is standing still: no operation is
    /// changing it.
    ///
    /// The count in the version is the answer, and it comes with the version, so asking
    /// costs nothing beyond the read a listing makes anyway - no lock, no second read. A
    /// count can only be wrong in one direction, by naming an operation whose process was
    /// killed before it gave the count back, and only that case goes on to the lease
    /// ([`settle`]).
    pub fn settled(&self, dir: &Path) -> bool {
        self.moving == 0 || settle(dir)
    }
}

/// The version of the record set of `dir`.
///
/// A repository that has never recorded a change - one written by a version that did
/// not keep this file - is at zero: the records it has are the content version zero
/// stands for, and the first change made by this version moves it past that.
pub fn version(dir: &Path) -> Version {
    // A file of another length is one a writer is inside of, one this build does not
    // know, or the append-only form an earlier record set used: the version is not
    // knowable from it, and zero is the answer that says "compute it again" rather
    // than one a cache can match.
    std::fs::read(version_path(dir))
        .ok()
        .as_deref()
        .and_then(decode)
        .unwrap_or(Version::UNWRITTEN)
}

/// The version a record set file holds, or `None` for a file this build cannot read.
fn decode(bytes: &[u8]) -> Option<Version> {
    if bytes.len() != VERSION_BYTES {
        return None;
    }
    let number = |at: usize| {
        Some(u64::from_le_bytes(
            bytes[at..at + NUMBER_BYTES].try_into().ok()?,
        ))
    };
    Some(Version {
        identity: number(0)?,
        changes: number(NUMBER_BYTES)?,
        moving: number(2 * NUMBER_BYTES)?,
    })
}

/// Record that the record set of `dir` changed.
///
/// One call is one change, however many records the operation behind it moved: see
/// the module documentation for why that is the count a listing is keyed on. An operation
/// takes this step once for all of its records ([`Operation`]), so this is rarely the call
/// a producer makes directly - it is one of a record set changed by something that is not
/// one write.
pub fn changed(dir: &Path) -> Result<()> {
    amend(dir, after_change)
}

/// The version one more change names.
fn after_change(current: Version) -> Version {
    Version {
        // A file that names no record set - a first change, or one whose count is not
        // readable - starts one: a new identity is what keeps a listing computed over
        // the record set before it from matching the version of one that replaced it.
        identity: if current.identity == 0 {
            identity()
        } else {
            current.identity
        },
        changes: current.changes.saturating_add(1),
        moving: current.moving,
    }
}

/// The version one more operation changing the record set names: a change of its own, and
/// one more operation the set is moving under.
fn after_begin(current: Version) -> Version {
    Version {
        moving: current.moving.saturating_add(1),
        ..after_change(current)
    }
}

/// The version an operation that has finished changing the record set names: it gives its
/// count back and moves no change of its own.
fn after_end(current: Version) -> Version {
    Version {
        moving: current.moving.saturating_sub(1),
        ..current
    }
}

/// Take one step of the version of the record set of `dir`.
///
/// The numbers are read and written under [`VERSION_LOCK`], so two writers cannot hand the
/// same version out twice - a count both of them read and wrote back would leave a listing
/// computed before the second change matching the version it was computed at - and the file
/// is published whole ([`crate::util::write_atomic`]), so a reader sees the old numbers or
/// the new ones and never a half-written number.
fn amend(dir: &Path, step: impl FnOnce(Version) -> Version) -> Result<()> {
    let _lock = lock_file(&dir.join(VERSION_LOCK))?;
    publish(dir, step(version(dir)))
}

/// Write `version` as the version of the record set of `dir`, from the holder of
/// [`VERSION_LOCK`].
fn publish(dir: &Path, version: Version) -> Result<()> {
    let mut bytes = [0u8; VERSION_BYTES];
    bytes[..NUMBER_BYTES].copy_from_slice(&version.identity.to_le_bytes());
    bytes[NUMBER_BYTES..2 * NUMBER_BYTES].copy_from_slice(&version.changes.to_le_bytes());
    bytes[2 * NUMBER_BYTES..].copy_from_slice(&version.moving.to_le_bytes());
    write_atomic(&version_path(dir), &bytes, &dir.join("tmp"))
        .with_context(|| format!("record a change of the record set in {}", dir.display()))
}

/// The change one operation makes to the record set of a directory.
///
/// A record set is written by operations, not by records: an edit that saves the objects
/// it changed, a commit, a publication of a staging area, a repack, a collection pass, a
/// transfer that copies record trees in. What a listing has to see is that the set changed
/// at all - it names what is there, and a name that arrived is a name it does not hold -
/// so one change recorded before the first record lands is what any number of records cost
/// ([`changed`]), and the lease it takes is held until the last write, so a listing
/// computed while the operation runs is never kept. One change per record would make `arche
/// add` pay that per object: an fsync of the record, an exclusive lock of the version and a
/// second fsync of the version, which is the cost that sinks from "publish this table" to
/// "every record of the repository" as soon as several writers share one repository.
///
/// [`Repository::write_guard`](crate::object::repo::Repository::write_guard) is what opens
/// one - it is also the lock that keeps a collection pass out of the operation - and drops
/// it when the operation ends, which gives the operation count back, releases the lease and
/// ends the version this operation is counted at. The loose stores record their writes through it ([`Self::writing`]), so a
/// record written outside any operation keeps the standalone behaviour it had: one change
/// for the one record it writes.
///
/// Two operations of one repository share the state only when two threads share the
/// `Repository` they were opened on: the lease is held until the last of them closes and
/// the change is recorded once, which is the same answer for both - neither a version nor
/// a listing can tell their writes apart. A write one of them covers is part of the
/// operation until it has landed, not until the guard that started it closes ([`Self::writing`]):
/// the version names a record set that does not hold that record yet, so the last guard may
/// close while it is still on its way to the tree and the lease is held until it arrives.
#[derive(Debug)]
pub struct Operation {
    dir: PathBuf,
    state: Mutex<State>,
}

#[derive(Debug, Default)]
struct State {
    /// How many guards of this operation are open; the outermost one owns the lease.
    open: usize,
    /// How many writes this operation covers that have not landed yet.
    landing: usize,
    /// The lease, taken with the operation's one change and released with the last guard.
    lease: Option<Pass>,
    /// Whether this operation has already recorded its change.
    noted: bool,
}

impl State {
    /// Whether this operation is still changing the record set: a guard is open, or a write
    /// it covers is on its way to the tree.
    fn running(&self) -> bool {
        self.open > 0 || self.landing > 0
    }

    /// End the operation: give its count back, release the lease, and make the next guard
    /// a new operation.
    ///
    /// The count is given back first, so the record set is settled (and the version final)
    /// before the lease that names the operation goes. A count that could not be written
    /// back is not lost: the lease is free from here on, so the next reader that finds the
    /// count probes it, sees nobody holding it, and clears it ([`settle`]).
    fn end(&mut self, dir: &Path) {
        if self.noted {
            let _ = amend(dir, after_end);
            self.noted = false;
        }
        self.lease = None;
    }
}

impl Operation {
    /// The operation of the record set of `dir`.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            state: Mutex::new(State::default()),
        }
    }

    /// The directory whose record set this operation writes.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Open one guard of this operation.
    ///
    /// An operation that is opened once and closed once is the usual case; a guard taken
    /// inside another one of the same operation (a publication inside the push that
    /// publishes it) is the same operation, and its change is recorded once.
    pub fn open(&self) {
        self.lock().open += 1;
    }

    /// Close one guard; the last one ends the operation once its writes have landed.
    pub fn close(&self) {
        let mut state = self.lock();
        state.open = state.open.saturating_sub(1);
        // A guard can close while a write this operation covers is still landing - the two
        // threads of one `Repository` handle - and the change that write is covered by names
        // a record set that does not hold it yet. Releasing the lease there would let a
        // listing computed in that window be kept as the answer for the version, with the
        // record missing from it for as long as nothing else moves the version. So the
        // operation ends when the last write lands ([`InFlight`]), not when the last guard
        // closes.
        if !state.running() {
            state.end(&self.dir);
        }
    }

    /// Write one record - or move one - with the change it makes accounted for.
    ///
    /// Inside an operation, the change and the lease are taken before the record lands:
    /// the version has to name the record set the operation is producing before the first
    /// record of it is there, or a listing computed in between would be kept as the answer
    /// for a set that no longer is. Every later record of the same operation costs one lock
    /// of this handle and nothing on disk.
    ///
    /// The lease outlives the write as well as the guards: an operation is still changing
    /// the record set while one of its records is on its way to the tree, so the last guard
    /// closing in another thread does not end it before that record has landed ([`InFlight`]).
    ///
    /// A write outside any operation is an operation of its own, and it records its change
    /// once the record is there: nothing else is part of it, so no lease has to be held
    /// across the write, and a listing computed before it is one the new version no longer
    /// describes.
    pub fn writing(&self, write: impl FnOnce() -> Result<()>) -> Result<()> {
        let covered = {
            let mut state = self.lock();
            if !state.running() {
                false
            } else {
                self.record(&mut state)?;
                state.landing += 1;
                true
            }
        };
        if !covered {
            write()?;
            return changed(&self.dir);
        }
        // The count is given back by the drop, so a write that fails - or panics - still
        // ends the operation it belonged to.
        let landing = InFlight { operation: self };
        let result = write();
        drop(landing);
        result
    }

    /// Record this operation's one change, if it has not been recorded yet.
    ///
    /// The lease comes first: it is what makes the count this step writes mean "an
    /// operation that is here", and it has to be held before the version says the record
    /// set is moving. A reader that saw the count before the lease would be looking at a
    /// count nothing holds and would clear it.
    fn record(&self, state: &mut State) -> Result<()> {
        if state.noted {
            return Ok(());
        }
        state.lease = Some(Pass::begin(&self.dir)?);
        amend(&self.dir, after_begin)?;
        state.noted = true;
        Ok(())
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // A poisoned lock cannot mean the record set is wrong - a panic elsewhere is not a
        // reason to fail a write - so the state is used as it stands, exactly like the
        // snapshot cache in the repository.
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// One write an operation covers, until it lands.
///
/// The change an operation records names the record set its records are landing in, so the
/// lease has to outlive every one of them and not only the guards that are open. Dropping
/// this is what gives the write back: a write that was the last thing the operation had to
/// do ends it, and one that was not leaves the operation running as it was - including a
/// write that failed, because the change it was covered by is still recorded (an extra
/// change costs a recomputed listing, a missing one would serve a stale answer).
struct InFlight<'a> {
    operation: &'a Operation,
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        let mut state = self.operation.lock();
        state.landing = state.landing.saturating_sub(1);
        if !state.running() {
            state.end(&self.operation.dir);
        }
    }
}

/// The lease an operation holds while it changes the record set of `dir`.
///
/// The count in the version ([`Version::settled`]) says an operation is changing the set;
/// this lock is what says that operation is still there. It is one file per operation
/// ([`LEASES_DIR`]), held *exclusively* by the operation that made it and for as long as the
/// operation writes - past its last guard while one of the writes it covers is still landing
/// ([`Operation::writing`], [`InFlight`]). Several operations run at the same time, and each
/// has a file of its own, so they never queue behind each other or behind a reader's probe.
///
/// The exclusive side is also what makes the question a reader asks answerable without
/// locking anything: "does anybody hold this" is the *shared* side, which a live operation's
/// lease refuses and a lease nobody holds grants ([`probe`]).
///
/// It lives with the process, so a killed operation leaves nothing to repair: the kernel
/// releases the lock, and the count left behind is one no operation holds the lease for,
/// which is what [`settle`] clears on the way to its answer. The file it leaves is what
/// [`sweep_leases`] removes from the directory - the next operation to begin collects it.
/// Nothing outside this module takes one, because the count and
/// the leases are only sound together.
#[derive(Debug)]
struct Pass {
    /// The lease itself: dropping it removes the name and releases the lock the name stands
    /// for ([`crate::util::Lease`]).
    _lease: Lease,
}

impl Pass {
    /// Take the lease of an operation that is about to change the record set of `dir`.
    ///
    /// The name carries the operation - pid, clock and a counter, so no two operations of
    /// this process share one - and appears only once the lock is held, so a reader that
    /// finds a lease file is looking at a file whose operation holds it, or at one whose
    /// operation is gone, never at one in between ([`crate::util::Lease::take`]). Leases an
    /// operation killed before it counted itself left behind are collected here: no count
    /// names them, so no [`clear`] would ever reach them.
    fn begin(dir: &Path) -> Result<Self> {
        sweep_leases(dir);
        let path = leases_dir(dir).join(unique_session_id(LEASE_PREFIX));
        let Some(lease) = Lease::take(&path, &dir.join("tmp"))? else {
            // The name is this process's own, so another holder on it is no name of this
            // operation: an operation without a lease may not count itself as running.
            bail!(
                "could not lease a record set change under {}",
                leases_dir(dir).display()
            );
        };
        Ok(Self { _lease: lease })
    }
}

/// Whether the record set of `dir` is standing still: no operation is changing it.
///
/// A reader asks this before it keeps a listing ([`crate::listing`]): an answer computed
/// while an operation runs may name a record the operation has just removed, and keeping it
/// would serve that name until the next change. The answer is the operation count in the
/// version, which is one read of the file a listing reads anyway; see
/// [`Version::settled`]. This form re-reads the version, for a caller that has only the
/// directory.
pub fn settled(dir: &Path) -> bool {
    version(dir).settled(dir)
}

/// Whether a live operation holds a lease of the record set of `dir`, and clear the count of
/// one that does not.
///
/// Reaching this means the version names operations, so there are two possibilities: one of
/// them holds its lease and is running, or the count was left behind by a killed operation.
/// The second is cleared here - it is the only thing that would keep this repository's
/// listing cache shut until its next write - and the record set is settled again.
///
/// The leases are probed first and without a lock, because "an operation is running" is the
/// whole answer and needs nothing else: only the count a dead operation left behind has to be
/// written, and that happens under [`VERSION_LOCK`], with the leases probed again while it is
/// held. An operation takes its lease before it counts itself ([`Operation::record`]), so a
/// count cleared here is never one a live operation made - and one that starts in between is
/// seen, because the lease it takes is one the second probe asks for.
fn settle(dir: &Path) -> bool {
    match probe(dir) {
        // An operation is here, or the count cannot be told from one that is: either way the
        // record set is not one to keep an answer for. Only a recomputed listing is lost by
        // the second, and a lease that cannot be probed is one no holder could take either,
        // so nothing can change the record set while that lasts.
        LeaseState::Held | LeaseState::Unknown => false,
        LeaseState::Free => clear(dir),
    }
}

/// Clear the count a killed operation left behind, if it is still there and still nobody's.
fn clear(dir: &Path) -> bool {
    // The version cannot be written, so its count cannot be repaired either: an answer of
    // "not settled" costs a listing computed again, a wrong one costs correctness.
    let Ok(_lock) = lock_file(&dir.join(VERSION_LOCK)) else {
        return false;
    };
    let current = version(dir);
    if current.moving == 0 {
        return true;
    }
    if !matches!(probe(dir), LeaseState::Free) {
        return false;
    }
    // Best effort: a count that cannot be cleared is cleared by the next reader that finds
    // the leases free, and this answer is sound either way.
    let _ = publish(
        dir,
        Version {
            moving: 0,
            ..current
        },
    );
    // The leases this count named are those of operations that are gone, and the name of one
    // is what every later reader would probe for as long as it lasts: they go with the count.
    // An operation that starts from here has a lease of its own and holds it, so it is not
    // one of these.
    sweep_leases(dir);
    true
}

/// Probe the leases of the record set of `dir`, without keeping anybody out.
///
/// An operation holds its lease exclusively, so the shared side is what a reader asks with
/// ([`crate::util::Lease::state`]): any number of readers take it on the same lease at the
/// same time, so two of them never read each other's probe as an operation, and a probe is
/// refused at once by a live operation's lock instead of waiting for it.
fn probe(dir: &Path) -> LeaseState {
    let entries = match std::fs::read_dir(leases_dir(dir)) {
        Ok(entries) => entries,
        // No lease directory means no operation ever took a lease here, and certainly none
        // holds one now.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return LeaseState::Free,
        Err(_) => return LeaseState::Unknown,
    };
    for entry in entries {
        let Ok(entry) = entry else {
            return LeaseState::Unknown;
        };
        // A lease is a file named after the operation that made it; anything else in the
        // directory is not one this version made, and says nothing about the operations the
        // count names.
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !name.starts_with(LEASE_PREFIX) {
            continue;
        }
        match entry.file_type() {
            Ok(file_type) if !file_type.is_file() => continue,
            Ok(_) => {}
            Err(_) => return LeaseState::Unknown,
        }
        match Lease::state(&entry.path()) {
            LeaseState::Held => return LeaseState::Held,
            LeaseState::Free => {}
            LeaseState::Unknown => return LeaseState::Unknown,
        }
    }
    LeaseState::Free
}

/// Remove the leases of operations that are gone.
///
/// An operation removes its own name when it ends ([`Pass`]), and [`clear`] removes the ones
/// its count named, so this is what collects the lease of an operation that was killed
/// before it counted itself: no count names it, so no reader's [`clear`] would ever reach
/// it, and without this a repository would keep one file per such kill for its life.
fn sweep_leases(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(leases_dir(dir)) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !name.starts_with(LEASE_PREFIX) {
            continue;
        }
        // Best effort: a lease that is held is an operation running, and one that cannot be
        // asked about or removed is left for the next sweep, which costs a reader one probe.
        Lease::collect(&entry.path(), &dir.join("tmp"), || {});
    }
}

/// Remove the one lease file an earlier version of the record set shared.
///
/// A record set written before this version kept a single `records.pass` that every operation
/// of the repository held *shared*; this version gives each operation a file of its own under
/// [`LEASES_DIR`] and reads the old name nowhere. It is a leftover and nothing else, so it is
/// removed when the record set is opened - which is also the only moment a repository that is
/// never written to gets it collected, since no operation would come along to sweep it.
pub(crate) fn retire_legacy_lease(dir: &Path) {
    // Best effort, like the sweep of `tmp/` at open: a repository mounted or checked out
    // read-only cannot remove it, and nothing but the file itself depends on the removal.
    let _ = std::fs::remove_file(dir.join(LEGACY_PASS_FILE));
}

/// A value no other record set file of this process gets.
///
/// The identity only has to differ from the file it replaces, so the clock and the
/// pid are enough; the counter separates two files made in the same tick.
fn identity() -> u64 {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or_default();
    nanos ^ (u64::from(std::process::id()) << 32) ^ COUNTER.fetch_add(1, Ordering::Relaxed)
}

/// The lease a killed operation leaves behind: its name is there and the kernel gave the lock
/// back with the process, so nothing holds it. A name is published only under its holder's
/// lock ([`Lease::take`]), which is why a kill is what an unheld name means.
#[cfg(test)]
pub(crate) fn killed_lease(dir: &Path) {
    std::fs::create_dir_all(leases_dir(dir)).unwrap();
    let path = leases_dir(dir).join(unique_session_id(LEASE_PREFIX));
    std::fs::write(&path, b"").unwrap();
}

/// The record set of `dir` left the way a killed operation leaves it: the version counts an
/// operation as changing it, and the lease that count names is one nobody holds.
///
/// A reader that asks "is this record set standing still" has to answer by the leases and not
/// by the count alone ([`Version::settled`]), or it never keeps an answer again for a
/// repository whose writer was killed once.
#[cfg(test)]
pub(crate) fn a_killed_operation_left_its_count(dir: &Path) {
    killed_lease(dir);
    amend(dir, after_begin).unwrap();
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Barrier, mpsc};

    use tempfile::TempDir;

    use super::*;

    /// The leases one record set holds: the names of the operations changing it.
    fn leases(dir: &Path) -> Vec<PathBuf> {
        let Ok(entries) = std::fs::read_dir(leases_dir(dir)) else {
            return Vec::new();
        };
        entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with(LEASE_PREFIX))
            })
            .collect()
    }

    /// The version counts changes and never goes back: a listing cached for one
    /// version cannot be handed the content of another.
    #[test]
    fn a_change_moves_the_version_and_nothing_moves_it_back() {
        let temp = TempDir::new().unwrap();
        assert_eq!(
            version(temp.path()).changes(),
            0,
            "a repository with no recorded change is zero"
        );
        changed(temp.path()).unwrap();
        assert_eq!(version(temp.path()).changes(), 1);
        changed(temp.path()).unwrap();
        assert_eq!(version(temp.path()).changes(), 2);
    }

    /// The version is a property of the directory, not of the handle that read it:
    /// another process appends and the next read sees it.
    #[test]
    fn a_change_made_elsewhere_is_read_here() {
        let temp = TempDir::new().unwrap();
        let first = version(temp.path());
        // Stands for another process: the file is the whole state.
        changed(temp.path()).unwrap();
        assert_ne!(version(temp.path()), first);
    }

    /// A repository rebuilt in the same directory counts its changes from zero again,
    /// and that count is not read as the version it had before: the file that records
    /// it is a new one.
    #[test]
    fn a_record_set_started_again_is_not_the_version_it_replaced() {
        let temp = TempDir::new().unwrap();
        changed(temp.path()).unwrap();
        changed(temp.path()).unwrap();
        let before = version(temp.path());
        std::fs::remove_file(version_path(temp.path())).unwrap();
        changed(temp.path()).unwrap();
        changed(temp.path()).unwrap();
        let after = version(temp.path());
        assert_eq!(after.changes(), before.changes(), "the count started over");
        assert_ne!(
            after, before,
            "the version of the old record set was reused"
        );
    }

    /// A file whose header is only half written names no record set, and saying so is
    /// what keeps a reader from caching an answer under a version it guessed.
    #[test]
    fn a_file_without_its_header_names_no_version() {
        let temp = TempDir::new().unwrap();
        std::fs::write(version_path(temp.path()), b"...").unwrap();
        assert_eq!(version(temp.path()), Version::UNWRITTEN);
    }

    /// The file does not grow with the number of changes: a repository that moves
    /// records for years keeps the same small file, because the counts are numbers in
    /// it and not its length.
    #[test]
    fn the_file_stays_the_size_of_its_numbers() {
        let temp = TempDir::new().unwrap();
        for _ in 0..64 {
            changed(temp.path()).unwrap();
        }
        let bytes = std::fs::read(version_path(temp.path())).unwrap();
        assert_eq!(bytes.len(), VERSION_BYTES);
        assert_eq!(version(temp.path()).changes(), 64);
        assert_eq!(
            version(temp.path()).moving,
            0,
            "a change of its own counted an operation"
        );
    }

    /// Two writers at once must not hand the same version out twice: a count that was
    /// read and written back by both would leave a listing computed before the second
    /// change matching the version it was computed at.
    #[test]
    fn concurrent_changes_get_a_version_each() {
        let temp = TempDir::new().unwrap();
        let dir = temp.path().to_path_buf();
        let threads = 8;
        let each = 16;
        std::thread::scope(|scope| {
            for _ in 0..threads {
                let dir = dir.clone();
                scope.spawn(move || {
                    for _ in 0..each {
                        changed(&dir).unwrap();
                    }
                });
            }
        });
        assert_eq!(version(temp.path()).changes(), (threads * each) as u64);
    }

    /// An operation says it is changing the record set for as long as it is, and says so
    /// only for as long as it is: a reader that asked in between would keep a listing of a
    /// record set halfway through the operation.
    #[test]
    fn an_operation_says_the_record_set_is_changing_until_it_ends() {
        let temp = TempDir::new().unwrap();
        assert!(
            settled(temp.path()),
            "a record set no operation runs in is settled"
        );

        let first = Operation::new(temp.path());
        first.open();
        first.writing(|| Ok(())).unwrap();
        assert!(
            !settled(temp.path()),
            "a running operation was not reported"
        );
        // Two publications run at the same time, so one ending does not settle the
        // record set the other is still moving.
        let second = Operation::new(temp.path());
        second.open();
        second.writing(|| Ok(())).unwrap();
        first.close();
        assert!(
            !settled(temp.path()),
            "the end of one operation hid the operation still running"
        );
        second.close();
        assert!(settled(temp.path()), "the record set stayed unsettled");
    }

    /// An operation that is killed never gives its count back, and nothing gives it back for
    /// it: the kernel releases the lease it held, and the reader that finds a count with
    /// nothing holding the lease is reading a record set a killed operation left behind. It
    /// clears the count on the way to its answer, because a count nobody clears would keep
    /// this repository's listing cache shut until the next write.
    #[test]
    fn a_count_no_lease_holds_is_cleared_by_the_reader_that_finds_it() {
        let temp = TempDir::new().unwrap();
        // Stands for a killed operation: its one change recorded and counted, and no lease
        // (the kernel gave that back with the process).
        amend(temp.path(), after_begin).unwrap();
        assert_eq!(version(temp.path()).moving, 1);
        assert!(
            settled(temp.path()),
            "a count left by a killed operation closed the record set"
        );
        assert_eq!(
            version(temp.path()).moving,
            0,
            "the count a killed operation left behind was not cleared"
        );
        assert_eq!(
            version(temp.path()).changes(),
            1,
            "clearing the count moved the version"
        );
    }

    /// Two readers ask the same question at the same time, and one of them asking is not an
    /// operation the other one sees: the leases are probed with the shared side, which
    /// excludes nobody. With the exclusive side - the side the operations hold - the readers
    /// exclude each other, the one that loses reads the other's probe as "an operation is
    /// changing the record set", and the answer it computed for a settled record set is
    /// dropped by `listing::store`.
    #[test]
    fn readers_probe_the_leases_together_without_excluding_each_other() {
        let temp = TempDir::new().unwrap();
        let dir = temp.path().to_path_buf();
        let readers = 8;
        let barrier = Barrier::new(readers);
        for _ in 0..64 {
            // The count a killed operation left behind, with the lease it left with it: the
            // readers probing together are then the only thing that can be taken for an
            // operation that is running.
            killed_lease(&dir);
            amend(&dir, after_begin).unwrap();
            std::thread::scope(|scope| {
                for _ in 0..readers {
                    let (dir, barrier) = (&dir, &barrier);
                    scope.spawn(move || {
                        barrier.wait();
                        assert!(
                            settled(dir),
                            "a reader was answered with another reader's probe"
                        );
                    });
                }
            });
        }
        assert_eq!(
            version(temp.path()).moving,
            0,
            "the count a killed operation left was not cleared"
        );
    }

    /// An operation's lease is its own file, and it goes with the operation: a reader that
    /// probes it does not take the name away from the operation that holds it, and the next
    /// operation of the same repository takes a lease of its own.
    #[test]
    fn an_operation_takes_its_lease_with_it() {
        let temp = TempDir::new().unwrap();
        let operation = Operation::new(temp.path());
        operation.open();
        operation.writing(|| Ok(())).unwrap();
        assert_eq!(leases(temp.path()).len(), 1, "the operation holds no lease");
        assert!(
            !settled(temp.path()),
            "the lease did not answer for the operation"
        );
        assert_eq!(
            leases(temp.path()).len(),
            1,
            "a reader collected the lease of a running operation"
        );
        operation.close();
        assert!(
            leases(temp.path()).is_empty(),
            "the lease outlived the operation that made it"
        );
        assert!(settled(temp.path()), "the record set stayed unsettled");
    }

    /// A lease no count names - one whose operation was killed between taking its lease and
    /// counting itself - is still collected, by the next operation to start: no reader's
    /// repair reaches it, because a count of zero says the record set is settled.
    #[test]
    fn the_lease_of_an_operation_killed_before_it_counted_itself_is_collected() {
        let temp = TempDir::new().unwrap();
        killed_lease(temp.path());
        assert_eq!(leases(temp.path()).len(), 1);
        assert!(
            settled(temp.path()),
            "a lease nobody holds closed the record set"
        );
        assert_eq!(
            leases(temp.path()).len(),
            1,
            "the count of a settled record set was rewritten to collect a lease"
        );
        let operation = Operation::new(temp.path());
        operation.open();
        operation.writing(|| Ok(())).unwrap();
        assert_eq!(
            leases(temp.path()).len(),
            1,
            "the lease a killed operation left was not collected"
        );
        operation.close();
        assert!(leases(temp.path()).is_empty());
    }

    /// A record set written by an earlier version kept one lease file, shared by all of its
    /// operations. This version reads nothing from it, so what is left of it is a name to
    /// remove - and the removal is idempotent, because a record set that never had one (or
    /// was already cleaned) has nothing to remove.
    #[test]
    fn the_lease_file_an_earlier_version_shared_is_removed() {
        let temp = TempDir::new().unwrap();
        let legacy = temp.path().join(LEGACY_PASS_FILE);
        std::fs::write(&legacy, b"").unwrap();
        retire_legacy_lease(temp.path());
        assert!(
            !legacy.exists(),
            "the lease file an earlier version shared outlived it"
        );
        retire_legacy_lease(temp.path());
        assert!(
            !legacy.exists(),
            "retiring a lease file that is gone made one"
        );
    }

    /// An operation records one change for all the records it writes: what a listing has to
    /// see is that the set changed, not how many records it gained, and a write per record
    /// would make every edit pay an fsync and an exclusive lock per object.
    #[test]
    fn an_operation_records_one_change_however_many_records_it_writes() {
        let temp = TempDir::new().unwrap();
        let operation = Operation::new(temp.path());
        operation.open();
        for _ in 0..64 {
            operation.writing(|| Ok(())).unwrap();
        }
        operation.close();
        assert_eq!(
            version(temp.path()).changes(),
            1,
            "the operation recorded a change per record"
        );
    }

    /// An operation that writes no record changes nothing: a version that moved for an edit
    /// that matched nothing would drop every cached listing for no change at all.
    #[test]
    fn an_operation_that_writes_nothing_leaves_the_version_alone() {
        let temp = TempDir::new().unwrap();
        let operation = Operation::new(temp.path());
        operation.open();
        operation.close();
        assert_eq!(version(temp.path()).changes(), 0);
    }

    /// A record written outside any operation is a change of its own: nothing else is part
    /// of that write, so it records one change and the next one records another.
    #[test]
    fn a_write_outside_an_operation_is_a_change_of_its_own() {
        let temp = TempDir::new().unwrap();
        let operation = Operation::new(temp.path());
        operation.writing(|| Ok(())).unwrap();
        operation.writing(|| Ok(())).unwrap();
        assert_eq!(version(temp.path()).changes(), 2);
    }

    /// The lease belongs to the operation, not to the write: it is held from the change to
    /// the end of the operation, so a listing computed in between - after this record and
    /// before the next one - is not kept as the answer for the version it read.
    #[test]
    fn an_operation_keeps_the_record_set_unsettled_until_it_ends() {
        let temp = TempDir::new().unwrap();
        let operation = Operation::new(temp.path());
        operation.open();
        operation.writing(|| Ok(())).unwrap();
        assert!(
            !settled(temp.path()),
            "the operation did not keep the record set unsettled"
        );
        // A guard taken inside the operation is the same operation: its end does not end
        // the lease the outer one still needs.
        operation.open();
        operation.close();
        assert!(!settled(temp.path()), "an inner guard ended the lease");
        // The operation is over, and so is the change it recorded: the next guard of the
        // same handle is a new operation with a change of its own.
        operation.close();
        assert!(settled(temp.path()), "the record set stayed unsettled");
        assert_eq!(version(temp.path()).changes(), 1);
        operation.open();
        operation.writing(|| Ok(())).unwrap();
        operation.close();
        assert_eq!(
            version(temp.path()).changes(),
            2,
            "the second operation reused the change of the first"
        );
    }

    /// A write still on its way to the tree is part of the operation: the last guard of a
    /// handle can close in another thread (two threads sharing one `Repository`) while the
    /// record lands, and the change that covers it names a record set the record is not in
    /// yet. Releasing the lease there would leave the record set settled at a version that
    /// does not describe it, and a listing computed in that window would answer for the
    /// version without ever naming that record.
    #[test]
    fn a_write_in_flight_keeps_the_lease_until_it_lands() {
        let temp = TempDir::new().unwrap();
        let operation = Arc::new(Operation::new(temp.path()));
        let (started_tx, started_rx) = mpsc::channel();
        let (land_tx, land_rx) = mpsc::channel();
        operation.open();
        std::thread::scope(|scope| {
            let writing = Arc::clone(&operation);
            scope.spawn(move || {
                writing
                    .writing(|| {
                        started_tx.send(()).unwrap();
                        land_rx.recv().unwrap();
                        Ok(())
                    })
                    .unwrap();
            });
            started_rx.recv().unwrap();
            // The only guard of this handle closes while that write is still landing.
            operation.close();
            assert!(
                !settled(temp.path()),
                "the operation ended before the record it covered landed"
            );
            land_tx.send(()).unwrap();
        });
        assert!(
            settled(temp.path()),
            "the record set stayed unsettled after the last write landed"
        );
        assert_eq!(
            version(temp.path()).changes(),
            1,
            "the write was not covered by the operation's one change"
        );
    }

    /// A write that fails is still a change that was recorded, and the operation goes on:
    /// the version only has to be safe to compare against a listing, so an extra change
    /// costs a recomputed listing while a missing one would serve a stale answer.
    #[test]
    fn a_write_that_fails_leaves_the_operation_usable() {
        let temp = TempDir::new().unwrap();
        let operation = Operation::new(temp.path());
        operation.open();
        let error = operation
            .writing(|| Err(anyhow::anyhow!("the record was not written")))
            .unwrap_err();
        assert_eq!(error.to_string(), "the record was not written");
        operation.writing(|| Ok(())).unwrap();
        operation.close();
        assert_eq!(version(temp.path()).changes(), 1);
    }
}
