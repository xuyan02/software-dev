//! The locks one operation holds while it writes, and where a transfer puts
//! records until it publishes them.
//!
//! Two rules live here, and they are one subject: an operation in this crate writes
//! before it points. It stores the records it produced, and only then publishes the
//! entries or refs that make them reachable, so
//!
//! - a collection pass must not run inside that window, or it deletes records an
//!   operation is about to reference ([`write_guard`] / [`collection_guard`]), and
//! - a transfer that takes its time on the other end must not hold that guard while
//!   it waits, so its records wait in a staging area of their own
//!   ([`lease_session`]) which a sweep can tell an abandoned area from a live one
//!   by ([`sweep`]).
//!
//! Both are properties of one repository directory, so both take the directory
//! rather than a `Repository`: the server opens a repository per request and holds
//! a session across requests, and what makes those two agree is the directory, not
//! the instance.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::protocol::valid_record_path;
use crate::util::{FileLock, Lease, lock_file, lock_file_shared, unique_session_id, write_atomic};

/// Name prefix of the staging areas a client fetch creates under `incoming/`.
///
/// A transfer names its area after itself (`fetch-<pid>-<nanos>-<counter>`) and
/// leases it, which is what lets [`sweep`] tell an abandoned transfer from one that
/// is still writing. The name comes from [`lease_session`], which is also what
/// checks that no other session holds it.
pub const TRANSFER_SESSION_PREFIX: &str = "fetch-";

/// Name prefix of the staging areas a server push session creates under
/// `incoming/`.
///
/// A push session names its area here - never after the name the client used - and
/// leases it exactly like a fetch does, so both kinds of session are the same thing
/// to [`sweep`]: an area whose lease is free has lost its owner.
pub const PUSH_SESSION_PREFIX: &str = "push-";

/// Every prefix a staging area in `incoming/` is named with.
///
/// Only these are sessions: the directory is otherwise a plain place under
/// `.arche`, and a sweep deletes what it finds there.
const SESSION_PREFIXES: [&str; 2] = [TRANSFER_SESSION_PREFIX, PUSH_SESSION_PREFIX];

/// Suffix of the lease file that sits next to a session's staging area.
const LEASE_SUFFIX: &str = ".lock";

/// How many names one session tries before giving up on finding a free area.
///
/// [`lease_session`] generates a name that no other session in the process shares,
/// so a collision means the name is held by a session in another process with the
/// same pid - or a leftover whose owner is gone. Either way the answer is another
/// name, never a wait.
const INCOMING_NAME_ATTEMPTS: usize = 16;

/// Path of the lock that separates writing records from collecting them.
///
/// An operation in this crate writes before it points: it saves the objects,
/// commits and records it produces and publishes the entries that make them
/// reachable afterwards. [`crate::object::repo::Repository::gc`] deletes every
/// object no table or commit mentions, and the bytes it deletes cannot be
/// recovered, so a pass that runs inside that window breaks the repository - the
/// entry that lands afterwards points at nothing.
///
/// One lock covers the whole window for every producer: an operation holds it
/// shared ([`write_guard`]) from the moment it starts changing things until its
/// last reference is published, and `gc` holds it exclusively
/// ([`collection_guard`]) for its whole pass. The snapshot locks
/// (`Repository::lock_snapshot`) only cover editors of one table, which is why this
/// lock exists as well.
fn maintenance_lock(dir: &Path) -> PathBuf {
    dir.join("maintenance.lock")
}

/// Hold collection off while this operation saves records it has not published a
/// reference to yet.
///
/// Every entry point that can leave records behind unreferenced takes this: a table
/// edit (`RepositoryEdit`) and the whole-table publish that normalises the worktree
/// (`Repository::write_snapshot`), a rebase or a skeleton bootstrap that writes
/// objects before its commit, `Repository::publish_incoming` while it moves a
/// bundle into place, `Repository::repack` while it rewrites where the records
/// live, and the transports while they copy record trees and only then move a ref
/// (`arche-client`). The lock is shared, so operations still run in parallel with
/// each other and only a collection pass queues. What an operation writes is one change of
/// the record set ([`crate::records::Operation`]), recorded once by the guard the repository
/// puts around this lock ([`crate::object::repo::Repository::write_guard`]), so two writers
/// of one repository no longer meet in the version file once per record either.
///
/// The wait is unbounded, like every lock in this crate: a collection pass queues
/// behind an in-flight operation instead of failing, because the alternative -
/// deleting a record an operation is about to reference - is the failure it exists
/// to prevent.
pub fn write_guard(dir: &Path) -> Result<FileLock> {
    lock_file_shared(&maintenance_lock(dir))
}

/// The exclusive side of [`maintenance_lock`], for a pass that deletes what no
/// reference points at.
pub(crate) fn collection_guard(dir: &Path) -> Result<FileLock> {
    lock_file(&maintenance_lock(dir))
}

/// The area a session named `id` stages its records in.
pub(crate) fn incoming_path(dir: &Path, id: &str) -> Result<PathBuf> {
    if id.is_empty() || id.contains('/') || id.contains("..") {
        bail!("invalid push id");
    }
    Ok(dir.join("incoming").join(id))
}

/// Path of the lease that tells whether the staging area `id` still has an owner.
///
/// The lease sits next to the area, never inside it: every file an area holds is a
/// record path, because publishing the area moves all of them into the record trees.
fn incoming_lease_path(dir: &Path, id: &str) -> Result<PathBuf> {
    // `incoming_path` is where an id is checked; the lease is named from the same
    // checked id.
    incoming_path(dir, id)?;
    Ok(dir.join("incoming").join(format!("{id}{LEASE_SUFFIX}")))
}

/// Take a staging area of its own for a session named by `prefix`.
///
/// An area is written by a session that may be killed at any moment, and
/// `Repository::gc` only walks the record trees, so nothing but the area itself
/// says whether its owner is still there. The lease is an operating-system lock on
/// a file next to it: the kernel releases it when the owning process ends, however
/// it ends, so [`sweep`] can tell an abandoned area from one that is still being
/// written.
///
/// The lease is also what says the name is free: a session that took a name another
/// session already holds would block on that session's lease - for the whole
/// transfer, or for the idle deadline of a push session - and a caller that opens
/// sessions while holding a lock of its own (the push session registry does) would
/// hold that lock for as long. So a taken name is skipped instead of waited for,
/// and a fresh name is generated.
///
/// `prefix` is one of [`SESSION_PREFIXES`], because that is what [`sweep`] looks for
/// when a session leaves an area behind.
pub(crate) fn lease_session(dir: &Path, prefix: &str) -> Result<(String, Lease)> {
    for _ in 0..INCOMING_NAME_ATTEMPTS {
        let id = unique_session_id(prefix);
        if let Some(lease) = try_lease(dir, &id)? {
            return Ok((id, lease));
        }
    }
    bail!(
        "could not lease a free staging area under {}",
        dir.join("incoming").display()
    )
}

/// Take the lease of `id` and create its area, if no other session holds it.
///
/// This is the one step [`lease_session`] tries names with, and what the test of
/// that name check uses; [`sweep`] collects a lease of the same kind.
///
/// The lease is taken before the area is created, so an area never exists without
/// an owner: a sweep that finds one can rely on its lease. The other order would
/// let a sweep take the lease between the two steps and then remove a live
/// session's area.
///
/// The name of the lease appears only once its lock is held
/// ([`crate::util::Lease::take`]): the two steps the other order would take apart -
/// the name being there and the session holding it - are one, so a sweep that runs
/// while a session is opening its area is told that the session is there. Taking
/// the name and creating the area stay two steps, because only the lease says who
/// owns the area: an area whose lease is free is what [`sweep`] collects.
pub(crate) fn try_lease(dir: &Path, id: &str) -> Result<Option<Lease>> {
    let Some(lease) = Lease::take(&incoming_lease_path(dir, id)?, &dir.join("tmp"))? else {
        return Ok(None);
    };
    fs::create_dir_all(incoming_path(dir, id)?)?;
    Ok(Some(lease))
}

/// Remove the staging areas, and the leases left over from them, that a session
/// with no owner left behind.
///
/// A transfer that does not finish - `SIGKILL`, an out-of-memory kill, a stopped
/// container, a client that never sends the refs - never gets to discard its own
/// area, and no other path looks inside `incoming/`, so without this the records it
/// staged stay for the life of the repository. Every session names its area after
/// itself ([`TRANSFER_SESSION_PREFIX`] for a fetch, [`PUSH_SESSION_PREFIX`] for a
/// server push session) and leases it ([`lease_session`]), so an area of that kind
/// whose lease is free has no owner left and is garbage.
///
/// Both the area and its lease are collected: a lease's name appears only while its holder is
/// there ([`crate::util::Lease`]), so an area whose lease nobody holds has no owner left, and
/// [`crate::util::Lease::collect`] removes the name first and then the area, outside the lock
/// that serialises the names (see its documentation - a sweep deletes a whole staged area,
/// and holding the names lock for that would stop every publisher of a lease of this
/// repository). A kill between the two leaves an area with no lease, which is the same answer
/// as a lease nobody holds, and is what the next pass collects. Collecting is best effort,
/// like every collection of a leftover - what cannot be removed is left for the next sweep,
/// and that is not a failure of the pass that looked - and the answer is what this pass
/// collected.
pub(crate) fn sweep(dir: &Path) -> usize {
    let root = dir.join("incoming");
    if !root.is_dir() {
        return 0;
    }
    let Ok(entries) = fs::read_dir(&root) else {
        return 0;
    };
    let mut removed = 0;
    // An area and its lease are two entries of the directory, so the pair is
    // handled once: whichever of the two is met first collects both.
    let mut seen = std::collections::HashSet::new();
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !SESSION_PREFIXES
            .iter()
            .any(|prefix| name.starts_with(prefix))
        {
            continue;
        }
        // An area is a directory named after its session, its lease the same name
        // with [`LEASE_SUFFIX`]; either can be the only one left.
        let id = if file_type.is_dir() {
            name
        } else if file_type.is_file() {
            match name.strip_suffix(LEASE_SUFFIX) {
                Some(id) if !id.is_empty() => id,
                _ => continue,
            }
        } else {
            continue;
        };
        let Ok(area) = incoming_path(dir, id) else {
            // Not a name this repository could have created; leaving it is better
            // than failing a collection pass over it.
            continue;
        };
        if !seen.insert(id.to_owned()) {
            continue;
        }
        let Ok(lease) = incoming_lease_path(dir, id) else {
            continue;
        };
        // A free lease means the process that took it is gone; the name goes first, and this
        // removes what is left of the session's area after it.
        let collected = Lease::collect(&lease, &dir.join("tmp"), || {
            // An area is given up by its transfer together with its lease, so what is still
            // here belongs to the session that is gone.
            let _ = fs::remove_dir_all(&area);
        });
        if collected {
            removed += 1;
        }
    }
    removed
}

/// Write one record into the staging area `id`.
///
/// The bytes go through the temporary file and rename that every other record write
/// in this crate uses: `Repository::publish_incoming` moves whatever it finds under
/// the record name, so a half-written file must never be visible there - not to the
/// publisher, which would copy it into the record trees, and not to the sweep,
/// which would collect it.
pub(crate) fn stage(dir: &Path, tmp: &Path, id: &str, relative: &str, bytes: &[u8]) -> Result<()> {
    // The name came from another end, and this is the last place before it becomes
    // a path under `.arche`: the staging area is inside the repository, so a name
    // holding `..` would reach `refs/`, the tables or `config` instead of a record
    // tree.
    if !valid_record_path(relative) {
        bail!("refusing to stage {relative}: not a record path");
    }
    write_atomic(&incoming_path(dir, id)?.join(relative), bytes, tmp)
}

/// Give up the staging area `id`, records and all.
pub(crate) fn discard(dir: &Path, id: &str) -> Result<()> {
    let incoming = incoming_path(dir, id)?;
    let lease = incoming_lease_path(dir, id)?;
    if incoming.exists() {
        fs::remove_dir_all(incoming)?;
    }
    // The lease goes with the area it belongs to: a transfer that leaves before it
    // gets here - it was killed, or `Repository::publish_incoming` already removed
    // the area - is what [`sweep`] collects the pair for.
    match fs::remove_file(&lease) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error).with_context(|| format!("remove {}", lease.display()));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::time::{Duration, Instant};

    use tempfile::TempDir;

    use super::*;
    use crate::race::{Asked, Racers};
    use crate::util::LeaseState;

    /// What one sweep of the race below asks of the session whose round is live: was the name of
    /// a live session there to be asked about, and did the sweep leave the session's lease and
    /// area alone?
    ///
    /// The sweep's own answer is a count, and a count of nothing says nothing: a directory in
    /// which every lease is held and a directory this pass could not read both answer 0, so "0
    /// collected" is not evidence that a sweep had something to ask about. What is evidence is
    /// the session the test published as live while [`Racers::hold`] held it: a sweep that found
    /// its lease name and left the pair alone is the ask this race counts, one that arrived
    /// before the take published the name has nothing to ask about, and one that collected the
    /// pair is the rule this test is about broken - reported, not counted.
    ///
    /// A function of the directory rather than a closure inside the race below, because the half
    /// of the coverage evidence the harness cannot see is this one: asked of a directory it is a
    /// test of its own (`the_question_of_a_sweep_says_what_it_asked_about`), one that fails when
    /// it stops telling "nothing to ask about" from "a sweep collected the pair of a live
    /// session".
    fn a_sweep_while_a_session_is_live(dir: &Path, live: &Mutex<Option<String>>) -> Result<Asked> {
        let Some(id) = live
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
        else {
            // No round is live: nothing to ask about.
            thread::yield_now();
            return Ok(Asked::Nothing);
        };
        let name = incoming_lease_path(dir, &id)?;
        let area = incoming_path(dir, &id)?;
        // The name of a session appears inside its take and its area just after it, so a sweep
        // that gets here before the name is one with nothing to ask about - and it has to be
        // asked before the sweep, because collecting the name takes it away.
        let was_there = name.is_file();
        let area_was_there = area.is_dir();
        let collected = sweep(dir);
        // The pair, read after the sweep: a name that is still held and an area that is still
        // there are a sweep that left a live session alone. Nothing else takes them away while
        // the round is live, so either of the two gone is this pass collecting them.
        let left = name.is_file()
            && Lease::state(&name) == LeaseState::Held
            && (!area_was_there || area.is_dir());
        match (was_there, left) {
            (true, true) => Ok(Asked::AboutTheHold),
            // The sweep arrived before the session published its name: this round had nothing
            // to ask about yet, and the count of what it collected is about older leftovers.
            (false, _) => Ok(Asked::Nothing),
            (true, false) => Err(anyhow::anyhow!(
                "a sweep collected the lease and area of a live session ({id}; {collected} collected)"
            )),
        }
    }

    /// The sweep's half of the coverage evidence, asked of a directory instead of the race: the
    /// ask that had nothing to ask about, the one that found a live session and left it, and the
    /// one that collected it. Counting the empty pass - or letting a sweep that collected the
    /// pair of a live session count as coverage - makes this test fail, which is what keeps the
    /// race's coverage evidence from being a claim nothing checks.
    #[test]
    fn the_question_of_a_sweep_says_what_it_asked_about() {
        let temp = TempDir::new().unwrap();
        let dir = temp.path().to_path_buf();
        let live: Mutex<Option<String>> = Mutex::new(None);

        // No session is live: a sweep run then has nothing to ask about.
        assert_eq!(
            a_sweep_while_a_session_is_live(&dir, &live).unwrap(),
            Asked::Nothing,
            "a sweep run with no live session was counted as an ask about one"
        );

        let id = unique_session_id(TRANSFER_SESSION_PREFIX);
        *live.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(id.clone());
        // The round is live, but its take has not published the name yet: the sweep has nothing
        // to ask about either.
        assert_eq!(
            a_sweep_while_a_session_is_live(&dir, &live).unwrap(),
            Asked::Nothing,
            "a sweep that ran before the name was published was counted as an ask about a session"
        );

        let lease = try_lease(&dir, &id)
            .unwrap()
            .expect("a name of this process's own was not leased");
        assert_eq!(
            a_sweep_while_a_session_is_live(&dir, &live).unwrap(),
            Asked::AboutTheHold,
            "a sweep that left the pair of a live session alone was not counted as an ask about it"
        );

        // The pair of a live session collected: the rule this test is about broken. A name
        // nobody holds is what a sweep reads as a session that is gone, which is what the pair
        // of a live session looks like the moment its name is published before its lock.
        drop(lease);
        fs::write(incoming_lease_path(&dir, &id).unwrap(), b"").unwrap();
        assert!(
            incoming_path(&dir, &id).unwrap().is_dir(),
            "the area of the session was already gone"
        );
        let error = a_sweep_while_a_session_is_live(&dir, &live).expect_err(
            "a sweep that collected the pair of a live session was reported as coverage",
        );
        assert!(
            format!("{error:#}").contains("live session"),
            "the sweep failed for another reason: {error:#}"
        );
        assert!(
            !incoming_path(&dir, &id).unwrap().exists(),
            "the area of the session was not collected by the sweep"
        );
    }

    /// A sweep that runs while a session is opening its area is told the session is there:
    /// the name of a lease and the lock that stands for its holder are published as one step
    /// ([`crate::util::Lease::take`]), so a sweep can never meet the name of a live session in
    /// the window between its appearance and its holder - the window in which it would
    /// collect the area of a session that is still writing into it.
    ///
    /// The sweep is a competitor, run by [`Racers`] like the races of `crate::repo`: it sweeps
    /// for as long as this test's rounds last, not for a budget of its own - one that ran out
    /// before the loop ended would leave the rest of the rounds to a sequential take, which is
    /// the shape this test replaced - and it stops with the test, the panic path included.
    ///
    /// The window is inside a taker, so no assertion made after the taker returns can see it:
    /// what it takes is a sweep running while the session holds its lease. The lease of every
    /// round is therefore held until a whole sweep has run inside that hold, and whether one did
    /// is the harness's answer ([`Racers::hold`]) like the rest of the report: a run in which the
    /// two sides never overlapped fails as "not covered" instead of passing over rounds that
    /// swept nothing. Which session a round is about is published for the ask
    /// ([`a_sweep_while_a_session_is_live`]), and the round is given back under a gate the sweep
    /// runs under: neither the name nor the area of a live session is taken away in the middle of
    /// the sweep that asks about them.
    #[test]
    fn a_sweep_never_collects_the_area_of_a_live_session() {
        let temp = TempDir::new().unwrap();
        let dir = temp.path().to_path_buf();
        let rounds = 400;
        let live = Arc::new(Mutex::new(None::<String>));
        let gate = Arc::new(Mutex::new(()));
        let mut racers = Racers::new();
        {
            let dir = dir.clone();
            let live = Arc::clone(&live);
            let gate = Arc::clone(&gate);
            racers.spawn("a sweep", move || {
                // The sweep is the ask: it reads every lease name in the directory, and the
                // session's is one of them for as long as this test holds it ([`Asked`]).
                let _gate = gate.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                a_sweep_while_a_session_is_live(&dir, &live)
            });
        }
        racers.start();
        // The overlap is what this test is for: every round's lease is held until a sweep has
        // run from end to end inside that hold, so a run which scheduled the two sides apart
        // fails as "not covered" below instead of passing over rounds that swept nothing. One
        // bound for the whole test: a run that never overlaps waits it once, not per round.
        let deadline = Instant::now() + Duration::from_millis(500);
        for _ in 1..=rounds {
            let id = unique_session_id(TRANSFER_SESSION_PREFIX);
            {
                // The round this test is about, published for the ask under the gate it runs
                // under: before the take, so a sweep can arrive while the name is being
                // published - the window this test is for.
                let _gate = gate.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                *live.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(id.clone());
            }
            let lease = try_lease(&dir, &id)
                .unwrap()
                .expect("a name of this process's own was not leased");
            let hold = racers.hold();
            let name = incoming_lease_path(&dir, &id).unwrap();
            racers.wait_for_a_covered_ask(deadline);
            // Read after the covered ask, so this is the state the sweep that counted as
            // coverage left.
            assert_eq!(
                Lease::state(&name),
                LeaseState::Held,
                "a sweep was told the holder of a live session was gone"
            );
            assert!(
                name.is_file(),
                "the lease of a live session was collected while it was being taken"
            );
            assert!(
                incoming_path(&dir, &id).unwrap().is_dir(),
                "a sweep collected the area of a live session"
            );
            drop(hold);
            {
                // The session is given back under the gate, and the round with it: an ask
                // counted inside the hold was one about a session this thread still held.
                let _gate = gate.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                *live.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
                drop(lease);
            }
        }
        racers.finish().report();
    }

    /// The area a session left and the lease next to it are collected together: a kill leaves
    /// one without the other, and neither is what a sweep may leave behind for the life of
    /// the repository.
    #[test]
    fn the_area_and_lease_of_a_session_that_is_gone_are_collected_as_one() {
        let temp = TempDir::new().unwrap();
        let dir = temp.path().to_path_buf();

        // Killed: the name is there and the kernel gave the lock back with the process, and
        // the area it was staging into stays.
        let killed = unique_session_id(PUSH_SESSION_PREFIX);
        drop(
            try_lease(&dir, &killed)
                .unwrap()
                .expect("a fresh name was not leased"),
        );
        assert_eq!(
            sweep(&dir),
            1,
            "the area of a killed session was not collected"
        );
        assert!(!incoming_path(&dir, &killed).unwrap().exists());
        assert!(!incoming_lease_path(&dir, &killed).unwrap().exists());

        // A session that is still running keeps its area, and the name is left exactly as it
        // is; it goes when the session does.
        let running = unique_session_id(PUSH_SESSION_PREFIX);
        let lease = try_lease(&dir, &running)
            .unwrap()
            .expect("a fresh name was not leased");
        assert_eq!(sweep(&dir), 0, "a sweep collected a live session");
        assert!(incoming_path(&dir, &running).unwrap().is_dir());
        assert_eq!(
            Lease::state(&incoming_lease_path(&dir, &running).unwrap()),
            LeaseState::Held
        );
        drop(lease);
        assert_eq!(sweep(&dir), 1);
        assert!(!incoming_path(&dir, &running).unwrap().exists());
    }
}
