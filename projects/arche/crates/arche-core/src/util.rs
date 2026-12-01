use std::fs;
use std::fs::{OpenOptions, TryLockError};
use std::io::{Read, Write};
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

/// A name that one session in this process can use for itself.
///
/// The pid separates processes and the counter separates concurrent sessions
/// inside one process. The clock alone does not: `as_nanos()` only expands the
/// granularity of the clock it reads, so two calls in the same tick - common on
/// virtualised and container clocks, whose real granularity is microseconds -
/// return the same number, and two sessions would then be handed the same name.
pub fn unique_session_id(prefix: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}{}-{nanos}-{counter}", std::process::id())
}

pub fn write_atomic(path: &Path, bytes: &[u8], tmp_dir: &Path) -> Result<()> {
    write_atomic_with(path, tmp_dir, |file| {
        file.write_all(bytes)
            .with_context(|| format!("write temporary file for {}", path.display()))
    })
}

/// Publish `path` from a whole file built by `fill`.
///
/// The file is written under `tmp_dir` and then renamed onto `path`, so a reader
/// sees either the old file or the new one, and a write that fails or is killed
/// halfway leaves the old file in place instead of a truncated one. This is the
/// form to use when the content is too large to hold in memory at once: `fill`
/// writes it straight to the temporary file.
pub fn write_atomic_with<F>(path: &Path, tmp_dir: &Path, fill: F) -> Result<()>
where
    F: FnOnce(&mut fs::File) -> Result<()>,
{
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("create directory {}", parent.display()))?;
    }
    let temp = write_temporary(tmp_dir, fill)?;
    publish_temporary(&temp, path)
}

/// Build a file under `tmp_dir` and leave it there, unpublished.
///
/// The caller publishes it under the name its content earns - a pack is named
/// after the record set it holds, which is only known once the file is written -
/// so the write and the naming are two steps. A failed `fill` removes the
/// temporary file here: an unpublished file under `tmp/` is one nothing collects.
pub fn write_temporary<F>(tmp_dir: &Path, fill: F) -> Result<PathBuf>
where
    F: FnOnce(&mut fs::File) -> Result<()>,
{
    fs::create_dir_all(tmp_dir).with_context(|| format!("create {}", tmp_dir.display()))?;
    let temp = unique_tmp_path(tmp_dir, "write");
    let filled = fs::File::create(&temp)
        .with_context(|| format!("create temporary file {}", temp.display()))
        .and_then(|mut file| {
            fill(&mut file)?;
            file.sync_all().ok();
            Ok(())
        });
    if let Err(error) = filled {
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
    Ok(temp)
}

/// Move a file written by [`write_temporary`] onto `path`.
///
/// The rename is what makes the file appear whole: a reader sees either what was
/// under `path` or the new content, never a half-written file.
pub fn publish_temporary(temp: &Path, path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("create directory {}", parent.display()))?;
    }
    match fs::rename(temp, path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            let _ = fs::remove_file(temp);
            Ok(())
        }
        Err(error) => {
            let _ = fs::remove_file(temp);
            Err(error).with_context(|| format!("publish {}", path.display()))
        }
    }
}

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

/// Whether two files hold the same bytes.
///
/// Compared in chunks, so a pair of pack files - the largest thing a transfer
/// carries - can be told apart without holding either of them in memory.
pub fn files_equal(left: &Path, right: &Path) -> Result<bool> {
    let left_len = fs::metadata(left)
        .with_context(|| format!("read {}", left.display()))?
        .len();
    let right_len = fs::metadata(right)
        .with_context(|| format!("read {}", right.display()))?
        .len();
    if left_len != right_len {
        return Ok(false);
    }
    let mut left_file = fs::File::open(left).with_context(|| format!("open {}", left.display()))?;
    let mut right_file =
        fs::File::open(right).with_context(|| format!("open {}", right.display()))?;
    let mut left_chunk = vec![0u8; 64 * 1024];
    let mut right_chunk = vec![0u8; 64 * 1024];
    loop {
        let read = left_file
            .read(&mut left_chunk)
            .with_context(|| format!("read {}", left.display()))?;
        if read == 0 {
            return Ok(true);
        }
        right_file
            .read_exact(&mut right_chunk[..read])
            .with_context(|| format!("read {}", right.display()))?;
        if left_chunk[..read] != right_chunk[..read] {
            return Ok(false);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;
    use std::time::Duration;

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

    /// Two files are compared in chunks, so the comparison says nothing about how
    /// large they are: equal bytes, one byte changed in the middle, and a longer
    /// file all have to be told apart.
    #[test]
    fn files_are_compared_by_their_bytes() {
        let dir = tempfile::TempDir::new().unwrap();
        let left = dir.path().join("left");
        let right = dir.path().join("right");
        fs::write(&left, b"same bytes").unwrap();
        fs::write(&right, b"same bytes").unwrap();
        assert!(files_equal(&left, &right).unwrap());

        fs::write(&right, b"other byte").unwrap();
        assert!(!files_equal(&left, &right).unwrap());

        fs::write(&right, b"same bytes and more").unwrap();
        assert!(!files_equal(&left, &right).unwrap());
    }

    /// Two names of one process differ even when the clock does not move: the
    /// nanosecond part only expands the granularity of the clock it reads, so two
    /// calls in one tick return the same number.
    #[test]
    fn session_names_do_not_repeat_within_a_process() {
        let mut names = std::collections::HashSet::new();
        for _ in 0..1000 {
            let name = unique_session_id("fetch-");
            assert!(names.insert(name.clone()), "{name} was handed out twice");
        }
    }
}
