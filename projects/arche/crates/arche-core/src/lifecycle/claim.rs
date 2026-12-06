use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use super::clone::forget_clone_leftover;
use super::removal::{sweep_taken_back, take_the_directory_away};
use crate::object::repo::{ARCHE_DIR, Repository};
use crate::util::{Lease, Take, UseOfADirectory};

/// Name of the lease an initialisation holds on the `.arche` directory it claimed.
///
/// Its presence marks the directory as a claim rather than a repository; the lock
/// on it says whether the claim still has an owner. See [`Initialisation`].
pub(crate) const INITIALISATION_LEASE: &str = "init.lock";

/// Every name a `.arche` holds at its top level, as this tool writes them.
///
/// A claim may only fill a directory whose names are all of these: a directory of some
/// other tool's files - a shared directory, a restored backup, an old layout - is not the
/// leftover of a build, and filling it in place would rename over what it holds and collect
/// what it does not name. The list is what the claim, a clone's takeover and the build
/// itself publish: the working area a lease is built in (`tmp`), the two leases
/// ([`INITIALISATION_LEASE`], [`super::clone::CLONE_LEASE`]), and the repository the build
/// writes. A kill can leave any prefix of these, so all of them are a claim's shape.
const CLAIM_LAYOUT: &[&str] = &[
    "objects",
    "symbols",
    "commits",
    "refs",
    "packs",
    "tmp",
    "leases",
    "legacy",
    "comments",
    "config",
    "HEAD",
    "index",
    "worktree",
    "records.version",
    "refs.transaction",
    "refs.lock",
    "remotes.lock",
    "worktree.lock",
    "sweep.lock",
    "maintenance.lock",
    "leases.lock",
    "init.lock",
    "clone.lock",
];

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
    /// or a snapshot table - after that build took its lease down, or a directory that
    /// holds names which are not this tool's. Nothing says it is a claim, so no
    /// initialisation may fill it: what is there is not the leftover of a build, and
    /// in place a build would overwrite what it found and collect what it did not
    /// write.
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
    if head || index || worktree || !holds_only_layout_names(dir) {
        // Either a repository that lost part of itself, or a directory whose names are
        // not this tool's: neither is a claim, so no build may write in it.
        Occupancy::Damaged
    } else {
        // Nothing at all, and no lease to say why - a kill between `create_dir` and
        // the lease: nothing to lose either, so a rerun may fill it. Only a directory
        // that holds nothing at all is that, so a run of some other tool's files is not
        // filled in place.
        Occupancy::Unfinished
    }
}

/// Whether every name `dir` holds is one this tool writes ([`CLAIM_LAYOUT`]).
///
/// The three names a finished build publishes are not the whole of what a claim looks
/// like: a kill between `create_dir` and the lease leaves nothing at all, and one after a
/// clone's takeover leaves the marker and whatever the build had written so far. What no
/// kill leaves is a name that is not this tool's, so a directory holding one is not a claim
/// and no build fills it.
fn holds_only_layout_names(dir: &Path) -> bool {
    match fs::read_dir(dir) {
        Ok(entries) => entries.filter_map(Result::ok).all(|entry| {
            let name = entry.file_name();
            CLAIM_LAYOUT
                .iter()
                .any(|layout| name.to_string_lossy() == *layout)
        }),
        // A directory that cannot be listed is one nothing may be written into either.
        Err(_) => false,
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
    // The name itself has to be a directory: `Path::is_dir` follows a symbolic link, so a
    // `.arche` that names one would make this claim fill - and `gc` collect - whatever it
    // names, outside the root this initialisation was pointed at.
    let Ok(metadata) = fs::symlink_metadata(dir) else {
        return false;
    };
    metadata.is_dir() && occupancy(dir) == Occupancy::Unfinished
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
/// and is answered [`ClaimOfADirectory::HeldByAnotherInitialisation`] and removes nothing. And the
/// guard owns the whole build: every step after the claim happens inside [`Self::fill`],
/// so a step that fails returns the error and drops the guard, and only a finished build
/// gives it up.
///
/// The lease is what makes the claim its owner's, and the one the directory's own use
/// ([`UseOfADirectory`]) does not have to say: the use refuses a removal while a build fills the
/// directory, and the lease says which initialisation fills it. The name is not what covers the end
/// of the directory, though - it lives inside the tree that is being taken away, and a removal moves
/// that tree in one step before it empties it ([`take_the_directory_away`]), so the name goes with
/// the directory rather than ahead of it.
///
/// The name is also what a failed build leaves whole when its removal does not happen: a removal it
/// was refused is a directory that stays, and a directory whose name it took away would be damage no
/// rerun may fill (`already exists`) instead of the claim the error it returns asks the caller to
/// fill by running the command again ([`Self::take_back`]).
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
    /// The use of the directory, shared, held for as long as the build fills it: a build is one of
    /// the users of the directory it fills, and the removal that empties one is the same use alone
    /// ([`super::clone::CloneLeftover::take_back`],
    /// [`super::removal::take_back_a_build_nobody_is_using`], [`Self::take_back`]) -
    /// so what a removal holds a command out of is what it holds a build out of as well. Taken
    /// before any name of the directory is published ([`Self::claim`]).
    ///
    /// Given back before the removal [`Self::take_back`] may run, and taken again alone for it: the
    /// same inode cannot be held both ways at once.
    use_of_the_directory: Option<UseOfADirectory>,
    /// The lease, held until the build finishes and released by the kernel if the
    /// process ends first.
    lease: Option<Lease>,
    /// Whether the build gave the directory up as a repository.
    finished: bool,
}

/// What asking [`Initialisation::claim`] of a root answered.
///
/// The three answers that are not a claim are said apart by the take that gave them, not by the
/// caller reading the claim's name again afterwards: that read is a second observation, the one
/// the take was refused by happened under `tmp/leases.lock`, and the two can disagree - a claim
/// refused by a holder and read back as a name that cannot be asked about sends the reader of
/// the failure at the directory, and the other way round blames a competitor for a name that was
/// never read. See [`crate::util::Take`].
pub(crate) enum ClaimOfADirectory {
    /// The `.arche` directory is this initialisation's, held until its build finishes
    /// ([`Initialisation`]).
    Taken(Initialisation),
    /// A repository, or something that is not a directory: not a claim, and nothing this
    /// caller may fill.
    NotAClaim,
    /// Another holder of the directory has it right now: an initialisation filling the claim, or the
    /// removal that takes a clone's leftover back ([`super::clone::CloneLeftover`]), which holds the same claim and
    /// the directory's use alone. The answer a second initialisation is given while the directory is
    /// somebody's, and the one answer a caller waiting for the directory retries.
    HeldByAnotherInitialisation,
    /// The claim's name could not be asked about, so whether it has a holder cannot be told.
    /// Not a competitor, and not a directory this caller may fill.
    CouldNotAsk,
}

impl Initialisation {
    /// Claim `root/.arche`, unless a repository or another initialisation is there.
    ///
    /// A directory that is already there is taken over only as the one thing that
    /// is nobody's: a claim whose lease is free - the process that held it is gone -
    /// and which never became a repository ([`occupancy`]), which is what a killed
    /// initialisation leaves. A repository is answered [`ClaimOfADirectory::NotAClaim`] and not touched,
    /// and so is a claim another initialisation is still holding
    /// ([`ClaimOfADirectory::HeldByAnotherInitialisation`]).
    ///
    /// The directory is looked at before anything is written in it, so a repository
    /// this initialisation is not going to fill answers `already exists` even when it
    /// cannot be written - a read-only checkout, a shared mirror - instead of failing
    /// to open a lease next to a store nobody was going to change. The look is
    /// repeated once the lease is held, because the initialisation that was filling
    /// the directory may have finished in between.
    ///
    /// This lease is also what a clone takes a directory back with, when the directory is what a
    /// killed clone left ([`super::clone::clone_leftover`]): whoever holds the name is the one filling the
    /// directory, so an initialisation and a clone's takeover of one `.arche` are one step - each
    /// is answered [`ClaimOfADirectory::HeldByAnotherInitialisation`] (and `already exists`) about a
    /// directory the other one is filling or emptying.
    ///
    /// The name is asked and published under the directory's use ([`UseOfADirectory`]), taken
    /// shared before either: a removal moves the directory away in one step
    /// ([`take_the_directory_away`]), so a name published while that happens would go with a tree
    /// nobody may fill, and a claim of a directory a removal holds alone is refused instead.
    ///
    /// What a removal that was killed left beside the `.arche` is collected here, before this claim
    /// looks at the directory ([`sweep_taken_back`]): a rerun is exactly the step that follows one.
    pub(crate) fn claim(root: &Path) -> Result<ClaimOfADirectory> {
        let dir = root.join(ARCHE_DIR);
        let lease_path = dir.join(INITIALISATION_LEASE);
        sweep_taken_back(root);
        let made = match fs::create_dir(&dir) {
            Ok(()) => true,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => false,
            Err(error) => return Err(error).with_context(|| format!("create {}", dir.display())),
        };
        if !made && !is_claim(&dir) {
            // Either a repository this claim may not fill, or something that is not
            // a directory at all.
            return Ok(ClaimOfADirectory::NotAClaim);
        }
        // The directory's use, shared, before any name of it is written: the removal that empties a
        // `.arche` holds this alone for the whole of itself ([`super::clone::CloneLeftover::take_back`],
        // [`super::removal::take_back_a_build_nobody_is_using`], [`Self::drop`]), and it moves the whole tree away -
        // this claim and everything it published included - so "the name is free" is not an answer a
        // removal leaves behind, while the directory this take is refused by is.
        let Some(use_of_the_directory) =
            UseOfADirectory::take(&dir).with_context(|| format!("use {}", dir.display()))?
        else {
            // A removal holds the directory right now, or took it away while this claim was
            // looking at it: either way the `.arche` this call found is not one it may fill, and
            // the answer is the one a second initialisation about a directory somebody else has.
            return Ok(ClaimOfADirectory::HeldByAnotherInitialisation);
        };
        // Published the one way a lease name is ([`Lease::take`]): built and locked
        // under `dir/tmp` and renamed onto the name, so a second initialisation is never
        // told the claim is free while this one is between making the file and locking
        // it - it would fill a directory this claim is already filling.
        let lease = match Lease::take_said_apart(&lease_path, &dir.join("tmp")) {
            Ok(Take::Taken(lease)) => lease,
            // Another initialisation holds the claim right now: the answer this one is refused
            // with, and the one a caller waiting for the directory retries.
            Ok(Take::HeldByAnotherHolder) => {
                return Ok(ClaimOfADirectory::HeldByAnotherInitialisation);
            }
            // A name that could not be asked about is no holder: a caller that retried it would
            // wait for a competitor that was never there.
            Ok(Take::CouldNotAsk) => return Ok(ClaimOfADirectory::CouldNotAsk),
            Err(error) => {
                // A claim that cannot take its lease cannot fill the directory
                // either, and what it made is exactly what a rerun would be blocked
                // by. The removal is the directory's use alone, like every removal of a `.arche`:
                // the shared use this claim holds is given back for it, and a competitor that took
                // it in between is one this call may not delete the directory from - what it leaves
                // is the leftover a rerun fills.
                drop(use_of_the_directory);
                if made && let Ok(Some(_removal)) = UseOfADirectory::take_alone(&dir) {
                    // Taken away the one way a `.arche` is destroyed
                    // ([`take_the_directory_away`]): marked, moved to a name of its own and
                    // emptied there, so a kill in the middle of this leaves a tree a
                    // [`sweep_taken_back`] collects instead of a half-emptied directory the
                    // next `occupancy` would have to interpret.
                    let _ = take_the_directory_away(&dir);
                }
                return Err(error);
            }
        };
        if !made && !is_claim(&dir) {
            // The owner gave the directory up as a repository while this claim was
            // waiting for the lease. Dropping the lease takes the name this attempt
            // published down; the build that finished took its own lease down, so that
            // name is this attempt's and does not belong in a repository it never made.
            return Ok(ClaimOfADirectory::NotAClaim);
        }
        Ok(ClaimOfADirectory::Taken(Self {
            dir,
            use_of_the_directory: Some(use_of_the_directory),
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
        forget_clone_leftover(&dir);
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
        // The directory is a repository now, and this build stops being one of its users: what is
        // left in it ([`Repository`]) is opened by commands, each with a shared use of its own.
        self.use_of_the_directory = None;
        Ok(repo)
    }

    /// Give the directory back: what a build that did not finish does with the `.arche` it claimed,
    /// and what [`Self::drop`] does with one.
    ///
    /// The removal is the directory's use alone ([`UseOfADirectory`]), like every removal of a
    /// `.arche`: the shared use this build holds is given back for it first, and while it is held
    /// alone nothing of the directory publishes a name - an initialisation's claim is published
    /// under that same use ([`Self::claim`]), and the claim this value published is held until it is
    /// given back below. A command using the directory, a clone taking one back, or a second
    /// initialisation filling it is somebody this removal is refused for: nothing is removed, and
    /// what the failed build left stays.
    ///
    /// The removal itself is [`take_the_directory_away`]: the tree is moved away in one step and
    /// emptied under the name it was moved to, so a kill during the removal leaves a name for
    /// [`sweep_taken_back`] and never a `.arche` that lost a prefix of itself.
    ///
    /// The claim's name is then given back as its lock alone, never unlinked
    /// ([`Lease::give_back_the_lock_only`]), whichever way the removal went:
    ///
    /// * a removal that took the directory took the name with it, and what is at that path
    ///   afterwards is a claim a build that made the directory again published - unlinking it would
    ///   take it away from a holder that still holds it;
    /// * a removal that did not take the directory - refused above, or one the tree could not be
    ///   moved out of - leaves the name as the one thing that makes the leftover refillable:
    ///   [`occupancy`] reads a `.arche` carrying a free `init.lock` as an unfinished claim, while the
    ///   same directory without it is a repository that lost something, which no rerun may fill
    ///   (`already exists`). That is the state a killed build leaves, and the one the error this
    ///   build returns asks the caller about: run the command again.
    fn take_back(&mut self) {
        self.use_of_the_directory = None;
        // Held until this function returns, so the name is given back while the directory is still
        // this value's alone: `None` is a directory somebody else is using, and one nothing is
        // removed from.
        let removal = UseOfADirectory::take_alone(&self.dir).ok().flatten();
        if removal.is_some() {
            // Best effort: the error the caller reads is the one that made this build fail, and a
            // leftover this removal did not take is the claim that error asks the caller to fill.
            let _ = take_the_directory_away(&self.dir);
        }
        if let Some(lease) = self.lease.take() {
            lease.give_back_the_lock_only();
        }
    }
}

impl Drop for Initialisation {
    fn drop(&mut self) {
        // The error the caller reads is the one that made this initialisation fail, and what the
        // directory is left as is the leftover that error asks the caller to fill by running the
        // command again ([`Self::take_back`]). A claim the process is killed under never reaches this
        // point at all: the kernel releases the lease, and `claim` fills the directory again.
        if !self.finished {
            self.take_back();
        }
    }
}
