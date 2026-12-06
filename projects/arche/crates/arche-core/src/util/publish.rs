//! Whole-file publishing: the file is built under `tmp/`, flushed, and renamed onto its name, so
//! a reader sees the old file or the new one and a writer killed halfway leaves neither a
//! truncated file nor a stray one ([`sweep_temporary`]).

use std::fs;
use std::fs::TryLockError;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use super::lock::{lock_file, lock_file_shared};
use super::path::unique_tmp_path;

/// The prefix of every file this crate builds under `tmp/` and renames onto a name.
///
/// [`sweep_temporary`] collects the files under `tmp/` that carry it, so this is the one
/// stem a creator may use for a file it has not published yet: a file built under any other
/// name would be one no sweep ever removes.
pub(crate) const TEMPORARY_PREFIX: &str = "write";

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
            // A publish that did not happen is a failure, whatever the reason:
            // the guard drops with content that never reached `path`, so
            // answering `Ok` here would report a write that lost its bytes. The
            // rename error carries the reason (`AlreadyExists` when the target is
            // a non-empty directory, `EISDIR`/`ENOTDIR`/`EXDEV` otherwise).
            Err(error) => Err(error).with_context(|| {
                format!("publish {} (the temporary file is dropped)", path.display())
            }),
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

/// Build a file under `tmp_dir`, created and locked there, with [`TEMPORARY_PREFIX`] as its
/// stem.
///
/// This is the one place a temporary file under `tmp/` is created: [`write_temporary`] fills
/// what it returns and [`crate::util::Lease::take`] renames it onto the name of a lease, so
/// both are named the way [`sweep_temporary`] looks for. A creator killed before it publishes
/// (a writer inside `fill`, a taker between this file and its name) therefore leaves a file
/// the sweep collects, instead of one that stays for the life of the repository.
pub(super) fn lock_temporary(tmp_dir: &Path) -> Result<(PathBuf, fs::File)> {
    fs::create_dir_all(tmp_dir).with_context(|| format!("create {}", tmp_dir.display()))?;
    let path = unique_tmp_path(tmp_dir, TEMPORARY_PREFIX);
    // Held only while the name is created and locked, so a sweep never sees an
    // unlocked temporary file that someone is about to take. The lock itself is what
    // says a file has a creator, so it is enough from here on.
    let _sweep = lock_file_shared(&sweep_lock_path(tmp_dir))?;
    let file = fs::File::create(&path)
        .with_context(|| format!("create temporary file {}", path.display()))?;
    if let Err(error) = file.lock() {
        let _ = fs::remove_file(&path);
        return Err(error).with_context(|| format!("lock {}", path.display()));
    }
    Ok((path, file))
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
    let (path, file) = lock_temporary(tmp_dir)?;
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
        // The publish is a rename onto the name the content earns, so the bytes
        // have to be on disk before the name exists: an fsync failure (ENOSPC on
        // a delayed-allocation filesystem, EIO, a network volume timing out)
        // would otherwise be published as a complete record, and the only thing
        // the name would vouch for is the length the page cache had.
        file.sync_all()?;
    }
    Ok(temporary)
}

/// Remove the temporary files a writer was killed while filling.
///
/// Every whole-file publish stages its content under `tmp/` and renames it onto
/// its name, and a writer that is killed before the rename - the pack a repack
/// publishes, a pack a transfer staged, a record, a ref, the file a lease's name is
/// published from - leaves that file there. Nothing else looks inside `tmp/`, so
/// without this the largest file one operation writes stays for the life of the
/// repository.
///
/// A temporary file is held by its creator ([`lock_temporary`]) for as long as it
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
        // A file this crate built under `tmp/` is named
        // `<TEMPORARY_PREFIX>-<pid>-<nanos>-<counter>.tmp` ([`lock_temporary`]); every
        // other name there is somebody else's.
        let Some(stem) = name.strip_prefix(TEMPORARY_PREFIX) else {
            continue;
        };
        if !stem.starts_with('-') || !stem.ends_with(".tmp") {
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

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::Write;

    use tempfile::TempDir;

    use super::*;
    use crate::util::list_files;

    /// A lease is published from the file every other temporary file is built as
    /// ([`lock_temporary`]): a taker killed between building its file and giving it its name
    /// leaves one the sweep collects, not one that stays for the life of the repository.
    #[test]
    fn the_temporary_file_of_a_lease_is_swept_when_its_taker_was_killed() {
        let temp = TempDir::new().unwrap();
        let tmp = temp.path().join("tmp");
        let (leftover, file) = lock_temporary(&tmp).unwrap();
        // The taker is gone: the kernel gave the lock back with its process.
        drop(file);

        assert_eq!(sweep_temporary(&tmp).unwrap(), 1);
        assert!(!leftover.exists(), "the file of a killed taker was kept");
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
        let leftover = unique_tmp_path(&tmp, TEMPORARY_PREFIX);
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
