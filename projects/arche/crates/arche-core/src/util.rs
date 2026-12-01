use std::fs;
use std::fs::{OpenOptions, TryLockError};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};

use crate::hash::Hash32;

static COUNTER: AtomicU64 = AtomicU64::new(0);

pub fn unique_tmp_path(tmp_dir: &Path, prefix: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    tmp_dir.join(format!(
        "{prefix}-{}-{nanos}-{counter}.tmp",
        std::process::id()
    ))
}

pub fn write_atomic(path: &Path, bytes: &[u8], tmp_dir: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("create directory {}", parent.display()))?;
    }
    fs::create_dir_all(tmp_dir).with_context(|| format!("create {}", tmp_dir.display()))?;
    let temp = unique_tmp_path(tmp_dir, "write");
    {
        let mut file = fs::File::create(&temp)
            .with_context(|| format!("create temporary file {}", temp.display()))?;
        file.write_all(bytes)
            .with_context(|| format!("write temporary file {}", temp.display()))?;
        file.sync_all().ok();
    }
    match fs::rename(&temp, path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            let _ = fs::remove_file(&temp);
            Ok(())
        }
        Err(error) => {
            let _ = fs::remove_file(&temp);
            Err(error).with_context(|| format!("publish {}", path.display()))
        }
    }
}

/// Exclusive use of what `path` protects, across threads and processes.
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

impl Drop for FileLock {
    fn drop(&mut self) {
        // Closing the file releases the lock as well; unlocking explicitly keeps
        // the handover independent of when the `File` itself is dropped.
        let _ = self.file.unlock();
    }
}

/// Take the lock published at `path`, waiting for its holder to release it.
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

/// Path of the lock that serialises writers of `path`.
pub fn lock_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".lock");
    PathBuf::from(name)
}

pub fn fanout_path(root: &Path, hash: Hash32) -> PathBuf {
    let hex = hash.to_hex();
    root.join(&hex[..2]).join(&hex[2..4]).join(hex)
}

pub fn list_files(root: &Path) -> Result<Vec<PathBuf>> {
    let mut file = Vec::new();
    if !root.exists() {
        return Ok(file);
    }
    let mut stack = vec![root.to_path_buf()];
    while let Some(path) = stack.pop() {
        for entry in
            fs::read_dir(&path).with_context(|| format!("read directory {}", path.display()))?
        {
            let entry = entry?;
            let path = entry.path();
            if entry.file_type()?.is_dir() {
                stack.push(path);
            } else {
                file.push(path);
            }
        }
    }
    file.sort();
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    use tempfile::TempDir;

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
}
