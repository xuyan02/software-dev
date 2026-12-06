//! The lease protocol: a name published by its holder, and the lock that says the holder is
//! still there.
//!
//! Every lease in this crate is one of these - the staging area of a transfer, the change of a
//! record set, the claim of an initialisation, the marker of a clone - so the four rules a lease
//! is made of each have one place: the name appears only once the lock is held
//! ([`take_lock_file`]), "is anybody there" is asked with the shared side ([`Lease::state`]), a
//! name nobody holds is collected best effort ([`Lease::collect`]), and the directory a command
//! works in is held by that command ([`UseOfADirectory`]).

use std::fs;
use std::fs::TryLockError;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use super::lock::{FileLock, lock_file, try_lock_file_alone, try_lock_file_shared};
use super::publish::lock_temporary;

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
    Ok(FileLock::of_locked_file(file))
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
    /// [`crate::util::sweep_temporary`] collects instead of one that stays for the life of the repository.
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
    /// between - a name is one holder's own ([`crate::util::unique_session_id`]), and a holder that starts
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
/// ([`crate::util::sweep_temporary`] removes only the files a writer was building).
fn lease_names_lock(tmp_dir: &Path) -> PathBuf {
    tmp_dir.join("leases.lock")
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
/// of a removal ([`crate::lifecycle::clone::CloneLeftover::take_back`], [`crate::lifecycle::take_back_a_build_nobody_is_using`],
/// [`crate::lifecycle::Initialisation`]'s `Drop`).
///
/// A removal is the one user whose whole subject is the directory's own end, and it is the use that
/// covers the whole of it: the removal moves the tree away in one step and empties it under the name
/// it was moved to ([`crate::lifecycle::removal::take_the_directory_away`]), so a command or a build that was inside would be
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
    use std::time::Duration;

    use anyhow::bail;
    use tempfile::TempDir;

    use super::*;
    use crate::race::{Asked, Racers};
    use crate::util::try_lock_file;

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
}
