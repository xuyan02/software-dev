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
    let temp = write_temporary(tmp_dir, fill)?;
    temp.publish(path)
}

/// A file being built under `tmp_dir`, held until it is published or given up.
///
/// The guard is what makes a temporary file whose writer is gone recognisable: it
/// holds an operating-system lock on the file ([`sweep_temporary`]), so a file in
/// `tmp/` that nobody holds is one whose writer was killed - `SIGKILL`, an
/// out-of-memory kill, a stopped container - and can be collected. Dropping the
/// guard without publishing removes the file: a failed or abandoned write leaves
/// nothing behind.
#[derive(Debug)]
pub struct Temporary {
    path: PathBuf,
    /// The handle the lock lives on; dropping it releases the lock.
    file: Option<fs::File>,
}

impl Temporary {
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Move the file onto `path`, where readers see it whole.
    pub fn publish(mut self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("create directory {}", parent.display()))?;
        }
        match fs::rename(&self.path, path) {
            Ok(()) => {
                // The file is under its real name now; there is nothing left to
                // remove when the guard drops.
                self.file.take();
                Ok(())
            }
            // Naming the file took its content, and the target is already a
            // directory: what was written is not published, and is collected.
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
            Err(error) => Err(error).with_context(|| format!("publish {}", path.display())),
        }
    }
}

impl Drop for Temporary {
    fn drop(&mut self) {
        // The name goes while the lock is still held, so a sweep is never handed a
        // file that is already being removed; the lock then goes with the handle.
        let _ = fs::remove_file(&self.path);
        self.file.take();
    }
}

/// The lock a temporary file's creator and [`sweep_temporary`] exclude each other
/// with.
///
/// The file is created and locked under the shared side of this lock, so a sweep
/// cannot meet a temporary file in the window between its name existing and its
/// writer holding it - the window in which the file would look abandoned.
fn sweep_lock_path(tmp_dir: &Path) -> PathBuf {
    tmp_dir.join("sweep.lock")
}

/// Build a file under `tmp_dir`, held by the returned guard until it is published.
///
/// The caller publishes it under the name its content earns - a pack is named
/// after the record set it holds, which is only known once the file is written -
/// so the write and the naming are two steps.
pub fn write_temporary<F>(tmp_dir: &Path, fill: F) -> Result<Temporary>
where
    F: FnOnce(&mut fs::File) -> Result<()>,
{
    fs::create_dir_all(tmp_dir).with_context(|| format!("create {}", tmp_dir.display()))?;
    let path = unique_tmp_path(tmp_dir, "write");
    let file = {
        // Held only while the name is created and locked, so a sweep never sees an
        // unlocked temporary file that someone is about to write.
        let _sweep = lock_file_shared(&sweep_lock_path(tmp_dir))?;
        let file = fs::File::create(&path)
            .with_context(|| format!("create temporary file {}", path.display()))?;
        if let Err(error) = file.lock() {
            let _ = fs::remove_file(&path);
            return Err(error).with_context(|| format!("lock {}", path.display()));
        }
        file
    };
    let mut temporary = Temporary {
        path,
        file: Some(file),
    };
    {
        let file = temporary
            .file
            .as_mut()
            .expect("the temporary file stays open until it is published");
        // A failed fill returns here, and dropping the guard removes the file.
        fill(file)?;
        file.sync_all().ok();
    }
    Ok(temporary)
}

/// Remove the temporary files a writer was killed while filling.
///
/// Every whole-file publish stages its content under `tmp/` and renames it onto
/// its name, and a writer that is killed before the rename - the pack a repack
/// publishes, a pack a transfer staged, a record, a ref - leaves that file there.
/// Nothing else looks inside `tmp/`, so without this the largest file one operation
/// writes stays for the life of the repository.
///
/// A temporary file is held by its writer ([`write_temporary`]) for as long as it
/// exists, so a file under `tmp/` whose lock is free has no writer left and is
/// garbage. The sweep runs under the exclusive side of [`sweep_lock_path`], which
/// is what a creator holds while it makes the name and takes the lock: no file is
/// seen, and removed, in between. A file that is not one this version wrote -
/// another tool's, a leftover of an older naming - is left alone.
pub fn sweep_temporary(tmp_dir: &Path) -> Result<usize> {
    if !tmp_dir.is_dir() {
        return Ok(0);
    }
    let _sweep = lock_file(&sweep_lock_path(tmp_dir))?;
    let mut removed = 0;
    for entry in
        fs::read_dir(tmp_dir).with_context(|| format!("read directory {}", tmp_dir.display()))?
    {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !name.starts_with("write-") || !name.ends_with(".tmp") {
            continue;
        }
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            continue;
        }
        let file = match fs::File::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error).with_context(|| format!("open {}", path.display())),
        };
        match file.try_lock() {
            // The lock is free: the writer that took it is gone.
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => continue,
            Err(TryLockError::Error(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                continue;
            }
            Err(TryLockError::Error(error)) => {
                return Err(error).with_context(|| format!("lock {}", path.display()));
            }
        }
        // Released before the file goes: another sweep may take it next.
        drop(file);
        match fs::remove_file(&path) {
            Ok(()) => removed += 1,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("remove {}", path.display()));
            }
        }
    }
    Ok(removed)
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

/// Take the exclusive lock at `path`, whose name appears only once the lock is held.
///
/// A holder whose file is itself the answer to "is anybody holding this" - a lease another
/// process may find and probe instead of locking - cannot create the file and then lock
/// it: between the two steps the name is there and nobody holds it, and a reader asking in
/// that window is told the holder is gone. Building the file under `tmp_dir` and renaming
/// it onto `path` closes the window, because the rename is what publishes both the name and
/// the lock at once. The file is built under the same lock a sweep takes, so a holder that
/// is killed in between leaves a temporary file [`sweep_temporary`] collects, not a name
/// that looks held.
pub fn lock_new_file(path: &Path, tmp_dir: &Path) -> Result<FileLock> {
    fs::create_dir_all(tmp_dir)
        .with_context(|| format!("create directory {}", tmp_dir.display()))?;
    let temporary = unique_tmp_path(tmp_dir, "write");
    let file = {
        // Held only while the name is created and locked, so a sweep never sees an
        // unlocked temporary file that someone is about to take.
        let _sweep = lock_file_shared(&sweep_lock_path(tmp_dir))?;
        let file = fs::File::create(&temporary)
            .with_context(|| format!("create temporary file {}", temporary.display()))?;
        if let Err(error) = file.lock() {
            let _ = fs::remove_file(&temporary);
            return Err(error).with_context(|| format!("lock {}", temporary.display()));
        }
        file
    };
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("create directory {}", parent.display()))?;
    }
    if let Err(error) = fs::rename(&temporary, path) {
        let _ = fs::remove_file(&temporary);
        return Err(error).with_context(|| format!("lock {}", path.display()));
    }
    Ok(FileLock { file })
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

    /// A lock published with its name appears already held: a reader that finds the name
    /// never meets a holder that has not taken its lock yet, which is what makes the name of
    /// such a file an answer to "is anybody holding this".
    #[test]
    fn a_name_published_with_its_lock_is_held_from_the_start() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("leases").join("pass-1");
        let held = lock_new_file(&path, &temp.path().join("tmp")).unwrap();
        assert!(path.is_file(), "the name was not published");
        assert!(
            try_lock_file(&path).unwrap().is_none(),
            "the name was published without its lock"
        );
        drop(held);
        assert!(try_lock_file(&path).unwrap().is_some());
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

    /// A temporary file is held by its writer for as long as it exists, so what is
    /// left in `tmp/` without a holder is what a killed writer left there - the
    /// pack a push repacks into, for one - and the sweep is the only path that
    /// removes it.
    #[test]
    fn a_temporary_file_without_a_writer_is_swept() {
        let temp = TempDir::new().unwrap();
        let tmp = temp.path().join("tmp");
        let running = write_temporary(&tmp, |file| {
            file.write_all(b"a pack being rewritten")?;
            Ok(())
        })
        .unwrap();
        // What a writer killed inside `fill` leaves: the name, with nobody holding
        // it.
        let leftover = unique_tmp_path(&tmp, "write");
        fs::write(&leftover, b"half a pack").unwrap();

        assert_eq!(sweep_temporary(&tmp).unwrap(), 1);
        assert!(!leftover.exists(), "the file of a killed writer was kept");
        assert!(
            running.path().is_file(),
            "a file that is still being written was swept"
        );

        // A published file is under its own name and is no temporary file any more.
        let target = temp.path().join("published");
        running.publish(&target).unwrap();
        assert_eq!(sweep_temporary(&tmp).unwrap(), 0);
        assert!(target.is_file());
    }

    /// A write that fails is not one nothing collects: the guard removes what it
    /// wrote, so the only files a sweep ever sees are those of killed writers.
    #[test]
    fn a_failed_write_leaves_no_temporary_file() {
        use anyhow::bail;

        let temp = TempDir::new().unwrap();
        let tmp = temp.path().join("tmp");
        let error = write_temporary(&tmp, |file| {
            file.write_all(b"half")?;
            bail!("the disk is full");
        })
        .expect_err("a failed fill");
        assert!(
            format!("{error:#}").contains("the disk is full"),
            "{error:#}"
        );
        assert_eq!(list_files(&tmp).unwrap().len(), 1, "the sweep lock only");
        assert_eq!(sweep_temporary(&tmp).unwrap(), 0);
    }
}
