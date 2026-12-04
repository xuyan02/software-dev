use std::fs;
use std::fs::{OpenOptions, TryLockError};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};

use crate::hash::Hash32;

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// The prefix of every file this crate builds under `tmp/` and renames onto a name.
///
/// [`sweep_temporary`] collects the files under `tmp/` that carry it, so this is the one
/// stem a creator may use for a file it has not published yet: a file built under any other
/// name would be one no sweep ever removes.
pub(crate) const TEMPORARY_PREFIX: &str = "write";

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
/// what it returns and [`Lease::take`] renames it onto the name of a lease, so both are named
/// the way [`sweep_temporary`] looks for. A creator killed before it publishes - a writer
/// inside `fill`, a taker between this file and its name - therefore leaves a file the sweep
/// collects, instead of one that stays for the life of the repository.
fn lock_temporary(tmp_dir: &Path) -> Result<(PathBuf, fs::File)> {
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

/// What a take of a lease name answered: the name as this caller's own, or the one reason it is
/// not - said apart because the two reasons are not the same fact about the directory.
///
/// A name another holder has is a competitor: a caller that waits for one retries, and a race's
/// round is about the holder it met. A name that could not be asked about is nobody's answer -
/// the directory, the name or its lock refused, so neither "another holder has it" nor "nobody
/// has it" can be given - and no holder refused this take at all. A caller that folded them
/// would wait for a competitor that was never there, or report a directory it cannot read as one
/// somebody else is filling.
///
/// The answer is the take's own, and not one a caller may re-derive by asking the name again
/// afterwards: the take is refused inside `tmp/leases.lock`, that read is outside it, and the
/// name can change hands in between. [`Lease::take`] folds the two answers because a record-set
/// change or a push session does the same thing with both - it has no name, and that is all it
/// needs - while the callers whose next step depends on which one it met
/// (`crate::lifecycle::Initialisation::claim`, `crate::lifecycle::CloneLease::take`,
/// `crate::lifecycle::clone_leftover`) read them here.
pub(crate) enum Take<T> {
    /// The name is this caller's: taken over if it was free, published with its lock on it.
    Taken(T),
    /// Another holder has the name.
    HeldByAnotherHolder,
    /// The name could not be asked about, so neither of the other two answers can be given.
    CouldNotAsk,
}

impl<T> Take<T> {
    /// This answer as the thing a take hands over, or nothing: the two answers that are not a
    /// take, folded into the one a caller that acts on them the same way reads
    /// ([`Lease::take`]).
    pub(crate) fn taken(self) -> Option<T> {
        match self {
            Take::Taken(taken) => Some(taken),
            Take::HeldByAnotherHolder | Take::CouldNotAsk => None,
        }
    }

    /// The same answer about what `f` makes of the thing the take handed over.
    pub(crate) fn map<U>(self, f: impl FnOnce(T) -> U) -> Take<U> {
        match self {
            Take::Taken(taken) => Take::Taken(f(taken)),
            Take::HeldByAnotherHolder => Take::HeldByAnotherHolder,
            Take::CouldNotAsk => Take::CouldNotAsk,
        }
    }
}

/// Take the lock at `path` if its name is free, publishing the name from a file built and
/// locked under `tmp_dir`.
///
/// This is the one sequence a lease is published by, whether the caller keeps it as a
/// [`Lease`], a name of its own, or hands it to a caller that reads the name directly
/// (`crate::lifecycle::CloneLease`): the two steps a taker shares with a collector - "who
/// holds this name" and "publish the name" - happen under [`lease_names_lock`], and the
/// name appears only once its lock is on it ([`publish_lock_file`]), so "the name is there
/// and nobody holds it" always means the holder is gone and never that a taker is between
/// those two steps. Publishing over a name somebody may be holding is the failure this
/// prevents, which is why a name another holder has - and one that cannot be asked about, for
/// the same reason - is not this caller's ([`Take`]).
///
/// The lock is taken here and given back with this answer; a caller that asks about two names as one
/// question takes it around both instead ([`lock_lease_names`],
/// [`take_lock_file_under_the_names`]).
pub(crate) fn take_lock_file(path: &Path, tmp_dir: &Path) -> Result<Take<FileLock>> {
    let _names = lock_lease_names(tmp_dir)?;
    take_lock_file_under_the_names(path, tmp_dir)
}

/// Take the lock that serialises publishing and collecting the leases of one repository.
///
/// [`take_lock_file`] and [`Lease::collect`] take it for their look and their one step, and they give
/// it back with the answer they were asked for. A caller that asks about more than one name as one
/// question takes it for the whole of that question instead, because what a look answers is true only
/// while no name of the directory is published or collected: that is what this lock is for, and a
/// name another caller publishes between two looks of the same question is a name the question never
/// saw (`crate::lifecycle::clone_leftover`).
///
/// Held for as long as the guard lives and never across a caller's own long work: a collection runs
/// what the name protected after it is given back ([`Lease::collect`]), and a question that hands a
/// directory over to a removal answers first and empties afterwards.
pub(crate) fn lock_lease_names(tmp_dir: &Path) -> Result<FileLock> {
    lock_file(&lease_names_lock(tmp_dir))
}

/// [`take_lock_file`] for a caller that holds the names of the directory already
/// ([`lock_lease_names`]): the two steps that lock is held for - the look at the name, and the publish
/// of it - with the lock around them taken by the caller.
///
/// The two steps are one answer for the same reason as in [`take_lock_file`]; what a caller gains by
/// holding the lock itself is that the look it made before this take is still true here, which is
/// what a question about two names needs.
pub(crate) fn take_lock_file_under_the_names(
    path: &Path,
    tmp_dir: &Path,
) -> Result<Take<FileLock>> {
    match Lease::state(path) {
        LeaseState::Free => {}
        LeaseState::Held => return Ok(Take::HeldByAnotherHolder),
        LeaseState::Unknown => return Ok(Take::CouldNotAsk),
    }
    publish_lock_file(path, tmp_dir).map(Take::Taken)
}

/// Publish the lock at `path` from a file built and locked under `tmp_dir`.
///
/// The name and its lock appear as one step: the file is built and locked where a sweep
/// looks for temporary files, and renamed onto `path`, so the lock travels with the name.
/// A file created first and locked afterwards would be a name that is there with nobody
/// holding it for the length of that window, and every reader of these names takes a free
/// one as "the holder is gone" ([`Lease::state`], `crate::lifecycle::clone_leftover`).
///
/// What it replaces is the name of a holder that is gone, or nothing at all: it is not the
/// place that decides whether the name is free, [`take_lock_file`] asks first and the
/// other callers check as well.
fn publish_lock_file(path: &Path, tmp_dir: &Path) -> Result<FileLock> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("create directory {}", parent.display()))?;
    }
    let (temporary, file) = lock_temporary(tmp_dir)?;
    if let Err(error) = fs::rename(&temporary, path) {
        let _ = fs::remove_file(&temporary);
        return Err(error).with_context(|| format!("publish the lock file {}", path.display()));
    }
    Ok(FileLock { file })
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

/// A name published by its holder, and the lock that says the holder is still there.
///
/// Every lease in this crate is one of these: the staging area of a transfer
/// ([`crate::maintenance`]) and the change of a record set ([`crate::records`]) are held the
/// same way, so the three rules a lease is made of - the name appears only once the lock is
/// held, "is anybody there" is asked with the shared side, and a name nobody holds is
/// collected best effort - each have one place, here.
///
/// The name is the answer to "is its holder still there": the lock lives on the file itself,
/// so the kernel releases it when the holder's process ends, however it ends, and a name
/// nobody holds is a holder that is gone ([`Lease::state`]). It cannot be created first and
/// locked afterwards - between those two steps the name is there and nobody holds it, and a
/// reader asking in that window is told the holder is gone - so it is built under the
/// directory of the temporary files, locked there, and only then given its name
/// ([`Lease::take`]).
#[derive(Debug)]
pub struct Lease {
    path: PathBuf,
    /// Whether the name at `path` is still this holder's to give back when it goes. False once the
    /// name is not this holder's to take down any more ([`Self::give_back_the_lock_only`]).
    name_is_here: bool,
    /// The lock the name stands for. Dropped after the name, so no reader is handed a name
    /// whose lock has just been released.
    _lock: FileLock,
}

/// What the name of a lease says about the holder that published it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeaseState {
    /// Its holder has it: the name belongs to a live holder.
    Held,
    /// Nobody has it: the holder that published the name is gone.
    Free,
    /// It cannot be asked - the directory, the file or its lock refused - so neither answer
    /// can be given.
    Unknown,
}

impl Lease {
    /// Publish the name at `path` and hold it, unless a holder that is still there has it.
    ///
    /// A name a holder that is gone left behind is taken over - what is left of it is a
    /// name, and replacing it is the only thing this does to one. `Ok(None)` is a name
    /// another holder has, and one whose state cannot be told.
    ///
    /// The name appears already locked, published by [`take_lock_file`]: the file is built
    /// under `tmp_dir` with its lock on it and renamed onto `path`, so "the name is there
    /// and nobody holds it" means "the holder is gone" for every reader. That is the one
    /// step a holder shares with a collector, so it is held for as long as publishing a
    /// name takes and never for as long as a holder lives: a caller that takes leases while
    /// holding a lock of its own (the push session registry does) waits for another
    /// publication, not for another session.
    ///
    /// The file it builds is the file every other temporary file is ([`lock_temporary`]), so
    /// a taker killed between building it and publishing the name leaves one
    /// [`sweep_temporary`] collects instead of one that stays for the life of the repository.
    pub fn take(path: &Path, tmp_dir: &Path) -> Result<Option<Lease>> {
        // The two answers that are not a take are the same for this caller: what it hands out
        // is a name a record-set change or a push session has or has not, and either answer
        // leaves it with nothing to publish. What they mean is said apart for the callers that
        // act on them differently ([`Self::take_said_apart`]).
        Ok(Self::take_said_apart(path, tmp_dir)?.taken())
    }

    /// The same take, with the two answers that are not a take said apart ([`Take`]).
    ///
    /// [`Self::take`] folds them, because its callers do the same thing with both; a caller
    /// whose next step depends on which one it met reads them here: a claim refused by another
    /// holder is a competitor to wait for, while a name that could not be asked about is no
    /// holder at all, and a caller that waited on it would blame somebody who was never there.
    /// The answer is the take's own and not one read back afterwards: the take is refused under
    /// `tmp/leases.lock` and that read is outside it.
    pub(crate) fn take_said_apart(path: &Path, tmp_dir: &Path) -> Result<Take<Lease>> {
        Ok(take_lock_file(path, tmp_dir)?.map(|lock| Self::published(path, lock)))
    }

    /// The same take, under names the caller already holds ([`lock_lease_names`]).
    ///
    /// What a caller gains by holding the lock itself is that more than one name is asked as one
    /// question: the take of this name happens under the same lock as the look that read the others,
    /// so a name another holder published in between - a clone's marker, a second initialisation's
    /// claim - is not a name the question missed (`crate::lifecycle::clone_leftover`).
    pub(crate) fn take_under_the_names(path: &Path, tmp_dir: &Path) -> Result<Take<Lease>> {
        Ok(take_lock_file_under_the_names(path, tmp_dir)?.map(|lock| Self::published(path, lock)))
    }

    /// The lease on `path`, from a take of that name that handed over its lock.
    fn published(path: &Path, lock: FileLock) -> Self {
        Self {
            path: path.to_path_buf(),
            name_is_here: true,
            _lock: lock,
        }
    }

    /// Give the lock up without removing the name: the name at `path` is not this holder's to take
    /// down.
    ///
    /// Two things make a name not its publisher's to unlink, and both are a directory this holder
    /// does not have to itself any more:
    ///
    /// * the directory the name lives in was moved away by the removal that took it, and what is at
    ///   the same path afterwards is a different name - one a build that made the directory again
    ///   published, with its own lock on it. Unlinking that path when this holder goes would take the
    ///   new holder's name away while it still holds it, and a name that is not there is a name nobody
    ///   publishes: the next taker would fill the directory the build is filling
    ///   (`crate::lifecycle::Initialisation::take_back`,
    ///   `crate::lifecycle::CloneLeftover::take_back`);
    /// * the directory was left behind - the removal was refused, or the tree could not be moved out
    ///   of the way, and such a removal removes nothing at all - and the name is what makes that
    ///   leftover fillable: a `.arche` carrying a free `init.lock` is an unfinished claim a rerun
    ///   fills (`crate::lifecycle::occupancy`), while the same directory with the name taken away from
    ///   it is damage no rerun may fill. A removal that could not take the directory therefore brings
    ///   the name back as it found it, free
    ///   (`crate::lifecycle::Initialisation::take_back`, `crate::lifecycle::CloneLeftover::take_back`).
    ///
    /// Those are one thing to this holder: what it still has is the lock, and the name is not its
    /// business any more, whichever of the two left it that way.
    pub(crate) fn give_back_the_lock_only(mut self) {
        self.name_is_here = false;
    }

    /// What the name at `path` says about the holder that published it, without keeping
    /// anybody out.
    ///
    /// The question is "is anybody there", so it is asked with the *shared* side, while
    /// every holder takes its lease *exclusively*: any number of askers take the shared side
    /// of one lease at the same time, so two of them never read each other's ask as a
    /// holder, and a live holder's lock refuses the question at once instead of making the
    /// asker wait for the holder to finish.
    pub fn state(path: &Path) -> LeaseState {
        let file = match fs::File::open(path) {
            Ok(file) => file,
            // A name that is not there is one nobody published, or one whose holder already
            // took it down: either way there is nobody behind it.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return LeaseState::Free,
            Err(_) => return LeaseState::Unknown,
        };
        match file.try_lock_shared() {
            // Nobody holds it exclusively: the holder that published this name is gone. The
            // shared lock is given back on the way out and kept nobody out while it was
            // held.
            Ok(()) => LeaseState::Free,
            Err(TryLockError::WouldBlock) => LeaseState::Held,
            Err(TryLockError::Error(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                LeaseState::Free
            }
            Err(TryLockError::Error(_)) => LeaseState::Unknown,
        }
    }

    /// Remove the name at `path` if its holder is gone, and what that holder left behind.
    ///
    /// The name is looked at and removed under [`lease_names_lock`], and those are the two
    /// steps that lock is held for: no collector removes the name a holder published after
    /// its look, and no holder takes over a name a collector is removing.
    ///
    /// `leftovers` runs after the name is gone and outside that lock, because the lock
    /// serialises the *names* of a repository's leases while what one name protects can be as
    /// large as a whole staged transfer: holding it for the collection would make every
    /// publisher of a lease - every record-set change and every push session, including the
    /// ones a caller takes under a lock of its own - wait for another session's area to be
    /// deleted. A collector killed before `leftovers` finished leaves what it was removing
    /// without its name, and that is a state the next pass collects: an area nobody leases is
    /// what [`crate::maintenance::sweep`] collects, and no holder takes the name over in
    /// between - a name is one holder's own ([`unique_session_id`]), and a holder that starts
    /// later publishes a name of its own instead of the one of a holder that is gone.
    ///
    /// Best effort, like every collection of a leftover: a directory or a name that cannot be
    /// asked about or removed is left for the next pass, and nothing is reported - a leftover
    /// that was not collected is not a failure of the operation that looked. The answer is
    /// whether this call found the holder gone.
    pub fn collect(path: &Path, tmp_dir: &Path, leftovers: impl FnOnce()) -> bool {
        {
            let Ok(_names) = lock_file(&lease_names_lock(tmp_dir)) else {
                return false;
            };
            if !matches!(Self::state(path), LeaseState::Free) {
                return false;
            }
            // A name that cannot be removed is one the next pass collects; what it protected
            // goes after this, and that is what this call was for.
            let _ = fs::remove_file(path);
        }
        leftovers();
        true
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        // The name goes while the lock is still held - the field after this one - so no
        // reader is handed a name whose lock is being released. No taker can be publishing
        // the same name here: one only takes over a name whose holder is gone, and this
        // holder is still there until after this removal. A name that is not this holder's to
        // take down is not unlinked, and left where it is
        // ([`Lease::give_back_the_lock_only`]).
        if self.name_is_here {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// What a holder of a lease name is told while it holds it: the name, held, every time it is
/// asked.
///
/// A taker that makes its name first and locks it afterwards is read as a holder that is gone
/// for the length of that window, and every reader of these names acts on that reading - a
/// collector hands what the name protects to a caller that removes it, `clone_leftover` hands a
/// clone's directory to a rerun, a second initialisation fills the directory the first one is
/// filling. The window is between two steps *inside* the taker, so only a competitor asking
/// throughout the publication can see it: no assertion made after the taker returns can.
#[cfg(test)]
pub(crate) fn assert_a_held_name_is_never_read_as_gone(name: &Path, what: &str) {
    for _ in 0..64 {
        a_held_name_is_still_there(name, what);
        std::thread::yield_now();
    }
}

/// One ask of the name a holder holds: [`assert_a_held_name_is_never_read_as_gone`], asked once.
#[cfg(test)]
pub(crate) fn a_held_name_is_still_there(name: &Path, what: &str) {
    assert_eq!(
        Lease::state(name),
        LeaseState::Held,
        "{what} was read as a holder that is gone"
    );
    assert!(name.is_file(), "the name of a live {what} was taken away");
}

/// The lock that serialises publishing and collecting the leases of one repository.
///
/// Publishing a name is a look followed by a rename and collecting one a look followed by a
/// removal, so the two have to be one step with respect to each other: a collector must not
/// remove the name a holder published after its look, and a holder must not take over a name
/// a collector is removing. Both take this lock for their two steps. It is a lock of its own
/// rather than one of the leases, because "nobody holds it" is exactly the state in which
/// there is no lease to exclude anybody with - and it lives under the temporary directory,
/// the one directory of the repository whose names answer for nothing
/// ([`sweep_temporary`] removes only the files a writer was building).
fn lease_names_lock(tmp_dir: &Path) -> PathBuf {
    tmp_dir.join("leases.lock")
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

/// The use a command holds on a `.arche` directory while it works in it.
///
/// A command that opens a repository works in its `.arche` for as long as it runs, and neither of
/// the two leases says so: the claim is an initialisation's and the marker is a clone's, so the
/// repository a command is reading and writing is, in the evidence a rerun takes a directory back
/// on ([`crate::lifecycle::clone_leftover`]), a directory nobody has - and the removal that evidence is for deleted
/// the `.arche` a running `arche fetch` was working in, with both sides reporting success. The user
/// of a repository is a somebody, so the use is a lock, and it is the kind many holders share: two
/// commands work in one repository at the same time.
///
/// It is a lock on the directory itself and not on a name inside it. A name would be published and
/// collected like every other lease, in a directory whose whole subject here is its removal, and
/// publishing one writes into a repository that a read-only checkout must still open - opening a
/// repository reads `.arche` and writes nothing, which is the "shared mirror" the sweeps are best
/// effort for. The directory's inode needs neither: taking it writes nothing, and the removal takes
/// it with the directory, so a directory a build makes again is a different one that nobody uses
/// yet.
///
/// Held shared by [`crate::Repository::open`] for as long as the value that opened it lives, by
/// [`crate::lifecycle::Initialisation::claim`] for as long as its build fills the directory, and alone for the length
/// of a removal ([`crate::lifecycle::CloneLeftover::take_back`], [`crate::lifecycle::take_back_a_build_nobody_is_using`],
/// [`crate::lifecycle::Initialisation`]'s `Drop`).
///
/// A removal is the one user whose whole subject is the directory's own end, and it is the use that
/// covers the whole of it: the removal moves the tree away in one step and empties it under the name
/// it was moved to ([`crate::lifecycle::take_the_directory_away`]), so a command or a build that was inside would be
/// working in a directory that is gone from its path - while the names in the tree say nothing about
/// the window, because they go with it. That is why a claim takes this use before it publishes its
/// name.
#[derive(Debug)]
pub(crate) struct UseOfADirectory {
    /// The lock on the directory's own inode, held until this value is dropped.
    _lock: FileLock,
}

impl UseOfADirectory {
    /// Take the use of `dir` as one of its users: shared, so every command that opens the repository
    /// takes one and none of them keeps another out - and so does an initialisation claiming the
    /// directory, which is one of its users for as long as its build fills it.
    ///
    /// `Ok(None)` is a removal holding the directory at this moment: the caller is told that the
    /// directory it opened - or is about to claim - is going away, instead of reading, or filling, a
    /// repository that is being deleted underneath it.
    pub(crate) fn take(dir: &Path) -> Result<Option<Self>> {
        Ok(try_lock_file_shared(dir)?.map(|lock| Self { _lock: lock }))
    }

    /// Take the use of `dir` away from every user for the length of a removal, unless one is using
    /// it right now: the exclusive side, which no shared take is given while it is held.
    /// `Ok(None)` is a directory a command is working in, or one a build is filling, and so one no
    /// removal may empty.
    pub(crate) fn take_alone(dir: &Path) -> Result<Option<Self>> {
        Ok(try_lock_file_alone(dir)?.map(|lock| Self { _lock: lock }))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;
    use std::time::Duration;

    use anyhow::bail;

    use super::*;
    use crate::race::{Asked, Racers};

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

    /// What one reader of a lease name asks: is the name of a live holder read as a name nobody
    /// holds?
    ///
    /// The answer is the half of a race's coverage evidence only the ask can give ([`Asked`]): a
    /// name that is not there is one this reader arrived before - the readers of the race below
    /// run from before a round's take publishes the name - so the ask is about nothing, and
    /// counting it would credit the race with an ask that asserted nothing. A name that is there
    /// and nobody holds is the rule the race is about broken, and the ask that saw it says so
    /// instead of counting itself as coverage. A name that cannot be asked about at all is
    /// neither: the reader says so ([`Asked::CouldNotAsk`]) rather than calling the directory's
    /// refusal a rule that was seen broken.
    ///
    /// A function of the name rather than a closure inside the race for that reason: what an ask
    /// was about is a claim about the implementation, so it is asked where it can be asked
    /// against a directory, which is what
    /// `the_question_of_a_lease_reader_says_what_it_asked_about` does.
    fn a_reader_of_a_lease_name(path: &Path) -> Result<Asked> {
        if !path.is_file() {
            // The name is published inside the take, so a reader that gets here first has
            // nothing to ask about.
            return Ok(Asked::Nothing);
        }
        match Lease::state(path) {
            LeaseState::Held => Ok(Asked::AboutTheHold),
            LeaseState::Free => {
                bail!("the name of a live holder was read as a name nobody holds")
            }
            LeaseState::Unknown => Ok(Asked::CouldNotAsk(format!(
                "the name of a live holder could not be asked about ({})",
                path.display()
            ))),
        }
    }

    /// The reader's half of the coverage evidence, asked of a directory instead of a race: the
    /// three answers it has to tell apart, and the one it reports rather than counts. Replacing
    /// either of the first two with "this ask was about what the test holds" makes this test
    /// fail, which is what keeps the race's coverage evidence from being a claim nothing checks.
    #[test]
    fn the_question_of_a_lease_reader_says_what_it_asked_about() {
        let temp = TempDir::new().unwrap();
        let tmp = temp.path().join("tmp");
        let path = temp.path().join("leases").join("pass-1");

        // Nothing is published yet: a reader that arrives before the take has nothing to ask
        // about, and a race that counted it would cover nothing.
        assert_eq!(
            a_reader_of_a_lease_name(&path).unwrap(),
            Asked::Nothing,
            "a reader that arrived before the name was published was counted as an ask about it"
        );

        let held = Lease::take(&path, &tmp)
            .unwrap()
            .expect("the name was free");
        assert_eq!(
            a_reader_of_a_lease_name(&path).unwrap(),
            Asked::AboutTheHold,
            "a reader of a name its holder held was not counted as an ask about it"
        );
        drop(held);
        // The holder took its name down: nothing to ask about either.
        assert_eq!(
            a_reader_of_a_lease_name(&path).unwrap(),
            Asked::Nothing,
            "a reader of a name its holder had taken down was counted as an ask about it"
        );

        // A name that is there with nobody holding it is the live holder read as gone - what a
        // take that publishes the name before its lock looks like. The ask reports it; counting
        // it would make this reading the very evidence the race exists to provide.
        fs::write(&path, b"").unwrap();
        let error = a_reader_of_a_lease_name(&path)
            .expect_err("a name nobody held was counted as an ask about a live holder");
        assert!(
            format!("{error:#}").contains("nobody holds"),
            "the reader failed for another reason: {error:#}"
        );
    }

    /// The name of a lease appears only once its lock is on it ([`take_lock_file`]): the file is
    /// built and locked under `tmp/` and renamed onto the name. What a reader asks with is
    /// [`Lease::state`] - the probe of a record set is one (`crate::records`) - and a name that
    /// is there and free is read as "the holder is gone": a name that appears before its lock
    /// is a live holder read as gone.
    ///
    /// The window is between two steps inside a taker, so no assertion made after the taker
    /// returns can see it: what it takes is a reader asking throughout the publication. A name
    /// that its holder takes down and the next take publishes again is what a reader cannot
    /// tell apart from that window, so the name of a round is given back inside `Round::end`,
    /// which the asks of that round run outside of. Whether the two sides ever met is the
    /// harness's to say (`crate::race::Rounds`): a reader says what it had to ask about
    /// ([`a_reader_of_a_lease_name`]), the harness whether a round of this test was in force for
    /// its ask.
    ///
    /// The readers are run by [`Racers`], like the races of `crate::repo`: they stop with this
    /// test's own work, the panic path - the one a regression is - included, so a failing run
    /// does not leave them asking under a directory that is already gone.
    #[test]
    fn a_name_being_published_is_never_read_as_a_name_nobody_holds() {
        let temp = TempDir::new().unwrap();
        let tmp = temp.path().join("tmp");
        let rounds = 4_000;
        let readers = 4;
        let mut racers = Racers::new();
        for _ in 0..readers {
            racers.spawn("a reader of a lease name", a_reader_of_a_lease_name);
        }
        racers.start();
        // The overlap is what this test is for: every round is held until a reader has asked
        // about that round's name, so a run which scheduled the two sides apart fails as "not
        // covered" at the round it missed instead of passing over rounds no reader looked at.
        // The bound is that round's, not the test's: a round a reader never got to is the failure,
        // so an earlier round that was covered cannot cut the wait short.
        let waited_for = Duration::from_secs(5);
        for round in 0..rounds {
            let path = temp.path().join("leases").join(format!("pass-{round}"));
            // The round is published before the take because the window this test is about is
            // inside the take: an ask the harness counts ran while this thread said the name was
            // what it held. The stretch before the name exists is inside the round too, and the
            // readers that get there say they asked about nothing ([`Asked`]).
            let held_by_round = racers.round(&path);
            let held = Lease::take(&path, &tmp)
                .unwrap()
                .unwrap_or_else(|| panic!("round {round}: the name was not free"));
            let covered = held_by_round.wait_for_a_covered_ask(waited_for);
            // Read while this round is still in force, so this is the state the asks of this
            // round saw; whether one of them was about it is the harness's answer above.
            a_held_name_is_still_there(&path, "a lease");
            // The name goes inside the end of the round, and no ask is halfway through it.
            held_by_round.end(|| drop(held));
            if !covered {
                break;
            }
        }
        racers.finish().report();
    }

    /// A name a holder that is gone left behind is taken over, and one a live holder has is left
    /// exactly as it is: taking a name over is what publishes _and_ holds it, so the holder of a
    /// name never loses it to another one. This is the rule once a name is published - the
    /// window in which it is being published is what
    /// [`a_name_being_published_is_never_read_as_a_name_nobody_holds`] races against.
    #[test]
    fn a_name_is_taken_over_only_when_its_holder_is_gone() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("leases").join("pass-1");
        let tmp = temp.path().join("tmp");

        let held = Lease::take(&path, &tmp)
            .unwrap()
            .expect("the name was free");
        assert!(
            Lease::take(&path, &tmp).unwrap().is_none(),
            "the name of a live holder was handed out again"
        );
        assert_eq!(Lease::state(&path), LeaseState::Held);
        drop(held);

        // Killed: the name is there and the kernel gave the lock back with the process.
        assert_eq!(Lease::state(&path), LeaseState::Free);
        let taken_over = Lease::take(&path, &tmp)
            .unwrap()
            .expect("the name of a holder that is gone was not taken over");
        assert_eq!(Lease::state(&path), LeaseState::Held);
        drop(taken_over);
    }

    /// A name nobody holds is collected together with what its holder left, and one a live
    /// holder has is never collected: "the lock is free" is the whole answer, so a collector
    /// cannot mistake a running holder for a killed one.
    #[test]
    fn the_leftovers_of_a_holder_that_is_gone_are_collected_as_one() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("leases").join("pass-1");
        let tmp = temp.path().join("tmp");
        let leftovers = temp.path().join("area");
        fs::create_dir_all(&leftovers).unwrap();

        let held = Lease::take(&path, &tmp)
            .unwrap()
            .expect("the name was free");
        assert!(
            !Lease::collect(&path, &tmp, || {
                panic!("a name a live holder has was collected")
            }),
            "the name of a live holder was collected"
        );
        assert!(path.is_file(), "collecting took the name of a live holder");
        drop(held);

        let collected = Lease::collect(&path, &tmp, || {
            fs::remove_dir_all(&leftovers).unwrap();
        });
        assert!(
            collected,
            "the name of a holder that is gone was not collected"
        );
        assert!(!path.exists(), "the name outlived its collection");
        assert!(!leftovers.exists(), "the leftovers outlived their lease");
    }

    /// Removing what a lease protected does not keep the repository's other leases shut: what
    /// a sweep deletes is a whole staged area, and every record-set change and every push
    /// session of the same repository publishes a lease while it runs.
    #[test]
    fn the_leftovers_of_a_holder_that_is_gone_are_removed_without_the_names_lock() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("leases").join("pass-1");
        let other = temp.path().join("leases").join("pass-2");
        let tmp = temp.path().join("tmp");

        let held = Lease::take(&path, &tmp)
            .unwrap()
            .expect("the name was free");
        drop(held);

        let collected = Lease::collect(&path, &tmp, || {
            assert!(
                try_lock_file(&lease_names_lock(&tmp)).unwrap().is_some(),
                "the names of the repository were held while the leftovers were removed"
            );
            // A lease of another name is published, and held, meanwhile.
            let published = Lease::take(&other, &tmp)
                .unwrap()
                .expect("the name was free");
            assert_eq!(Lease::state(&other), LeaseState::Held);
            drop(published);
        });
        assert!(
            collected,
            "the name of a holder that is gone was not collected"
        );
        assert!(!path.exists());
    }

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
