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
use crate::util::{FileLock, try_lock_file};

/// Name of the lease an initialisation holds on the `.arche` directory it claimed.
///
/// Its presence marks the directory as a claim rather than a repository; the lock
/// on it says whether the claim still has an owner. See [`Initialisation`].
pub(crate) const INITIALISATION_LEASE: &str = "init.lock";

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
    lease: Option<FileLock>,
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
        let leased = lease_path.is_file();
        let lease = match try_lock_file(&lease_path) {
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
            // waiting for the lease.
            drop(lease);
            if !leased {
                // The lease file is this attempt's; it does not belong in a
                // repository this claim never made.
                let _ = fs::remove_file(&lease_path);
            }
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
        // a directory that carries it and stays a claim.
        self.finished = true;
        let _ = fs::remove_file(dir.join(INITIALISATION_LEASE));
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
