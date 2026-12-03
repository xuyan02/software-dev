//! The lifecycle of a repository directory: claim it, build it, or open it.
//!
//! `.arche` is published whole or not at all: `arche init` and `arche clone` are
//! commands a caller is told to run again, and a rerun only works in a directory
//! that holds no repository. The directory is therefore claimed by the one atomic
//! `create_dir` that makes it, and filled inside that claim; a failure takes the
//! directory back, and a process killed between the two leaves a claim nobody owns
//! that the next initialisation fills.
//!
//! The evidence for "nobody owns it" is the claim's lease - an operating-system
//! lock the kernel releases however the process ends - and the evidence for
//! "it is finished" is what the build publishes last: the bootstrap commit and
//! both snapshot tables. [`Occupancy`] is that judgement, and it is here, together
//! with the claim it is made for, so the two can be read as one rule: a directory
//! is a repository, a claim that never finished, or damage to a repository - and
//! only the middle one may be filled again.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::object::repo::{ARCHE_DIR, Repository};
use crate::util::{FileLock, Lease, take_lock_file};

/// Name of the lease an initialisation holds on the `.arche` directory it claimed.
///
/// Its presence marks the directory as a claim rather than a repository; the lock
/// on it says whether the claim still has an owner. See [`Initialisation`].
pub(crate) const INITIALISATION_LEASE: &str = "init.lock";

/// Name of the lease a clone holds on the repository it fills, for the whole clone.
///
/// [`Initialisation`]'s lease covers the build alone: a clone does its transfer, the
/// branches it completes and the refs it points after it, in a directory that already
/// holds a repository ([`Occupancy::Repository`]) and carries no `init.lock`, which is
/// the longest and most killable part of a clone. This lease is what tells that window
/// apart from a finished clone. See [`CloneLease`].
///
/// It speaks for a clone, not for a directory, so it is taken down by the clone that
/// holds it ([`CloneLease::finish`]) and by whatever adopts the directory afterwards
/// ([`forget_clone_leftover`]): a marker that outlived the clone is not evidence that the
/// repository around it is nobody's.
pub(crate) const CLONE_LEASE: &str = "clone.lock";

/// What a clone writes into its lease once its repository is published, before taking
/// the lease down.
///
/// It is the clone's answer to the one question a repository directory cannot answer on
/// its own: whether the clone that built it finished. Every other content - and no file
/// at all - is taken to mean that no clone is filling the directory any more, so
/// [`CloneLease::take`] empties the file it takes over. See [`CloneLease::finish`].
pub(crate) const CLONE_FINISHED: &[u8] = b"finished";

/// What a `.arche` that is already there holds for an initialisation.
///
/// A finished build ends with the bootstrap commit - the head ref that names what
/// it wrote - and the two snapshot tables published after it, and only then does
/// it take its lease down ([`Initialisation::fill`]). That order is what makes the
/// lease the evidence a kill cannot fake: a directory that still carries its lease
/// and does not hold all three is an initialisation that never finished, whichever
/// of the three it was writing when the process ended. It is also why a kill
/// between the commit and the tables - head ref and objects written, `index` and
/// `worktree` still missing - does not have to be confused with a repository: a
/// build that got that far had not taken its lease down yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Occupancy {
    /// The repository a finished initialisation left: head ref, `index` and
    /// `worktree`, nothing a killed build leaves behind. Filling it again would take
    /// its history with it, whether or not a lease file outlived the build that
    /// failed to remove it.
    Repository,
    /// The leftover of an initialisation that never finished. Its lease is the
    /// marker; a directory with nothing in it at all - a kill between `create_dir`
    /// and the lease - has no history to lose and is filled the same way.
    Unfinished,
    /// A repository that lost part of what a finished build publishes - a head ref
    /// or a snapshot table - after that build took its lease down. Nothing says it
    /// is a claim, so no initialisation may fill it: what is gone is not the
    /// leftover of a build but damage to a repository.
    Damaged,
}

pub(crate) fn occupancy(dir: &Path) -> Occupancy {
    let head = head_ref(dir);
    let index = dir.join("index").is_file();
    let worktree = dir.join("worktree").is_file();
    if head && index && worktree {
        return Occupancy::Repository;
    }
    if dir.join(INITIALISATION_LEASE).is_file() {
        // The build takes its lease down after the tables, so a lease that is
        // still here is a build that never got that far.
        return Occupancy::Unfinished;
    }
    if head || index || worktree {
        Occupancy::Damaged
    } else {
        // Nothing at all, and no lease to say why: nothing to lose either, so a
        // rerun may fill it.
        Occupancy::Unfinished
    }
}

/// Whether `dir` names a branch head, the first thing a finished build publishes.
fn head_ref(dir: &Path) -> bool {
    let Ok(text) = fs::read_to_string(dir.join("HEAD")) else {
        return false;
    };
    let Some(branch) = text.trim().strip_prefix("ref: refs/heads/") else {
        return false;
    };
    dir.join("refs/heads").join(branch).is_file()
}

/// Whether an `.arche` that is already there is a claim an initialisation may fill.
pub(crate) fn is_claim(dir: &Path) -> bool {
    dir.is_dir() && occupancy(dir) == Occupancy::Unfinished
}

/// Whether `root` holds the `.arche` an initialisation claimed and never filled.
///
/// This is what a killed `arche init` or `arche clone` leaves behind (see
/// [`Initialisation`]), and it is the one directory [`Repository::open`] refuses for what
/// it is rather than for what is missing from it. A caller that offers a repository to
/// someone else - a serve root listing the repositories it holds - asks this before it
/// names one, so that what it offers is what a request for it can open: the same
/// directory is filled by the next initialisation there and is a repository from then on.
pub fn is_unfinished_initialisation(root: &Path) -> bool {
    is_claim(&root.join(ARCHE_DIR))
}

/// The `.arche` directory an initialisation made, while that initialisation may
/// still fail.
///
/// A repository directory is published whole or not at all: every error a failed
/// `arche init` / `arche clone` returns asks the caller to run the command again,
/// and a rerun only works in a directory that holds no repository. `init` answers
/// `already exists` about one, and a half-built `.arche` still opens as a repository
/// ([`Repository::open`] fills in what is missing), so nothing tells the leftover of
/// a failed initialisation apart from a finished one - the directory can only be
/// cleaned by hand.
///
/// The claim is the atomic `create_dir` that makes the directory together with the
/// lease taken inside it ([`INITIALISATION_LEASE`]), so the initialisation that
/// removes it is the one that made it: a second initialiser - another clone, an
/// `arche init`, a retry started next to a hand-run clone - finds the lease held
/// and is answered `Ok(None)` and removes nothing. And the guard owns the whole
/// build: every step after the claim happens inside [`Self::fill`], so a step that
/// fails returns the error and drops the guard, and only a finished build gives it
/// up.
///
/// The lease is also what makes a claim its process never came back for
/// recognisable: it is an operating-system lock, so the kernel releases it when the
/// process ends, however it ends. A `.arche` whose lease is free and which is not
/// a finished repository ([`occupancy`]) is therefore a claim that was never filled.
/// That is what an initialisation killed (`SIGKILL`, an out-of-memory kill, a
/// stopped container) at any point of [`Self::fill`] leaves, the window between its
/// bootstrap commit and the two tables included, and [`Self::claim`] fills it again:
/// the rerun the caller is asked for. [`Repository::open`] reports the same
/// directory as an unfinished initialisation instead of failing on a head that was
/// never written.
pub(crate) struct Initialisation {
    /// The `.arche` directory this initialisation claimed.
    dir: PathBuf,
    /// The lease, held until the build finishes and released by the kernel if the
    /// process ends first.
    lease: Option<Lease>,
    /// Whether the build gave the directory up as a repository.
    finished: bool,
}

impl Initialisation {
    /// Claim `root/.arche`, unless a repository or another initialisation is there.
    ///
    /// A directory that is already there is taken over only as the one thing that
    /// is nobody's: a claim whose lease is free - the process that held it is gone -
    /// and which never became a repository ([`occupancy`]), which is what a killed
    /// initialisation leaves. A repository is answered `Ok(None)` and not touched,
    /// and so is a claim another initialisation is still holding.
    ///
    /// The directory is looked at before anything is written in it, so a repository
    /// this initialisation is not going to fill answers `already exists` even when it
    /// cannot be written - a read-only checkout, a shared mirror - instead of failing
    /// to open a lease next to a store nobody was going to change. The look is
    /// repeated once the lease is held, because the initialisation that was filling
    /// the directory may have finished in between.
    pub(crate) fn claim(root: &Path) -> Result<Option<Self>> {
        let dir = root.join(ARCHE_DIR);
        let lease_path = dir.join(INITIALISATION_LEASE);
        let made = match fs::create_dir(&dir) {
            Ok(()) => true,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => false,
            Err(error) => return Err(error).with_context(|| format!("create {}", dir.display())),
        };
        if !made && !is_claim(&dir) {
            // Either a repository this claim may not fill, or something that is not
            // a directory at all.
            return Ok(None);
        }
        // Published the one way a lease name is ([`Lease::take`]): built and locked
        // under `dir/tmp` and renamed onto the name, so a second initialisation is never
        // told the claim is free while this one is between making the file and locking
        // it - it would fill a directory this claim is already filling.
        let lease = match Lease::take(&lease_path, &dir.join("tmp")) {
            Ok(Some(lease)) => lease,
            // Another initialisation holds the claim right now.
            Ok(None) => return Ok(None),
            Err(error) => {
                // A claim that cannot take its lease cannot fill the directory
                // either, and what it made is exactly what a rerun would be blocked
                // by.
                if made {
                    let _ = fs::remove_dir_all(&dir);
                }
                return Err(error);
            }
        };
        if !made && !is_claim(&dir) {
            // The owner gave the directory up as a repository while this claim was
            // waiting for the lease. Dropping the lease takes the name this attempt
            // published down; the build that finished took its own lease down, so that
            // name is this attempt's and does not belong in a repository it never made.
            return Ok(None);
        }
        Ok(Some(Self {
            dir,
            lease: Some(lease),
            finished: false,
        }))
    }

    pub(crate) fn dir(&self) -> &Path {
        &self.dir
    }

    /// Build the repository in the claimed directory.
    ///
    /// Anything this returns as an error takes the claim back with it; the
    /// repository it returns keeps the directory, because a finished build gives the
    /// guard up - and with it the lease that marked the directory as a claim.
    pub(crate) fn fill(mut self, root: &Path, source_url: Option<&str>) -> Result<Repository> {
        let dir = self.dir().to_path_buf();
        // A directory this build took over may still carry the lease of a clone that was
        // killed before it finished - a kill between the clone's claim and its `bootstrap`
        // leaves both leases, and only `init.lock` says the build never ended. What is
        // built here is a repository of this build's making, so the clone's marker stops
        // speaking for the directory ([`forget_clone_leftover`]); a clone that is filling
        // the directory right now (this very build, under
        // [`Repository::clone_claiming`]) holds that lease and is left alone.
        let _ = forget_clone_leftover(&dir);
        for child in ["objects", "symbols", "commits", "refs/heads", "tmp"] {
            fs::create_dir_all(dir.join(child))
                .with_context(|| format!("create {}", dir.join(child).display()))?;
        }
        let repo = Repository::create(&dir, root, source_url)?;
        repo.bootstrap()?;
        // The build is finished, and the directory is a repository from here on: the
        // bootstrap commit and both tables are published, which is what
        // [`occupancy`] reads as a repository even if removing the lease below fails.
        // The lease is taken down only after that, so a kill anywhere earlier leaves
        // a directory that carries it and stays a claim. Giving the lease up is giving
        // its name up while the lock is still held, so no reader is handed a name whose
        // holder has just gone.
        self.finished = true;
        self.lease = None;
        Ok(repo)
    }
}

impl Drop for Initialisation {
    fn drop(&mut self) {
        // The error the caller reads is the one that made this initialisation fail:
        // a directory that cannot be removed leaves what a failed initialisation left
        // before this guard existed. The lease outlives the removal, so no other
        // initialisation takes over the directory while it is being taken back. A
        // claim the process is killed under never reaches this point at all: the
        // kernel releases the lease, and `claim` fills the directory again.
        if !self.finished {
            let _ = fs::remove_dir_all(&self.dir);
        }
        // The lease is given up last, once the directory it protects is gone.
        self.lease = None;
    }
}

/// The lease a clone holds on the `.arche` it fills, until the clone ends.
///
/// A clone builds its repository with [`Initialisation`] and then keeps working in it:
/// the transfer, the branches it completes and the refs it points come after the build
/// published the head ref, the index and the worktree, and they are the longest and
/// most killable part of a clone. What a kill there leaves is a directory
/// [`occupancy`] reads as a repository with no `init.lock`, which is exactly what a
/// finished clone looks like - and a rerun that read it as one would answer
/// `already exists` about a clone that never finished, leaving a directory that has no
/// remote-tracking refs for the branches the remote has.
///
/// This lease is the clone's own evidence, held from before its build publishes
/// anything until the clone ends:
///
/// * a clone that is still running holds it, so a rerun running next to it is answered
///   `already exists` and removes nothing;
/// * a clone that was killed leaves it free - an operating-system lock is released by
///   the kernel however the process ends - and [`clone_leftover`] is that answer;
/// * a clone that finished takes it down, and a removal that fails leaves a lease that
///   still says the clone finished ([`CLONE_FINISHED`]);
/// * a directory that is used after a kill - opened by any command, filled by an
///   `arche init` - loses the marker instead ([`forget_clone_leftover`]), because the lease
///   answers for a clone and not for the repository that outlived it.
///
/// Both answers are about the clone, not about the repository: the repository a clone
/// published is complete enough to open in every one of them, which is why the
/// directory cannot say this on its own.
pub struct CloneLease {
    /// The lease file inside the `.arche` this clone is filling.
    path: PathBuf,
    /// The lease itself, held until the clone finishes.
    lease: Option<FileLock>,
}

impl CloneLease {
    /// Take the clone's lease in `dir`, unless a clone is still holding it.
    ///
    /// Only a clone that claimed `dir` first calls this: the name is published the one
    /// way a lease name is published ([`take_lock_file`]), from a temporary file under
    /// `dir/tmp` that is locked before it is renamed onto the name. A file created here
    /// and locked afterwards would be a name nobody holds for the length of that window,
    /// which is exactly what [`clone_leftover`] reads as a clone that was killed - and its
    /// caller removes the directory on that answer.
    ///
    /// The name it publishes is a fresh one, so a clone that takes over the name left by a
    /// clone whose removal of the file failed starts from a marker that does not say it
    /// finished ([`CLONE_FINISHED`]).
    pub(crate) fn take(dir: &Path) -> Result<Option<Self>> {
        let path = dir.join(CLONE_LEASE);
        let Some(lease) = take_lock_file(&path, &dir.join("tmp"))? else {
            return Ok(None);
        };
        Ok(Some(Self {
            path,
            lease: Some(lease),
        }))
    }

    /// End the clone: the repository it published is the one that stays.
    ///
    /// Taking the name down is the finish: a marker that is not there says nothing about a
    /// clone, and that is what a rerun has to find. Only a removal that fails leaves the
    /// file behind, so only then does its content have to say [`CLONE_FINISHED`] - a
    /// directory that refuses the removal of a file still lets the file itself be written,
    /// so the fallback is the case that survives. Where both are refused the directory is
    /// one whose contents a rerun cannot remove either, and it answers with that error
    /// instead of taking the repository back.
    pub fn finish(mut self) {
        if fs::remove_file(&self.path).is_err() {
            let _ = fs::write(&self.path, CLONE_FINISHED);
        }
        self.lease = None;
    }
}

/// Take down a clone's marker that no clone holds any more, when `dir` is being adopted.
///
/// [`clone_leftover`] reads a free lease that does not say [`CLONE_FINISHED`] as "the
/// clone that made this directory was killed and the directory is still its work". That is
/// an answer about a clone, so it stops being true as soon as the directory is something
/// else's: a build that fills it ([`Initialisation::fill`]), or any command that opens the
/// repository in it ([`Repository::open`] - `arche fetch`, `arche pull`,
/// `arche commit push`, `arche status`, `gc`). Nothing else takes the marker down, so
/// without this the marker of one killed clone outlives every later use of the directory,
/// and the next `arche clone` pointed at it takes the whole repository back as that
/// leftover: local branches, unpushed commits, index and worktree, silently. The CLI's
/// target directory defaults to `.`, so that `arche clone` is one command away.
///
/// The lock is what makes this safe: a clone that is still running holds its lease, so a
/// marker that can be locked here has no clone left and is removed; another clone's marker
/// is never touched. Best effort, like the sweep on open: a repository mounted or checked
/// out read-only can be opened, and its being unreadable is not the price of a marker that
/// could not be taken down.
///
/// The answer is whether this call took a marker down - the one fact a caller that has to say
/// what it asked about cannot read anywhere else: whether a marker was there is a question for
/// before the call, whether a call took one away for after it, and the two are what the race of
/// `repo::tests` needs to tell "a running clone's marker was left alone" from "there was no
/// marker to ask about".
pub(crate) fn forget_clone_leftover(dir: &Path) -> bool {
    let path = dir.join(CLONE_LEASE);
    if !path.is_file() {
        // Nothing to take down, and nothing written to find that out.
        return false;
    }
    // Taken and given up the way a clone takes and gives it up: the name is only ever
    // there with its lock on it ([`take_lock_file`]), so a clone that has just published
    // it is never read as a marker nobody holds, and `finish` leaves the marker saying
    // [`CLONE_FINISHED`] if it cannot be removed.
    let Ok(Some(lease)) = CloneLease::take(dir) else {
        // A clone is running right now, or the file cannot be looked at.
        return false;
    };
    lease.finish();
    true
}

/// The lease a killed clone left in `dir`, when `dir` holds that leftover.
///
/// `Ok(None)` is every other answer there is: no `.arche`, a directory nobody is
/// cloning (no lease to take, and nothing written to find that out), a lease a clone is
/// still holding, and the lease of a clone that finished - which is a clone, not
/// something a rerun may take back.
///
/// The answer is about a clone, so it only holds while the marker does: a directory that
/// was adopted after the kill - an `arche init` that filled it, a command that opened it
/// ([`forget_clone_leftover`]) - no longer carries one, and a rerun then answers
/// `already exists` about it as it does about any repository. Taking the directory back
/// on the strength of a marker that outlived its clone would delete a repository somebody
/// has been working in.
///
/// The lease returned here is the caller's claim on the directory: it is free, so the
/// clone that left it is gone, and the rerun is the one asked for. Holding it keeps the
/// next clone out while the directory is taken back.
pub(crate) fn clone_leftover(dir: &Path) -> Result<Option<CloneLease>> {
    let path = dir.join(CLONE_LEASE);
    if !dir.is_dir() || !path.is_file() {
        return Ok(None);
    }
    // Read before the lease is taken: taking it over makes the file the marker of the clone
    // taking it, and a marker that names a finished clone is left exactly as it is - the
    // second look at this directory has to get the same answer.
    if says_finished(&path) {
        return Ok(None);
    }
    let Some(lease) = CloneLease::take(dir)? else {
        // The clone that took this lease is running right now.
        return Ok(None);
    };
    Ok(Some(lease))
}

/// Whether the marker at `path` names a clone that finished.
fn says_finished(path: &Path) -> bool {
    fs::read(path).is_ok_and(|content| content == CLONE_FINISHED)
}
