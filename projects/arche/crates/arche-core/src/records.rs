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
//! directory is no better: a repack appends to an existing pack and publishes it
//! under a new name or the same one, which is a change of the *file*, not of the
//! directory it sits in.
//!
//! So the record set carries its own version: a file of two numbers, the identity of
//! the record set it describes (written when the file is made) and how many changes
//! have been recorded on it. The identity is what keeps a repository that was
//! removed and built again in the same directory from being read as the version of
//! the one it replaced, and the count only ever grows, so the version is never
//! handed out twice.
//!
//! The count is a number in the file, not the length of the file. What a version has
//! to answer is "does this differ from the one a listing was computed at", and a
//! count that lives in a fixed-size slot answers that for a file that never grows:
//! counting by appending a byte would make the file's size the sum of every record
//! a repository ever moved, which is far more than the number of records it holds
//! and has no way back down.
//!
//! A change is one *operation*, not one record. A publication, a repack or a
//! collection pass moves many records, and a listing computed before it is stale
//! whatever the number moved, so the pass records one change when it starts moving
//! them ([`Repository::RecordChanges`](crate::object::repo::RecordChanges)) instead of
//! one per record - which is what a push of ten thousand records used to pay, three
//! system calls at a time.
//!
//! One change for a whole pass is only sound because a pass also says it is *running*:
//! [`Pass`] is an operating system lock a pass holds for as long as it moves records,
//! and [`settled`] answers whether any pass is between the two states its version
//! stands for. A listing computed while one is running describes a record set halfway
//! through a publication or a collection - neither the state before the pass nor the
//! one after it - so it must not be kept as the answer for the version it read
//! ([`crate::listing`] drops such an answer instead of storing it), and a request that
//! comes in while a pass runs is answered from a fresh walk. Without that, a collection
//! pass would leave a re-read listing naming the records it has just removed, which is
//! exactly what a transfer asks a fresh listing to repair.
//!
//! The lease needs no collector: it lives with the process, so a pass that is killed
//! leaves the record set settled again when the kernel releases it.
//!
//! Every producer of records records its change through
//! [`Repository::records_changed`](crate::object::repo::Repository::records_changed):
//! the loose stores when they write a record, a publication of a staging area, a
//! repack or a collection pass when it moves or removes any, and a transport that
//! copies record trees into a local remote. A producer that forgets it leaves the
//! version standing at a change that did not happen: nothing fails, and a listing
//! computed before the change stays the answer for it - so this is where a new way
//! of writing records has to look.
//!
//! Writing the version is a read and a write of the same slot, so it is one step: two
//! writers that read the same count and both wrote it back would hand the same
//! version out twice, and a listing computed before the second change would match it.
//! The step is taken under a lock file of its own, and the file is published whole
//! ([`crate::util::write_atomic`]), so a reader sees the old count or the new one.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};

use crate::util::{FileLock, lock_file, lock_file_shared, write_atomic};

/// The file that counts the changes to the record set of the same directory.
const VERSION_FILE: &str = "records.version";

/// The lock that makes one change out of two writers of that file.
const VERSION_LOCK: &str = "records.lock";

/// The lease a pass holds while it changes the record set.
const PASS_LOCK: &str = "records.pass";

/// How many leading bytes identify one record set file.
const IDENTITY_BYTES: usize = 8;

/// How many bytes one record set file holds: its identity and its change count.
///
/// Fixed, so the file a long-lived repository keeps is the same size as the one a new
/// repository writes, whatever either of them has been through.
const VERSION_BYTES: usize = IDENTITY_BYTES + 8;

fn version_path(dir: &Path) -> PathBuf {
    dir.join(VERSION_FILE)
}

fn pass_path(dir: &Path) -> PathBuf {
    dir.join(PASS_LOCK)
}

/// The version of a repository's record set.
///
/// `changes` is what a listing is keyed on: how many changes were recorded, which
/// only ever grows. `identity` is the record set the count belongs to, so a
/// repository that was removed and built again in the same directory cannot be read
/// as the version of the one before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Version {
    identity: u64,
    changes: u64,
}

impl Version {
    /// How many changes to this record set have been recorded.
    pub fn changes(&self) -> u64 {
        self.changes
    }
}

/// The version of the record set of `dir`.
///
/// A repository that has never recorded a change - one written by a version that did
/// not keep this file - is at zero: the records it has are the content version zero
/// stands for, and the first change made by this version moves it past that.
pub fn version(dir: &Path) -> Version {
    let zero = Version {
        identity: 0,
        changes: 0,
    };
    // A file of another length is one a writer is inside of, one this build does not
    // know, or the append-only form an earlier record set used: the version is not
    // knowable from it, and zero is the answer that says "compute it again" rather
    // than one a cache can match.
    let Ok(bytes) = std::fs::read(version_path(dir)) else {
        return zero;
    };
    if bytes.len() != VERSION_BYTES {
        return zero;
    }
    Version {
        identity: u64::from_le_bytes(bytes[..IDENTITY_BYTES].try_into().expect("eight bytes")),
        changes: u64::from_le_bytes(
            bytes[IDENTITY_BYTES..]
                .try_into()
                .expect("eight bytes of change count"),
        ),
    }
}

/// Record that the record set of `dir` changed.
///
/// One call is one change, however many records the operation behind it moved: see
/// the module documentation for why that is the count a listing is keyed on. The count
/// is read and written under [`VERSION_LOCK`] so two writers cannot hand the same
/// version out twice, and the file is published whole, so a reader sees the old count
/// or the new one and never a half-written number.
pub fn changed(dir: &Path) -> Result<()> {
    let _lock = lock_file(&dir.join(VERSION_LOCK))?;
    let current = version(dir);
    let next = Version {
        // A file that names no record set - a first change, or one whose count is not
        // readable - starts one: a new identity is what keeps a listing computed over
        // the record set before it from matching the version of one that replaced it.
        identity: if current.identity == 0 {
            identity()
        } else {
            current.identity
        },
        changes: current.changes.saturating_add(1),
    };
    let mut bytes = [0u8; VERSION_BYTES];
    bytes[..IDENTITY_BYTES].copy_from_slice(&next.identity.to_le_bytes());
    bytes[IDENTITY_BYTES..].copy_from_slice(&next.changes.to_le_bytes());
    write_atomic(&version_path(dir), &bytes, &dir.join("tmp"))
        .with_context(|| format!("record a change of the record set in {}", dir.display()))
}

/// The lease a pass holds while it changes the record set of `dir`.
///
/// A pass writes the version once for all the records it moves, so between the first
/// record it moves and the end of the pass the version stands at a change that has
/// happened while the record set is still moving. This lease is what says so: a listing
/// computed while one is held is a description of a record set halfway through a
/// publication or a collection, and [`crate::listing`] answers such a request from a
/// fresh walk without keeping the answer.
///
/// The lease is held *shared*, because two publications run at the same time (they hold
/// the maintenance lock shared as well); [`settled`] asks the one question a reader has -
/// "is any pass running?" - by taking the same file exclusively for the moment the answer
/// takes. It lives with the process, so a killed pass leaves nothing to reclaim: the
/// kernel releases the lock and the record set is settled again.
pub struct Pass {
    _lease: FileLock,
}

impl Pass {
    /// Take the lease of a pass that is about to change the record set of `dir`.
    pub fn begin(dir: &Path) -> Result<Self> {
        Ok(Self {
            _lease: lock_file_shared(&pass_path(dir))?,
        })
    }
}

/// Whether the record set of `dir` is standing still: no pass is changing it.
///
/// A reader asks this before it keeps a listing ([`crate::listing`]): an answer computed
/// while a pass runs may name a record the pass has just removed, and keeping it would
/// serve that name until the next change. What the exclusive side being free means is
/// exactly "no pass holds the shared one"; a lease that is not there is a repository no
/// pass is running in, and one that cannot be opened is answered as "not settled",
/// because computing a listing again costs time while keeping the wrong one costs
/// correctness.
pub fn settled(dir: &Path) -> bool {
    let file = match std::fs::File::open(pass_path(dir)) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return true,
        Err(_) => return false,
    };
    // The lock goes with the file when it is dropped here: this answers a question, it
    // does not hold the record set still.
    file.try_lock().is_ok()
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

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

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
        assert_eq!(
            version(temp.path()),
            Version {
                identity: 0,
                changes: 0
            }
        );
    }

    /// The file does not grow with the number of changes: a repository that moves
    /// records for years keeps the same small file, because the count is a number in
    /// it and not its length.
    #[test]
    fn the_file_stays_the_size_of_its_two_numbers() {
        let temp = TempDir::new().unwrap();
        for _ in 0..64 {
            changed(temp.path()).unwrap();
        }
        let bytes = std::fs::read(version_path(temp.path())).unwrap();
        assert_eq!(bytes.len(), VERSION_BYTES);
        assert_eq!(version(temp.path()).changes(), 64);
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

    /// A pass says it is changing the record set for as long as it holds the lease, and
    /// says so only for as long as it holds it: a reader that asked in between would
    /// keep a listing of a record set halfway through the pass. The answer is the
    /// process's, so a pass that is killed - its lease released by the kernel - leaves
    /// the record set settled again with nothing to collect.
    #[test]
    fn a_pass_says_the_record_set_is_changing_until_it_ends() {
        let temp = TempDir::new().unwrap();
        assert!(
            settled(temp.path()),
            "a record set no pass runs in is settled"
        );

        let first = Pass::begin(temp.path()).unwrap();
        assert!(!settled(temp.path()), "a running pass was not reported");
        // Two publications run at the same time, so one ending does not settle the
        // record set the other is still moving.
        let second = Pass::begin(temp.path()).unwrap();
        drop(first);
        assert!(
            !settled(temp.path()),
            "the end of one pass hid the pass that is still running"
        );
        drop(second);
        assert!(settled(temp.path()), "the record set stayed unsettled");
    }
}
