//! The operating-system locks this repository is written under: one holder at a time, or any
//! number of holders sharing it.
//!
//! The lock lives on the file itself, so the kernel releases it when the holder's process ends,
//! however it ends: a killed holder cannot leave the repository unchangeable.

use std::fs;
use std::fs::{OpenOptions, TryLockError};
use std::path::Path;

use anyhow::{Context, Result};

/// Use of what `path` protects, across threads and processes.
///
/// One holder at a time for [`lock_file`], any number of holders at a time for
/// [`lock_file_shared`]: the two kinds exclude each other, the shared kind does
/// not exclude itself.
///
/// The lock is an operating-system lock on the file itself, so it lives exactly
/// as long as the handle that took it: the kernel releases it when the holder's
/// process ends, however it ends. A killed, crashed or out-of-memory holder
/// therefore cannot leave the repository unchangeable, and no lock has to be
/// reaped by age or by a cleanup pass on open. Two handles that open the file
/// separately get separate open file descriptions, so the lock excludes them
/// even when both live in one process.
#[derive(Debug)]
pub struct FileLock {
    file: fs::File,
}

impl FileLock {
    /// The lock a caller already holds on a file it built, as a guard.
    ///
    /// A lease name is published from a file that is locked before it is given its name, so the
    /// proof that the name has a holder is the lock ([`crate::util::lease`]).
    pub(super) fn of_locked_file(file: fs::File) -> Self {
        Self { file }
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        // Closing the file releases the lock as well; unlocking explicitly keeps
        // the handover independent of when the `File` itself is dropped.
        let _ = self.file.unlock();
    }
}

/// Take the lock published at `path` exclusively, waiting for every other
/// holder to release it.
///
/// The wait is unbounded on purpose: a critical section lasts as long as the
/// holder's file system work (`fsync` included), so a slow or loaded disk queues
/// the next writer instead of turning a publish that would succeed into an
/// error. Waiting cannot outlive a holder that dies, because the kernel drops
/// the lock with the process.
pub fn lock_file(path: &Path) -> Result<FileLock> {
    let file = open_lock_file(path)?;
    file.lock()
        .with_context(|| format!("lock {}", path.display()))?;
    Ok(FileLock { file })
}

/// Take the lock published at `path` for shared use, waiting only for a holder
/// that took it exclusively.
///
/// This is the reader side of a lock a maintenance step takes exclusively: any
/// number of operations can run at the same time under it, and the exclusive
/// holder waits for all of them (`gc` in the repository is the case it exists
/// for).
pub fn lock_file_shared(path: &Path) -> Result<FileLock> {
    let file = open_lock_file(path)?;
    file.lock_shared()
        .with_context(|| format!("lock {} for shared use", path.display()))?;
    Ok(FileLock { file })
}

/// Take the lock at `path` only if it is free right now.
///
/// A caller whose work is optional - republishing a legacy snapshot during a
/// read - uses this so it skips the critical section instead of queueing behind
/// whoever holds it.
pub fn try_lock_file(path: &Path) -> Result<Option<FileLock>> {
    let file = open_lock_file(path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(FileLock { file })),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) => {
            Err(error).with_context(|| format!("lock {}", path.display()))
        }
    }
}

/// Hold the lock on `path` for shared use, unless somebody holds it alone right now.
///
/// The counterpart of [`lock_file_shared`] for a caller that cannot wait: a lock that is held alone
/// is a directory a removal is emptying, and a caller that queued behind it would be handed a
/// directory that is no longer there.
///
/// Nothing is created and what is there is opened the way a reader opens it, because the callers
/// take this lock on something they do not own and must not make: the directory a repository is in
/// is the case it exists for (`crate::lifecycle::UseOfADirectory`), which a read-only checkout -
/// the source of a local clone, a shared mirror - hands over unchanged. A path that is not there is
/// nobody's, so there is nothing to hold either.
pub(crate) fn try_lock_file_shared(path: &Path) -> Result<Option<FileLock>> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error).with_context(|| format!("open {}", path.display()));
        }
    };
    match file.try_lock_shared() {
        Ok(()) => Ok(Some(FileLock { file })),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(TryLockError::Error(error)) => {
            Err(error).with_context(|| format!("lock {} for shared use", path.display()))
        }
    }
}

/// The exclusive side of [`try_lock_file_shared`]: the lock on `path`, unless anybody holds it.
///
/// What a removal takes over the directory it empties, so that every command using the directory
/// is either done with it or never started: the shared side is what such a command holds
/// ([`try_lock_file_shared`]), and no shared take is given while this one is held.
pub(crate) fn try_lock_file_alone(path: &Path) -> Result<Option<FileLock>> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error).with_context(|| format!("open {}", path.display()));
        }
    };
    match file.try_lock() {
        Ok(()) => Ok(Some(FileLock { file })),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(TryLockError::Error(error)) => {
            Err(error).with_context(|| format!("lock {}", path.display()))
        }
    }
}

/// Open the lock file at `path`, creating it and its directory if needed.
///
/// The file is never removed, not even when the last holder drops it: swapping
/// the inode behind the same path would let one holder lock the file that a
/// second holder has already replaced. Its existence therefore means nothing
/// about the lock; only the operating system's lock does.
fn open_lock_file(path: &Path) -> Result<fs::File> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("create directory {}", parent.display()))?;
    }
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .with_context(|| format!("open lock file {}", path.display()))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;
    use std::time::Duration;

    use tempfile::TempDir;

    use super::*;

    /// The lock has to bind to its holder, not to the file: a lock file that a
    /// killed holder left behind must not keep the next holder out, because
    /// nothing in the repository would ever remove it again.
    #[test]
    fn a_lock_file_without_a_holder_does_not_block() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("worktree.lock");
        // Whatever a holder that died before releasing its lock left on disk.
        fs::write(&path, b"pid 4242\n").unwrap();

        let lock = lock_file(&path).unwrap();
        assert!(try_lock_file(&path).unwrap().is_none(), "the lock is held");
        drop(lock);
        assert!(
            try_lock_file(&path).unwrap().is_some(),
            "dropping the guard released the lock"
        );
    }

    /// Two locks taken through separate handles exclude each other, so handles
    /// that share one process serialise just like handles in different ones.
    #[test]
    fn two_handles_in_one_process_exclude_each_other() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("refs.lock");

        let held = lock_file(&path).unwrap();
        assert!(try_lock_file(&path).unwrap().is_none());
        drop(held);
        assert!(try_lock_file(&path).unwrap().is_some());
    }

    /// Shared holders run together and only the exclusive side waits for them:
    /// a maintenance step that takes the lock exclusively must queue until every
    /// operation that is writing records is done, while those operations never
    /// queue behind each other.
    #[test]
    fn shared_holders_exclude_nobody_but_the_exclusive_one() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("maintenance.lock");

        // Any number of operations write records under the shared lock ...
        let first = lock_file_shared(&path).unwrap();
        let second = lock_file_shared(&path).unwrap();
        // ... and the step that deletes what they have not published yet cannot
        // start while one of them is unfinished.
        assert!(
            try_lock_file(&path).unwrap().is_none(),
            "the exclusive holder was handed the lock while writers held it"
        );

        drop(second);
        drop(first);
        // The exclusive holder excludes the writers as well, so a writer that
        // arrives while it runs waits instead of writing into the pass.
        let exclusive = lock_file(&path).unwrap();
        let acquired = Arc::new(AtomicBool::new(false));
        let writer = {
            let path = path.clone();
            let acquired = Arc::clone(&acquired);
            thread::spawn(move || {
                let _lock = lock_file_shared(&path).unwrap();
                acquired.store(true, Ordering::SeqCst);
            })
        };
        thread::sleep(Duration::from_millis(100));
        assert!(
            !acquired.load(Ordering::SeqCst),
            "a writer was handed the lock while it was held exclusively"
        );

        drop(exclusive);
        writer.join().unwrap();
        assert!(acquired.load(Ordering::SeqCst));
    }
}
