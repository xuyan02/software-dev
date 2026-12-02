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
//! So the record set carries its own version: a file whose first eight bytes say
//! which record set it belongs to (written once, when the file is made) and which
//! every change appends one byte to. The version is that identity and the number of
//! bytes after it, which only ever grows, so it is never handed out twice - and a
//! repository removed and built again in the same directory starts a new file, so it
//! is not read as the version of the one it replaced.
//!
//! Every producer of records records its change through
//! [`Repository::records_changed`](crate::object::repo::Repository::records_changed):
//! the loose stores when they write a record, a publication of a staging area, a
//! repack or a collection pass when it moves or removes one, and a transport that
//! copies record trees into a local remote. A producer that forgets it leaves the
//! version standing at a change that did not happen: nothing fails, and a listing
//! computed before the change stays the answer for it - so this is where a new way
//! of writing records has to look.
//!
//! The append is not flushed to disk. A change that is lost that way is lost with
//! the process that made it (a machine crash), and the version is only read by
//! in-process caches, which go with that process.

use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};

/// The file that counts the changes to the record set of the same directory.
const VERSION_FILE: &str = "records.version";

/// How many leading bytes identify one record set file.
const IDENTITY_BYTES: usize = 8;

fn version_path(dir: &Path) -> PathBuf {
    dir.join(VERSION_FILE)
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
    let Ok(mut file) = std::fs::File::open(version_path(dir)) else {
        return zero;
    };
    let Ok(metadata) = file.metadata() else {
        return zero;
    };
    let mut identity = [0u8; IDENTITY_BYTES];
    // A file that is shorter than its own header is one a writer is inside of right
    // now: the version of the record set is then not knowable from it, and zero is
    // the answer that says "compute it again" rather than one a cache can match.
    if metadata.len() < IDENTITY_BYTES as u64 || file.read_exact(&mut identity).is_err() {
        return zero;
    }
    Version {
        identity: u64::from_le_bytes(identity),
        changes: metadata.len() - IDENTITY_BYTES as u64,
    }
}

/// Record that the record set of `dir` changed.
pub fn changed(dir: &Path) -> Result<()> {
    let path = version_path(dir);
    let mut file = OpenOptions::new()
        .read(true)
        .append(true)
        .create(true)
        .open(&path)
        .with_context(|| format!("open {}", path.display()))?;
    let len = file
        .metadata()
        .with_context(|| format!("read {}", path.display()))?
        .len();
    let mut payload = Vec::with_capacity(IDENTITY_BYTES + 1);
    if len == 0 {
        // The first change names the record set it belongs to: this is the one write
        // that makes the file, so the identity and the first change go out together.
        // Two processes that see an empty file write two headers; the first one is
        // the identity of the record set, the second only counts as a change.
        payload.extend_from_slice(&identity().to_le_bytes());
    }
    payload.push(b'.');
    file.write_all(&payload)
        .with_context(|| format!("record a change of the record set in {}", path.display()))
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
}
