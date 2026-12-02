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
use crate::util::{
    FileLock, lock_file, lock_file_shared, try_lock_file, unique_session_id, write_atomic,
};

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
pub(crate) fn lease_session(dir: &Path, prefix: &str) -> Result<(String, FileLock)> {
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
/// that name check uses; ['sweep'] takes leases the same way.
///
/// The lease is taken before the area is created, so an area never exists without
/// an owner: a sweep that finds one can rely on its lease. The other order would
/// let a sweep take the lease between the two steps and then remove a live
/// session's area.
pub(crate) fn try_lease(dir: &Path, id: &str) -> Result<Option<FileLock>> {
    let Some(lease) = try_lock_file(&incoming_lease_path(dir, id)?)? else {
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
/// Both the area and its lease are collected, by the same rule: the two are ordered
/// (the lease is taken before the area is created, and the area is removed before
/// the lease goes), so a process killed inside either window leaves one of them
/// without the other. A sweep that only looked at areas would leave a lease whose
/// area is already gone in place for the life of the repository.
pub(crate) fn sweep(dir: &Path) -> Result<usize> {
    let root = dir.join("incoming");
    if !root.is_dir() {
        return Ok(0);
    }
    let mut removed = 0;
    // An area and its lease are two entries of the directory, so the pair is
    // handled once: whichever of the two is met first collects both.
    let mut seen = std::collections::HashSet::new();
    for entry in fs::read_dir(&root)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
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
        let lease = incoming_lease_path(dir, id)?;
        // A free lease means the process that took it is gone. Taking it also keeps
        // a second sweep out of what this one is removing.
        let Some(_lease) = try_lock_file(&lease)? else {
            continue;
        };
        // An area is given up by its transfer only after it has released the lease,
        // so one that disappears from here was already being removed; the same holds
        // for the lease of an area that is already gone.
        match fs::remove_dir_all(&area) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("remove {}", area.display()));
            }
        }
        match fs::remove_file(&lease) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("remove {}", lease.display()));
            }
        }
        removed += 1;
    }
    Ok(removed)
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
