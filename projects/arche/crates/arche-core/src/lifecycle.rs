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
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::{Context, Result};

use crate::object::repo::{ARCHE_DIR, Repository};
use crate::util::{
    FileLock, Lease, LeaseState, Take, lock_lease_names, take_lock_file, try_lock_file_alone,
    try_lock_file_shared,
};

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

/// The prefix a removal gives the name of the whole `.arche` it empties.
///
/// A removal is two steps: the directory is renamed to a name of its own under this prefix, and that
/// name is then emptied ([`take_the_directory_away`]). What a kill in between leaves is such a name,
/// collected by [`sweep_taken_back`] - and never a `.arche` that lost part of itself. That
/// distinction is the whole of the rule: a `.arche` is a repository, a claim a rerun may fill, or
/// damage ([`occupancy`]), and only the middle one may be filled again - a tree emptied in place
/// passes through the third state for the length of the removal, so a removal killed in that window
/// leaves a directory whose contents are a prefix of the repository in readdir order, and no rerun
/// can tell what to do with it.
///
/// The name is a name in the directory the `.arche` itself is in, and not one in a directory of names
/// a removal makes for itself: the move then answers `NotFound` for exactly one reason - the tree it
/// moves is not there - because the directory it is moved into is the one that holds the `.arche`, and
/// that directory cannot be taken while the `.arche` is in it (`rmdir` of a directory holding anything
/// fails). A directory of names that a removal has to make first does not have that property: it holds
/// nothing between being made and being moved into, so a [`sweep_taken_back`] in another command
/// collects it in that window, and the move of a tree that is there answers the same `NotFound` a tree
/// that is gone answers - a removal that moved nothing would tell its caller the `.arche` was emptied,
/// and the leftover the rerun asks about again would be left whole but reported gone.
///
/// Being a name in somebody's workspace is also why the name is not the whole of what a
/// [`sweep_taken_back`] goes by: nothing in a workspace is reserved for this tool, so the name says
/// which name a removal used and the marker inside the tree says that a removal is what used it
/// ([`TAKEN_BACK_MARK`]).
const TAKEN_BACK_PREFIX: &str = ".arche-taken-back-";

/// The marker a removal writes into the tree it moves away, and what it writes there.
///
/// The name a removal gives a moved tree is a name in somebody's workspace - the directory that holds
/// the `.arche` - and a workspace holds whatever the commands in it put there: a person's directory, a
/// fixture in a checkout, a name another tool or another version of this one made. A name under a
/// prefix is therefore not by itself a tree a sweep may destroy, and the difference is written down
/// where it can be checked: the removal writes this file into the tree before it moves it, and
/// [`sweep_taken_back`] empties only a tree that carries it. A kill between writing it and moving the
/// tree leaves a `.arche` that is whole and carries one extra name, which a later removal marks again;
/// a kill after the move leaves a tree the next command collects.
const TAKEN_BACK_MARK: &str = ".arche-taken-away";

/// What a removal writes into a tree under [`TAKEN_BACK_MARK`]: nothing reads the words, they are what
/// a person who finds one of these trees is told about it.
const TAKEN_BACK_MARK_CONTENT: &[u8] =
    b"arche: this tree was moved away by a removal and is being emptied\n";

/// The name the removal in this process gives the `.arche` it moves away.
///
/// One name per removal, so two removals never meet on one: a removal that was killed leaves its
/// name for [`sweep_taken_back`], and the next removal must not be blocked by it.
fn a_name_of_its_own(root: &Path) -> PathBuf {
    static REMOVALS: AtomicUsize = AtomicUsize::new(0);
    let removal = REMOVALS.fetch_add(1, Ordering::Relaxed);
    root.join(format!(
        "{TAKEN_BACK_PREFIX}{}-{removal}",
        std::process::id()
    ))
}

/// Whether `name` is a name a removal gives a tree it moves away: the prefix and `<pid>-<n>`.
///
/// The first of the two things a [`sweep_taken_back`] asks about an entry, and what keeps a name such
/// as `.arche-taken-back-notes` from being looked at at all. It is not the whole answer - the marker
/// inside the tree is what says the tree is this tool's ([`TAKEN_BACK_MARK`]) - but it is what keeps a
/// sweep from reading into every directory in a workspace.
fn a_removal_gave_this_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix(TAKEN_BACK_PREFIX) else {
        return false;
    };
    let mut parts = rest.split('-');
    let (Some(pid), Some(removal), None) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    let is_a_count =
        |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    is_a_count(pid) && is_a_count(removal)
}

/// Whether the tree at `path` is one a removal moved away: it carries the marker a removal writes
/// there, with the content a removal writes ([`TAKEN_BACK_MARK`]).
fn a_removal_marked_this_tree(path: &Path) -> bool {
    matches!(
        fs::read(path.join(TAKEN_BACK_MARK)),
        Ok(content) if content == TAKEN_BACK_MARK_CONTENT
    )
}

/// A name under [`TAKEN_BACK_PREFIX`] this removal may move its tree onto.
///
/// A name this process is about to use may already be taken: by a tree a removal killed under a pid
/// this one took over - a tree this tool may empty, and the move below needs the name free - or by
/// something that is not a tree of this tool's at all, which is not this removal's to destroy, so the
/// next name is used instead of that one.
fn a_name_no_tree_is_standing_on(root: &Path) -> PathBuf {
    loop {
        let name = a_name_of_its_own(root);
        match fs::symlink_metadata(&name) {
            Err(_) => return name,
            Ok(metadata) if metadata.is_dir() && a_removal_marked_this_tree(&name) => {
                let _ = fs::remove_dir_all(&name);
                return name;
            }
            // Not a tree a removal marked: not one a removal may empty, whatever it is called.
            Ok(_) => continue,
        }
    }
}

/// Empty the `.arche` at `dir` in one step, or not at all.
///
/// The directory is marked as junk ([`TAKEN_BACK_MARK`]) and then renamed to a name of its own
/// ([`TAKEN_BACK_PREFIX`]), and only that name is emptied: the rename is one step, so `.arche` is
/// there whole or not at all, and a removal killed while it empties the moved tree leaves a marked
/// tree for [`sweep_taken_back`] instead of a `.arche` that lost a prefix of its contents. That state
/// is what this exists for - a `.arche` that kept its head ref but lost `init.lock` reads as
/// [`Occupancy::Damaged`], `claim` answers `already exists` about it, and the error a failed build
/// returns asks the caller to run the same command again.
///
/// A directory that cannot be marked or moved is a directory this removal did not take: the error says
/// so and nothing of the tree is removed, so what the caller finds is the left `.arche` with the names
/// it had, which is what says whether a rerun may fill it ([`Initialisation::take_back`],
/// [`CloneLeftover::take_back`]). The removal that moved the directory away and then failed to empty
/// the moved tree answers that error as well - the `.arche` is gone by then, and the name it was moved
/// to is what the next [`sweep_taken_back`] collects.
///
/// A move that answers `NotFound` is a tree that is not there any more, and that is the only thing it
/// can be: the name a tree is moved to is a name in the directory that holds the `.arche`, which is
/// there for as long as the `.arche` is (`TAKEN_BACK_PREFIX`). Nothing of such a tree was taken, which
/// is what the answer means - never the other way round, where a removal that moved nothing tells its
/// caller that the directory it left whole was emptied.
///
/// The caller holds the directory's use alone for the whole of this ([`UseOfADirectory`]): a command
/// working in it, or a build filling it, is one the rename would take the directory out from under.
fn take_the_directory_away(dir: &Path) -> Result<()> {
    // The tree is marked before it is moved: the marker is what tells a [`sweep_taken_back`] that this
    // tree is one a removal made, and a tree moved away without it would be a tree nothing ever
    // collects ([`TAKEN_BACK_MARK`]). What cannot be written into a tree is a tree this removal cannot
    // empty either - the same directory permission, and the same `NotFound` for a tree that is not
    // there - so both answers are this one: nothing of the tree was removed.
    match fs::write(dir.join(TAKEN_BACK_MARK), TAKEN_BACK_MARK_CONTENT) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(error).with_context(|| {
                format!("mark {} as a tree a removal is taking away", dir.display())
            });
        }
    }
    let root = dir.parent().unwrap_or_else(|| Path::new("."));
    let moved = a_name_no_tree_is_standing_on(root);
    match fs::rename(dir, &moved) {
        Ok(()) => {}
        // Nothing to take away: the tree is not there any more, and nothing of it was removed here
        // (see above for why this is the only thing `NotFound` can mean).
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            // The tree stays, and it is not junk: the marker this call wrote is taken back off, so a
            // tree a removal did not take is a tree it did not change either.
            let _ = fs::remove_file(dir.join(TAKEN_BACK_MARK));
            return Err(error)
                .with_context(|| format!("move {} to {}", dir.display(), moved.display()));
        }
    }
    match fs::remove_dir_all(&moved) {
        Ok(()) => Ok(()),
        // Nothing left to empty: a [`sweep_taken_back`] in another command of the same directory
        // collected the tree this removal had already moved away - the answer this removal wanted,
        // and not something to fail it over.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("remove {}", moved.display())),
    }
}

/// Collect the trees a removal that was killed left beside the `.arche` it was emptying.
///
/// What is collected here is a tree somebody already decided to destroy ([`take_the_directory_away`]),
/// so nothing in it is anybody's: no repository and no lease - a removal is taken with the use of the
/// directory alone, so no command and no build is in the tree it moved. Best effort, like every
/// collection of a leftover: what cannot be removed is left for the next pass, and a tree this call
/// cannot empty is not one a command opening a repository may fail over.
///
/// Only a tree a removal made and marked is emptied, and both halves of that are asked
/// ([`a_removal_gave_this_name`], [`TAKEN_BACK_MARK`]): the root this runs on is somebody's workspace,
/// where a name says nothing about who made the tree that carries it - a directory a person, a script,
/// a fixture or another tool made under a name of this shape is theirs, and a sweep that went by the
/// name alone would destroy it without a word. An entry that is not a directory (a symbolic link
/// included) is not a tree a removal moved, and one that carries no marker of this tool's is not a
/// tree a removal decided to destroy.
///
/// Called where a `.arche` is claimed ([`Initialisation::claim`]) and where a repository is opened
/// ([`Repository::open`], before the `.arche` is looked at - a removal that was killed leaves no
/// `.arche` at all, so an entry that refused a root with no `.arche` first would never reach this),
/// which are the two steps a rerun of the command that was killed takes: what a removal killed half
/// way left stops outliving the next command in the same directory.
pub(crate) fn sweep_taken_back(root: &Path) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !a_removal_gave_this_name(name) {
            continue;
        }
        // The entry itself, not what it points at: a symbolic link under a name of this shape is not a
        // tree a removal moved, and emptying it would empty whatever it names.
        if !entry.file_type().is_ok_and(|file_type| file_type.is_dir()) {
            continue;
        }
        if !a_removal_marked_this_tree(&entry.path()) {
            continue;
        }
        let _ = fs::remove_dir_all(entry.path());
    }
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
    /// ([`CloneLeftover::take_back`], [`take_back_a_build_nobody_is_using`], [`Self::take_back`]) -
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
    /// removal that takes a clone's leftover back ([`CloneLeftover`]), which holds the same claim and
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
    /// killed clone left ([`clone_leftover`]): whoever holds the name is the one filling the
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
        // `.arche` holds this alone for the whole of itself ([`CloneLeftover::take_back`],
        // [`take_back_a_build_nobody_is_using`], [`Self::drop`]), and it moves the whole tree away -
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
    ///
    /// The answer is the take's own, with the two that are not a lease said apart ([`Take`]): a
    /// marker another clone holds is the clone this take waits for, while one that could not be
    /// asked about - the directory, the file or its lock refused - is no competitor, and a
    /// caller that retried it would wait for a clone that was never there.
    pub(crate) fn take(dir: &Path) -> Result<Take<Self>> {
        let path = dir.join(CLONE_LEASE);
        Ok(take_lock_file(&path, &dir.join("tmp"))?.map(|lease| Self {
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
    ///
    /// Only the clone that published the name, and [`forget_clone_leftover`] with a marker it has
    /// just taken over, call this: a clone keeps its marker for as long as it runs - no take
    /// overrules a held name - so the path is the name this holder published.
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
/// could not be taken down. What a caller wants to know about the call - whether a marker was
/// there before it, and whether one is there after - is two reads of the directory, which is
/// where it belongs: a marker this call takes down is the leftover of a clone that is gone,
/// and the call is about the directory, not about what a test has to say about one.
pub(crate) fn forget_clone_leftover(dir: &Path) {
    let path = dir.join(CLONE_LEASE);
    if !path.is_file() {
        // Nothing to take down, and nothing written to find that out.
        return;
    }
    // Taken and given up the way a clone takes and gives it up: the name is only ever
    // there with its lock on it ([`take_lock_file`]), so a clone that has just published
    // it is never read as a marker nobody holds, and `finish` leaves the marker saying
    // [`CLONE_FINISHED`] if it cannot be removed.
    let Ok(Take::Taken(lease)) = CloneLease::take(dir) else {
        // A clone is running right now, or the file cannot be looked at.
        return;
    };
    lease.finish();
}

/// The use a command holds on a `.arche` directory while it works in it.
///
/// A command that opens a repository works in its `.arche` for as long as it runs, and neither of
/// the two leases says so: the claim is an initialisation's and the marker is a clone's, so the
/// repository a command is reading and writing is, in the evidence a rerun takes a directory back
/// on ([`clone_leftover`]), a directory nobody has - and the removal that evidence is for deleted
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
/// Held shared by [`Repository::open`] for as long as the value that opened it lives, by
/// [`Initialisation::claim`] for as long as its build fills the directory, and alone for the length
/// of a removal ([`CloneLeftover::take_back`], [`take_back_a_build_nobody_is_using`],
/// [`Initialisation`]'s `Drop`).
///
/// A removal is the one user whose whole subject is the directory's own end, and it is the use that
/// covers the whole of it: the removal moves the tree away in one step and empties it under the name
/// it was moved to ([`take_the_directory_away`]), so a command or a build that was inside would be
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

/// The hold a directory a killed clone left is taken back under.
///
/// The marker alone is not a claim on a directory: it says a clone was there, and it is free from
/// the moment the clone's build ended, while a directory is filled by taking `init.lock`
/// ([`Initialisation::claim`]), which never looks at the marker. A caller that removed the
/// directory on the marker alone therefore deleted the `.arche` an initialisation was filling - it
/// went on writing into a directory that was being emptied, and both sides reported success - and
/// the hold that would have kept it out is this value's.
///
/// The marker is not one of them. [`clone_leftover`] reads it under the names of the directory
/// instead of taking it ([`lock_lease_names`]), and what it hands over is held to the removal by
/// these two: a clone takes its marker only after it holds the claim, and an initialisation fills a
/// directory only under the claim, so both are refused by `claim` whatever the marker says - and a
/// command that opened the repository is refused the use.
///
/// The claim's name is not what covers the whole of the removal, and that is the other half of this
/// hold: the name is *inside* the directory being emptied, so it goes when the tree is moved away.
/// What covers the removal is the directory's own inode, held alone from before the removal starts
/// until the tree it moved has been emptied, and taken shared by every claim before it publishes a
/// name ([`UseOfADirectory`]).
pub(crate) struct CloneLeftover {
    /// The claim's lease on the directory, held while the leftover's caller takes the directory
    /// back: it is the name an initialisation takes a directory with, so a directory this value
    /// holds is nobody else's ([`Initialisation::claim`]).
    claim: Lease,
    /// The use of the directory, taken alone: a command that opened the repository in it is working
    /// in it right now, and it is emptied under nobody ([`UseOfADirectory`]).
    use_of_the_directory: UseOfADirectory,
}

impl CloneLeftover {
    /// Take the directory back: the removal a caller asks [`clone_leftover`] for, with both held for
    /// as long as it takes.
    ///
    /// Nothing is given back before the removal has returned, so the directory is nobody's for the
    /// whole of it: an initialisation or a clone that starts there while it runs is refused the
    /// directory's use ([`UseOfADirectory`]) - and, for as long as the claim's name is still there to
    /// be asked about, by that name as well ([`Take`]) - instead of filling, or emptying, a directory
    /// somebody is taking back, and a command that opens the repository is refused the use of a
    /// directory that is going away.
    ///
    /// The removal is [`take_the_directory_away`]: the tree is moved away in one step and emptied
    /// under the name it was moved to, so a kill during it leaves a name [`sweep_taken_back`]
    /// collects, and never a `.arche` that lost a prefix of itself.
    ///
    /// A removal that could not move the tree out of the way leaves the directory and the claim's
    /// name in it, free, and hands the error back: what it left is the leftover the rerun after it
    /// asks about again ([`Lease::give_back_the_lock_only`]).
    pub(crate) fn take_back(self, dir: &Path) -> Result<()> {
        let Self {
            claim,
            use_of_the_directory,
        } = self;
        let removal = take_the_directory_away(dir);
        // The claim's name is not this value's to unlink, whether the removal went through or not
        // ([`Lease::give_back_the_lock_only`]): a removal that moved the directory away took the name
        // with it, and what is at that path afterwards is a claim a build that made the directory
        // again published; a removal that could not move it leaves a directory whose name is what
        // makes that leftover the one a rerun fills - a `.arche` whose name was taken away from it is
        // [`Occupancy::Damaged`], which `claim` answers `already exists` about. Given back while the
        // use is still held alone, so the name is still this value's: an initialisation's claim is
        // published under this same use ([`Initialisation::claim`]), and no clone publishes a marker
        // without holding the claim. The use is given up last - once there is nothing left that a
        // command opening the directory a build makes next could be held out of.
        claim.give_back_the_lock_only();
        drop(use_of_the_directory);
        removal
    }
}

/// The lease a killed clone left in `dir`, when `dir` holds that leftover.
///
/// `Ok(None)` is every other answer there is: no `.arche`, a directory nobody is cloning (no
/// marker to ask about, and nothing written to find that out), a marker a clone is still holding,
/// one that could not be asked about, a directory an initialisation is filling right now, a
/// repository a command is working in ([`UseOfADirectory`]), and the marker of a clone that
/// finished - which is a clone, not something a rerun may take back.
///
/// The question publishes no name of its own: the marker is read, not taken, and the one name it
/// takes is the claim it hands the answer over with ([`CloneLeftover`]). What a question that is
/// killed leaves is therefore nothing of its own - no marker it published, and no name it unlinked -
/// and at most the claim it took, free and with its name still there, which is the state a killed
/// build leaves: the next initialisation fills it (`Initialisation::claim`) and a rerun reads the
/// directory as the leftover it is, because the marker is exactly as the kill found it. That matters
/// because a free marker in a directory a build is filling is what the next rerun removes that
/// build's `.arche` on, and a build that adopts a directory leaves a marker another holder has alone
/// (`forget_clone_leftover`, from inside `fill`) - so a name of the question's own would outlive the
/// kill and the build both.
///
/// The answer is about a clone, so it only holds while the marker does: a directory that
/// was adopted after the kill - an `arche init` that filled it, a command that opened it
/// ([`forget_clone_leftover`]) - no longer carries one, and a rerun then answers
/// `already exists` about it as it does about any repository. Taking the directory back
/// on the strength of a marker that outlived its clone would delete a repository somebody
/// has been working in.
///
/// What comes back is a hold on the directory and not the marker alone ([`CloneLeftover`]): the
/// marker says no clone is filling the directory, and `init.lock` says no initialisation is, so both
/// are asked - and the second is the one an initialisation takes a directory with, which is why it
/// is the one taken. A directory that `arche init` took over from a killed clone carries a free
/// marker for as long as that build runs, which is why the marker on its own is not the answer this
/// call hands over.
///
/// The directory's use is taken first ([`UseOfADirectory`]): a command that opened the repository in
/// it is a somebody the two names say nothing about, and it is exactly the caller whose `.arche` this
/// removal would empty - and a build filling the directory is one of its users for the same reason,
/// which is why a directory an initialisation is filling is not handed over here. The two names are
/// then answered as one question - the marker read and the claim published under one take of
/// [`lock_lease_names`] - so no clone publishes a marker between "nobody holds the marker" and "the
/// claim is this call's", and every answer that is not the leftover gives back the lock alone:
/// nothing was published, so there is nothing to take down.
///
/// The use is also what covers the removal it hands over, which the names cannot: the removal moves
/// the whole tree away in one step and empties it under the name it was moved to
/// ([`take_the_directory_away`]), so the names in it go with it and a claim or a command that
/// started in the middle would be working in a directory that is no longer there. The use is held
/// alone for the whole of it, and a claim takes it shared before it publishes a name
/// ([`Initialisation::claim`]).
pub(crate) fn clone_leftover(dir: &Path) -> Result<Option<CloneLeftover>> {
    let marker = dir.join(CLONE_LEASE);
    if !dir.is_dir() || !marker.is_file() {
        return Ok(None);
    }
    // The answer a look alone gives, and the one thing that keeps a directory whose clone finished
    // from having its `tmp` opened: a marker that says [`CLONE_FINISHED`] is read as a clone that
    // ended, and left exactly as it is. The same look is taken again below, where the answer is the
    // one this call is decided on.
    if says_finished(&marker) {
        return Ok(None);
    }
    // The directory's use, alone and first: a command that opened the repository in it is working
    // in it right now, and a rerun that answered "leftover" about it would empty the repository
    // that command is writing into ([`UseOfADirectory`]). Taken before any name is read or
    // published, so an ask about a directory a command is using writes nothing into it - and held,
    // with the claim, until the removal it is asked for has returned.
    let Some(use_of_the_directory) = UseOfADirectory::take_alone(dir)? else {
        return Ok(None);
    };
    let tmp = dir.join("tmp");
    // The names of the directory, held for the whole of the question: what the marker says is true
    // only while no name of the directory is published or collected, and the claim is published
    // under the same lock as the look that read the marker
    // ([`Lease::take_under_the_names`]). Held for the question only - the removal this call hands
    // over is not run under it.
    let _names = lock_lease_names(&tmp)?;
    // The marker as it is while no name of this directory can change, and read, not taken: an ask
    // that took it would hold a name of a directory that may be somebody's build, and the build that
    // adopts the directory gives up on a marker another holder has
    // ([`forget_clone_leftover`]) - so a question killed in between would leave the marker of a
    // clone that never existed in a directory a build went on filling, and the next rerun would
    // remove that build's `.arche` on it.
    if !marker.is_file() || says_finished(&marker) {
        // A clone finished while this call was asking: its repository is not this call's to take.
        return Ok(None);
    }
    match Lease::state(&marker) {
        // Nobody holds the marker: the clone that published it is gone, which is the leftover this
        // call is asked about.
        LeaseState::Free => {}
        // A clone is filling the directory right now, or the marker could not be asked about:
        // neither is a leftover this call may hand back, and a caller that is not handed one answers
        // `already exists` about a directory it may not take back.
        LeaseState::Held | LeaseState::Unknown => return Ok(None),
    }
    // The claim, taken the way an initialisation takes a directory over ([`Initialisation::claim`]):
    // whoever holds this name fills the directory, and the other one is refused instead of emptying
    // what it is building. It is also what keeps a clone out for the length of the removal, because a
    // clone takes its marker only after it holds this name.
    let claim = match Lease::take_under_the_names(&dir.join(INITIALISATION_LEASE), &tmp)? {
        Take::Taken(claim) => claim,
        // An initialisation is filling the directory right now - it took this clone's directory
        // over, marker and all - and a claim that could not be asked about is not a directory this
        // call may take back either. Nothing of this call's was published, and the marker is
        // exactly as the kill left it: the build that took the directory over takes it down
        // ([`forget_clone_leftover`], from inside `fill`).
        Take::HeldByAnotherHolder | Take::CouldNotAsk => return Ok(None),
    };
    Ok(Some(CloneLeftover {
        claim,
        use_of_the_directory,
    }))
}

/// Whether the marker at `path` names a clone that finished.
fn says_finished(path: &Path) -> bool {
    fs::read(path).is_ok_and(|content| content == CLONE_FINISHED)
}

/// Take back the `.arche` a build made, unless a command is working in it.
///
/// What a clone that fails *after* its build succeeded removes: the repository it published is not
/// the clone the caller asked for, and every error of the steps that follow the build asks the
/// caller to run the clone again - which only works in a directory that holds no repository
/// (`arche-client`'s `CloneCleanup`).
///
/// The removal is the directory's use alone ([`UseOfADirectory`]): a command that opened the
/// repository this build published - an `arche fetch`, an `arche status`, a rerun reading it as
/// somebody's repository - is working in it, and the repository it is writing into is not the
/// failed build's to delete. `Ok(false)` is that answer: nothing was removed, the directory stays
/// what it is, and the rerun that follows takes it back when the command is done
/// ([`clone_leftover`]). A build filling the directory is one of its users as well
/// ([`Initialisation::claim`]), so the `.arche` another initialisation is building right now is not
/// taken back either - and the removal moves the whole tree away under that use
/// ([`take_the_directory_away`]), so it is the use and not the `init.lock` inside it that covers the
/// whole of it.
///
/// What a build that fails *inside* its own build leaves is not this call's: the claim it holds
/// removes it ([`Initialisation::drop`]).
pub fn take_back_a_build_nobody_is_using(dir: &Path) -> Result<bool> {
    if !dir.is_dir() {
        // Nothing to take back: the build never published a directory, or a removal that got there
        // first took it.
        return Ok(true);
    }
    let Some(_use_of_the_directory) = UseOfADirectory::take_alone(dir)? else {
        return Ok(false);
    };
    take_the_directory_away(dir)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    //! The evidence of the two leases a directory's lifecycle is made of: the claim's `init.lock`
    //! ([`Initialisation`]) and a clone's `clone.lock` ([`CloneLease`]), with what every command
    //! and rerun asks of them ([`forget_clone_leftover`], [`clone_leftover`]).
    //!
    //! They are here and not next to the repository that calls them (`crate::object::repo`)
    //! because the rule each one pins is this module's: a name is published with its lock on it,
    //! so a name nobody holds is its holder's leftover and never a holder between two steps. The
    //! races go through [`crate::race`] like every other race in this crate, and each asks its
    //! question of a directory through a function of its own, whose answers the test beside it
    //! checks - so a change to this module meets the claim's and the marker's own evidence here,
    //! and not only in a test file of another unit.
    use std::time::Duration;

    use tempfile::TempDir;

    use super::*;
    use crate::race::{Asked, Racers};
    use crate::util::{Lease, LeaseState, Take, assert_a_held_name_is_never_read_as_gone};

    /// The marker of `dir` as a clone lease of this test's own: [`CloneLease::take`] says which
    /// of the three things a marker is ([`Take`]), and a directory this test just made holds the
    /// one of them that is nobody's.
    fn a_clone_lease_of(dir: &Path) -> CloneLease {
        match CloneLease::take(dir).expect("the marker could not be taken") {
            Take::Taken(lease) => lease,
            Take::HeldByAnotherHolder => panic!("the marker of a fresh directory was held"),
            Take::CouldNotAsk => panic!("the marker of a fresh directory could not be asked about"),
        }
    }

    /// The inode behind a path: a lease name is published by *replacing* the name with a new file
    /// ([`take_lock_file`]), so a name that still names the same inode is a name no take of this
    /// crate took over - and one that names another inode is a name that was taken over or published
    /// over.
    fn inode(path: &Path) -> u64 {
        use std::os::unix::fs::MetadataExt;
        fs::metadata(path)
            .unwrap_or_else(|error| panic!("{} names nothing: {error}", path.display()))
            .ino()
    }

    /// Only a marker no clone holds is taken down: the lease of a clone that is still running
    /// is that clone's own answer, and taking it away would hand the directory to the next
    /// clone while the first one is filling it.
    #[test]
    fn the_marker_of_a_running_clone_is_left_alone() {
        let temp = TempDir::new().unwrap();
        let dir = temp.path().join(ARCHE_DIR);
        fs::create_dir_all(&dir).unwrap();
        let lease = a_clone_lease_of(&dir);
        forget_clone_leftover(&dir);
        assert!(
            dir.join(CLONE_LEASE).is_file(),
            "the marker of a running clone was taken away"
        );
        assert!(
            clone_leftover(&dir).unwrap().is_none(),
            "a running clone's lease was read as a leftover"
        );
        lease.finish();
        assert!(
            !dir.join(CLONE_LEASE).exists(),
            "a finished clone did not take its marker down"
        );
        assert!(clone_leftover(&dir).unwrap().is_none());
    }

    /// A lease taken over from a clone whose removal failed stops saying the clone finished:
    /// otherwise a kill of the clone that holds it now would be read as a clone that finished,
    /// and the repository it left would never be taken back.
    #[test]
    fn a_lease_taken_over_stops_saying_the_clone_finished() {
        let temp = TempDir::new().unwrap();
        let dir = temp.path().join(ARCHE_DIR);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(CLONE_LEASE), CLONE_FINISHED).unwrap();
        assert!(
            clone_leftover(&dir).unwrap().is_none(),
            "a lease that names a finished clone was read as a leftover"
        );

        let lease = a_clone_lease_of(&dir);
        assert_eq!(
            fs::read(dir.join(CLONE_LEASE)).unwrap(),
            b"",
            "the lease this clone holds still says the clone before it finished"
        );
        // Killed: dropped without being finished.
        drop(lease);
        assert!(
            clone_leftover(&dir).unwrap().is_some(),
            "a killed clone was not read as a leftover"
        );
    }

    /// A marker nobody holds does not make a directory a killed clone's leftover: an
    /// initialisation that took the directory over after the kill holds its claim, and that build
    /// runs with the marker exactly as free as the kill left it (`fill` takes the marker down, but
    /// only once it is inside the build). Reading the marker alone answered "leftover" about a
    /// directory that was being filled right then, and the one consumer of that answer removes the
    /// `.arche` it is handed.
    ///
    /// What a takeover comes back with is the directory's claim ([`CloneLeftover`]), so the
    /// directory is nobody else's while it is emptied: an initialisation that starts there in
    /// between is answered [`ClaimOfADirectory::HeldByAnotherInitialisation`], which is the answer
    /// the build filling it gives as well.
    ///
    /// An ask that is answered `Ok(None)` is a question and nothing more: it publishes no name of its
    /// own and takes none of the directory's away. A marker it published would be free and would not
    /// say [`CLONE_FINISHED`], so a directory whose ask was killed in the middle would carry the
    /// evidence [`forget_clone_leftover`]'s other end removes a whole `.arche` on - and the build that
    /// fills the directory meanwhile leaves a marker another holder has alone (`fill`'s
    /// `forget_clone_leftover`), so that marker would outlive both the ask that published it and the
    /// kill, and the next rerun would empty the repository that build made. A name it unlinked would
    /// be a name the directory's holder published under the same path. The marker is the one the kill
    /// left and the claim is the one the initialisation holds, before and after.
    #[test]
    fn a_directory_an_initialisation_is_filling_is_not_a_leftover() {
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        let dir = root.join(ARCHE_DIR);
        fs::create_dir_all(&dir).unwrap();
        let marker = dir.join(CLONE_LEASE);
        fs::write(&marker, b"").unwrap();
        let filling = Lease::take(&dir.join(INITIALISATION_LEASE), &dir.join("tmp"))
            .unwrap()
            .expect("the claim of a fresh directory was held");
        let marker_before = inode(&marker);
        let claim_path = dir.join(INITIALISATION_LEASE);
        let claim_before = inode(&claim_path);
        assert!(
            clone_leftover(&dir).unwrap().is_none(),
            "the directory an initialisation is filling was handed to a clone as its leftover"
        );
        // Nothing of the question's own stays in the directory, and nothing that was there is taken
        // away: the marker is the one the kill left - the build that takes the directory over is
        // what takes it down (`forget_clone_leftover`, from inside `fill`) - and the claim is still
        // the name the initialisation holds. A name the ask published, or unlinked, would be a
        // marker or a claim that is not the one the directory's holder published: a free marker in a
        // directory a build is filling is what the next rerun removes that build's `.arche` on.
        assert_eq!(
            inode(&marker),
            marker_before,
            "the ask published a marker of its own in a directory it may not take back"
        );
        assert!(
            !says_finished(&marker),
            "the ask left the marker saying the clone that never finished it finished"
        );
        assert_eq!(
            inode(&claim_path),
            claim_before,
            "the ask took the claim away from the initialisation that holds it"
        );
        assert_eq!(
            Lease::state(&claim_path),
            LeaseState::Held,
            "the claim of the initialisation this ask was answered about is nobody's"
        );

        // The claim goes the way a kill leaves it - free, with its name still there - and the
        // marker is the one the kill left: the leftover the next clone asks about.
        drop(filling);
        fs::write(dir.join(INITIALISATION_LEASE), b"").unwrap();
        fs::write(&marker, b"").unwrap();
        let leftover = clone_leftover(&dir)
            .unwrap()
            .expect("the leftover of a killed clone was not handed over");
        assert!(
            matches!(
                Initialisation::claim(root).unwrap(),
                ClaimOfADirectory::HeldByAnotherInitialisation
            ),
            "an initialisation took the directory a clone's leftover was being taken back in"
        );
        assert!(
            dir.join(INITIALISATION_LEASE).is_file(),
            "the claim of a clone's leftover was taken away from it"
        );
        // Given back, the directory is fillable again: the claim the takeover held goes with it,
        // and the marker - a clone's, not the directory's - stays for the clone that comes next.
        drop(leftover);
        assert!(
            !dir.join(INITIALISATION_LEASE).exists(),
            "the claim of a takeover that was given back outlived it"
        );
        assert!(
            marker.is_file(),
            "a takeover that was given back took the marker with it"
        );
        assert!(
            matches!(
                Initialisation::claim(root).unwrap(),
                ClaimOfADirectory::Taken(_)
            ),
            "the directory was not fillable once the leftover was given back"
        );
    }

    /// An ask that could not take the claim at all - the directory refuses the rename onto
    /// `init.lock`, or its `tmp/leases.lock` cannot be opened - leaves the marker it found exactly as
    /// it found it. Nothing was published, so nothing has to be taken down: a marker this call
    /// published and then removed, or one it could not remove and left saying [`CLONE_FINISHED`],
    /// would be a name in a directory whose question never reached an answer about it.
    ///
    /// The claim that cannot be published is `init.lock` as a directory: the name can be asked about
    /// (`Lease::state` reads it as free), and the rename onto it is the step the directory refuses.
    #[test]
    fn an_ask_that_could_not_take_the_claim_leaves_the_marker_it_found() {
        let temp = TempDir::new().unwrap();
        let dir = temp.path().join(ARCHE_DIR);
        fs::create_dir_all(&dir).unwrap();
        let marker = dir.join(CLONE_LEASE);
        fs::write(&marker, b"").unwrap();
        let marker_before = inode(&marker);
        let claim_name = dir.join(INITIALISATION_LEASE);
        fs::create_dir_all(claim_name.join("what a claim is not")).unwrap();
        assert_eq!(
            Lease::state(&claim_name),
            LeaseState::Free,
            "the claim of this directory was not asked about as a free name"
        );

        let error = match clone_leftover(&dir) {
            Ok(_) => panic!("an ask that could not publish the claim answered"),
            Err(error) => error,
        };
        assert!(
            format!("{error:#}").contains("publish the lock file"),
            "the ask did not fail on the claim it could not publish: {error:#}"
        );
        assert_eq!(
            inode(&marker),
            marker_before,
            "the ask published a marker of its own in a directory it did not hand over"
        );
        assert_eq!(
            fs::read(&marker).unwrap(),
            b"",
            "the ask left the marker saying something it did not find"
        );
        assert_eq!(
            Lease::state(&marker),
            LeaseState::Free,
            "the marker the ask found free was left held, so the clone it speaks for never died"
        );
        assert!(
            claim_name.is_dir(),
            "the claim an ask could not publish was taken away from the directory"
        );
    }

    /// The removal a takeover does takes the directory with the names it held, and what it gives up
    /// afterwards is the lock alone: the paths it named are gone, and the directory a build makes
    /// next is one it fills with a claim of its own - a `Lease` that unlinked its path when it went
    /// would take that name away from the build that has it, and a claim nobody holds is a
    /// directory the next taker fills next to that build.
    #[test]
    fn a_name_that_went_with_the_directory_is_not_unlinked_again() {
        let temp = TempDir::new().unwrap();
        let dir = temp.path().join(ARCHE_DIR);
        fs::create_dir_all(&dir).unwrap();
        let name = dir.join(INITIALISATION_LEASE);
        let claim = Lease::take(&name, &dir.join("tmp"))
            .unwrap()
            .expect("the claim of a fresh directory was held");

        // The removal this holder takes with it, and the build that made the directory again and
        // published its own claim under the same name.
        fs::remove_dir_all(&dir).unwrap();
        fs::create_dir_all(&dir).unwrap();
        let made_again = Lease::take(&name, &dir.join("tmp"))
            .unwrap()
            .expect("the claim of the directory a build made again was held");

        claim.give_back_the_lock_only();
        assert!(
            name.is_file(),
            "the claim of a build that made the directory again was unlinked by the holder before it"
        );
        assert_eq!(
            Lease::state(&name),
            LeaseState::Held,
            "the claim of the build that made the directory again was read as nobody's"
        );
        drop(made_again);
        assert!(
            !name.exists(),
            "the claim of the build that made the directory again outlived it"
        );
    }

    /// Taking a leftover back empties the directory - the repository a killed clone published, its
    /// marker and the claim the takeover held - and leaves nothing behind that a build of the same
    /// directory would be refused by: the very next initialisation fills it.
    ///
    /// The three names a takeover holds are given back only when the removal has returned, and the
    /// case a removal *does* return is this one - the one the earlier tests did not walk, because
    /// they drop the takeover instead of asking it to take the directory back.
    #[test]
    fn a_leftover_taken_back_removes_the_directory_and_leaves_nothing_holding_it() {
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        let dir = root.join(ARCHE_DIR);
        fs::create_dir_all(dir.join("refs/heads")).unwrap();
        fs::write(dir.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        fs::write(dir.join(CLONE_LEASE), b"").unwrap();

        let leftover = clone_leftover(&dir)
            .unwrap()
            .expect("the leftover of a killed clone was not handed over");
        leftover
            .take_back(&dir)
            .expect("the directory of a killed clone was not taken back");
        assert!(
            !dir.exists(),
            "the `.arche` of a killed clone outlived the removal that took it back"
        );
        assert!(
            names_a_removal_left(root).is_empty(),
            "the removal left the name it moved the directory to behind"
        );
        assert!(
            matches!(
                Initialisation::claim(root).unwrap(),
                ClaimOfADirectory::Taken(_)
            ),
            "the directory a takeover removed was not fillable by the next initialisation"
        );
    }

    /// The trees a removal that was killed left beside the `.arche`: a name under
    /// [`TAKEN_BACK_PREFIX`] and nothing else - the junk a rerun collects.
    fn names_a_removal_left(root: &Path) -> Vec<String> {
        fs::read_dir(root)
            .unwrap()
            .flatten()
            .filter_map(|entry| entry.file_name().to_str().map(str::to_owned))
            .filter(|name| name.starts_with(TAKEN_BACK_PREFIX))
            .collect()
    }

    /// What a removal killed between its two steps leaves: the tree it was emptying, marked as junk
    /// ([`TAKEN_BACK_MARK`]), moved to a name of its own ([`TAKEN_BACK_PREFIX`]), and only part of it
    /// emptied - the state a [`sweep_taken_back`] collects and a rerun fills.
    fn a_removal_killed_half_way(root: &Path) -> PathBuf {
        let dir = root.join(ARCHE_DIR);
        fs::write(dir.join(TAKEN_BACK_MARK), TAKEN_BACK_MARK_CONTENT).unwrap();
        let taken_back = a_name_of_its_own(root);
        fs::rename(&dir, &taken_back).unwrap();
        // The removal emptied one of the tree's names and was killed before the rest: what says the
        // tree is junk is the mark, whatever is left of the tree.
        fs::remove_file(taken_back.join("HEAD")).unwrap();
        taken_back
    }

    /// A removal that cannot take the `.arche` away removes nothing at all and answers the error its
    /// caller reads as "nothing of the tree was removed" - which is the leftover a rerun is asked
    /// about again. Emptying a tree in place instead would leave one that lost a prefix of itself if
    /// the removal were killed - a tree whose `init.lock` is gone and whose head ref is still there is
    /// [`Occupancy::Damaged`], which `claim` answers `already exists` about.
    ///
    /// What refuses the removal here is the path it names rather than a permission of the environment:
    /// a symbolic link to itself makes every step below it answer `ELOOP`, so the marker a removal
    /// writes into the tree before it moves it cannot be written - and not the `NotFound` of a tree
    /// that is not there.
    #[test]
    fn a_removal_that_cannot_take_the_tree_away_answers_nothing_was_taken() {
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        // A link to itself: the removal is pointed at a tree it cannot take away.
        let unusable = root.join("unusable");
        std::os::unix::fs::symlink("unusable", &unusable).unwrap();

        let error = take_the_directory_away(&unusable.join(ARCHE_DIR))
            .expect_err("a removal that could not take the tree away answered that it took it");
        assert!(
            format!("{error:#}").contains("unusable"),
            "the removal failed for a reason other than the tree it could not take away: {error:#}"
        );
        assert!(
            names_a_removal_left(root).is_empty(),
            "a removal that could not take the tree away left a name of its own behind"
        );
        assert!(
            unusable.is_symlink(),
            "a removal that could not take the tree away removed part of it"
        );
    }

    /// A workspace holds whatever the commands in it put there, so a directory under a name of the
    /// shape a removal uses is not one a sweep may destroy: what a sweep empties is a tree a removal
    /// marked ([`TAKEN_BACK_MARK`]), not a tree whose name it recognises. A person's directory, a file,
    /// a tree somebody else marked, and a note called `.arche-taken-back-notes` are all left where they
    /// are - and so is a tree that carries the marker but not the name, because the name is the other
    /// half of what a removal writes.
    #[test]
    fn a_tree_a_removal_did_not_make_is_left_alone() {
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        let pid = std::process::id();
        // The shape of a name a removal gives a tree, with a file in it that emptying would take.
        let a_tree_of_people = root.join(format!("{TAKEN_BACK_PREFIX}{pid}-0"));
        fs::create_dir_all(a_tree_of_people.join("mine")).unwrap();
        fs::write(a_tree_of_people.join("mine/notes.txt"), b"not the tool's").unwrap();
        // The shape, and a marker that is not the one a removal writes.
        let marked_by_somebody_else = root.join(format!("{TAKEN_BACK_PREFIX}{pid}-1"));
        fs::create_dir_all(&marked_by_somebody_else).unwrap();
        fs::write(
            marked_by_somebody_else.join(TAKEN_BACK_MARK),
            b"somebody else's note",
        )
        .unwrap();
        // The shape, and a file rather than a tree.
        let a_file = root.join(format!("{TAKEN_BACK_PREFIX}{pid}-2"));
        fs::write(&a_file, b"a file, not a tree").unwrap();
        // The marker a removal writes, under a name a removal never gives: a note a person kept.
        let a_note = root.join(format!("{TAKEN_BACK_PREFIX}notes"));
        fs::create_dir_all(&a_note).unwrap();
        fs::write(a_note.join(TAKEN_BACK_MARK), TAKEN_BACK_MARK_CONTENT).unwrap();

        sweep_taken_back(root);

        for kept in [
            &a_tree_of_people,
            &marked_by_somebody_else,
            &a_file,
            &a_note,
        ] {
            assert!(
                kept.exists(),
                "a sweep destroyed {}, a tree no removal made",
                kept.display()
            );
        }
        assert!(
            a_tree_of_people.join("mine/notes.txt").is_file(),
            "a sweep emptied a directory that only had the shape of a name a removal uses"
        );
    }

    /// A name a removal would use may already be standing on something that is not a tree of this
    /// tool's: the removal takes the next name and leaves that tree where it is, rather than empty it
    /// for standing where a removal wanted to put its own.
    #[test]
    fn a_removal_leaves_what_stands_on_the_name_it_would_use() {
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        // Every name this process could use next, taken by a directory no removal made and none
        // marked - each with a file in it, so that emptying one shows.
        let mut taken = Vec::new();
        for removal in 0..512 {
            let name = root.join(format!(
                "{TAKEN_BACK_PREFIX}{}-{removal}",
                std::process::id()
            ));
            fs::create_dir_all(&name).unwrap();
            fs::write(name.join("mine.txt"), b"not the tool's").unwrap();
            taken.push(name);
        }
        let dir = root.join(ARCHE_DIR);
        fs::create_dir_all(dir.join("refs/heads")).unwrap();
        fs::write(dir.join("HEAD"), b"ref: refs/heads/main\n").unwrap();

        take_the_directory_away(&dir).expect("the removal of a whole tree answered an error");

        assert!(!dir.exists(), "the tree a removal was given outlived it");
        for name in &taken {
            assert!(
                name.join("mine.txt").is_file(),
                "a removal emptied {}, a tree it did not make",
                name.display()
            );
        }
    }

    /// A removal of a tree that is not there takes nothing away and says so: the move answers
    /// `NotFound`, which is the one thing that answer can mean here - the name the tree would be moved
    /// to is a name in the directory the `.arche` is in, which cannot go while the `.arche` is in it.
    /// What it leaves is the root as it found it: no name of its own, and nothing made for one.
    #[test]
    fn a_removal_of_a_tree_that_is_not_there_answers_nothing_was_taken() {
        let temp = TempDir::new().unwrap();
        let root = temp.path();

        take_the_directory_away(&root.join(ARCHE_DIR))
            .expect("the removal of a tree that is not there answered an error");

        assert!(
            !root.join(ARCHE_DIR).exists(),
            "a removal of a tree that is not there made the tree"
        );
        assert!(
            names_a_removal_left(root).is_empty(),
            "a removal of a tree that is not there left a name of its own behind"
        );
    }

    /// What a removal killed in the middle of emptying leaves is a marked tree under
    /// [`TAKEN_BACK_PREFIX`] and no `.arche` at all - the state a rerun fills. The `.arche` it was made
    /// from is never the leftover: a removal in place would have left the tree half gone, which is
    /// [`Occupancy::Damaged`] when the name went first and a repository `claim` refuses when it did not.
    #[test]
    fn a_tree_a_killed_removal_left_is_collected_by_the_rerun() {
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        let dir = root.join(ARCHE_DIR);
        // A repository a removal was emptying when it was killed: the tree was moved away whole, and
        // only part of it was emptied under the name it was moved to.
        fs::create_dir_all(dir.join("refs/heads")).unwrap();
        fs::write(dir.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        fs::write(
            dir.join("refs/heads/main"),
            b"the commit the clone published\n",
        )
        .unwrap();
        // A repository a removal was emptying when it was killed: marked, moved away whole, and only
        // part of it emptied under the name it was moved to.
        let taken_back = a_removal_killed_half_way(root);

        assert!(
            !dir.exists(),
            "a removed half way through left a `.arche` a rerun has to read as damage"
        );
        assert!(
            matches!(
                Initialisation::claim(root).unwrap(),
                ClaimOfADirectory::Taken(_)
            ),
            "the directory a killed removal left was not fillable by a rerun"
        );
        assert!(
            !taken_back.exists(),
            "the tree a killed removal left outlived the rerun that collects it"
        );
    }

    /// A command that opens a repository collects what a killed removal left as well: a root that is
    /// being used keeps no tree somebody already decided to destroy, so the junk of one kill does not
    /// wait for the next `arche init` or `arche clone` in a directory that is only read.
    ///
    /// The state the collection is for is exactly "no `.arche`, a tree a removal marked under
    /// [`TAKEN_BACK_PREFIX`]" ([`a_removal_killed_half_way`]), which is why the collection happens
    /// before the root is looked at: a command that refused the root first would never look at the junk
    /// of the removal that emptied it.
    #[test]
    fn opening_a_repository_collects_a_tree_a_killed_removal_left() {
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        let dir = root.join(ARCHE_DIR);
        // A repository a removal was opening when it was killed: the tree was moved away whole, and
        // the root holds no `.arche` at all - the state in which a command's look at the root would
        // otherwise refuse it before anything is collected. Moving it by hand is what a killed
        // removal does in one step ([`take_the_directory_away`]).
        fs::create_dir_all(dir.join("refs/heads")).unwrap();
        fs::write(dir.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        let taken_back = a_removal_killed_half_way(root);

        let error =
            Repository::open(root).expect_err("a root with no `.arche` was opened as a repository");
        assert!(
            format!("{error:#}").contains("not an Arche repository"),
            "the root a killed removal left was refused for another reason: {error:#}"
        );
        assert!(
            !taken_back.exists(),
            "the tree a killed removal left outlived the command that opened the repository"
        );
    }

    /// A command working in a repository is a somebody: the marker a killed clone left says no
    /// clone is filling the directory, and it is true - the directory is a repository a command
    /// has open, and a rerun that took it back would empty the `.arche` that command is writing
    /// into, with both sides reporting success.
    #[test]
    fn a_repository_a_command_is_using_is_never_taken_back() {
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        let made = Repository::init(root).unwrap();
        let head = made.head_commit().unwrap();
        drop(made);
        // The command: it takes the use of the directory for as long as it lives.
        let using = Repository::open(root).unwrap();
        let dir = root.join(ARCHE_DIR);
        // The marker a kill left, standing for one the command's own adoption of the directory did
        // not take down (that removal is best effort): what a rerun reads while the command works.
        fs::write(dir.join(CLONE_LEASE), b"").unwrap();

        assert!(
            clone_leftover(&dir).unwrap().is_none(),
            "the repository a command is working in was handed to a rerun as its leftover"
        );
        assert!(
            Repository::clone_claiming(root, None).unwrap().is_none(),
            "a rerun took back the repository a command was working in"
        );
        assert_eq!(
            using.head_commit().unwrap(),
            head,
            "the repository of a running command was emptied under it"
        );
    }

    /// The other side of the same rule: a directory a takeover holds is not one a command may open.
    /// It is being emptied, so a command that opened it would read a repository that is about to be
    /// gone - and the answer says so instead of handing over what is left of it.
    #[test]
    fn a_directory_a_takeover_holds_is_not_opened_by_a_command() {
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        let dir = root.join(ARCHE_DIR);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(CLONE_LEASE), b"").unwrap();
        let leftover = clone_leftover(&dir)
            .unwrap()
            .expect("the leftover of a killed clone was not handed over");

        let error = Repository::open(root).unwrap_err();
        assert!(
            format!("{error:#}").contains("being taken back"),
            "a directory a takeover holds was opened, or refused for another reason: {error:#}"
        );
        assert!(
            dir.join(CLONE_LEASE).is_file(),
            "the refusal took the marker of the leftover it refused to open"
        );
        drop(leftover);
    }

    /// A build a command is working in is not taken back either: a clone that fails after its build
    /// succeeded removes what it made ([`take_back_a_build_nobody_is_using`]), and the repository a
    /// command has open is not the failed clone's to delete. `Ok(false)` is that answer - nothing is
    /// removed, and the rerun the caller is told to make takes the directory back once the command is
    /// done.
    #[test]
    fn a_build_a_command_is_using_is_not_taken_back() {
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        let made = Repository::init(root).unwrap();
        let head = made.head_commit().unwrap();
        drop(made);
        let using = Repository::open(root).unwrap();
        let dir = root.join(ARCHE_DIR);

        assert!(
            !take_back_a_build_nobody_is_using(&dir).unwrap(),
            "the repository of a running command was taken back by a failed build's cleanup"
        );
        assert_eq!(
            using.head_commit().unwrap(),
            head,
            "the repository of a running command was emptied under it"
        );

        drop(using);
        assert!(
            take_back_a_build_nobody_is_using(&dir).unwrap(),
            "a build no command is using was not taken back"
        );
        assert!(
            !dir.exists(),
            "the `.arche` of a failed clone outlived the removal that took it back"
        );
    }

    /// The window a claim has to cover is not the names inside the directory: a removal deletes what
    /// is in a tree before it removes the tree itself, so `init.lock` is gone for as long as deleting
    /// the rest takes - the `objects/` of a killed clone is thousands of files - while the directory
    /// is still there and reads as a claim nobody holds ([`occupancy`]: no head, no table, and no
    /// lease to say why). A claim published in that window is a second owner of a tree that is being
    /// emptied: the removal's `rmdir` fails on what the claim filled in, and the two owners go on
    /// writing into one `.arche`.
    ///
    /// The removal holds the directory's own use alone ([`UseOfADirectory`]) for the whole of it, so
    /// the claim that starts in that window is refused the directory, and not what is left of its
    /// names.
    #[test]
    fn a_claim_of_a_directory_a_removal_is_emptying_is_refused() {
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        let dir = root.join(ARCHE_DIR);
        fs::create_dir_all(dir.join("objects")).unwrap();
        let claim = Lease::take(&dir.join(INITIALISATION_LEASE), &dir.join("tmp"))
            .unwrap()
            .expect("the claim of a fresh directory was held");
        // The removal, at the point the tree it empties has lost the claim's name and not the
        // directory: the use alone, and the name taken away from under it.
        let removal = UseOfADirectory::take_alone(&dir)
            .unwrap()
            .expect("the use of a directory no command has was somebody's");
        drop(claim);
        assert!(
            !dir.join(INITIALISATION_LEASE).exists(),
            "the removal did not take the claim's name with the rest of the tree"
        );
        assert!(
            dir.is_dir(),
            "the directory went with the name it was emptied of"
        );

        assert!(
            matches!(
                Initialisation::claim(root).unwrap(),
                ClaimOfADirectory::HeldByAnotherInitialisation
            ),
            "an initialisation took the directory a removal was emptying"
        );
        assert!(
            !dir.join(INITIALISATION_LEASE).exists(),
            "a refusal published a claim in the directory a removal was emptying"
        );

        // Given back, the same directory is the leftover a rerun fills: what was refused was the
        // removal, not the directory.
        drop(removal);
        assert!(
            matches!(
                Initialisation::claim(root).unwrap(),
                ClaimOfADirectory::Taken(_)
            ),
            "the directory a removal gave back was not fillable again"
        );
    }

    /// A build that fills a directory is one of its users, and the removal a failed clone's cleanup
    /// asks for is that use alone: the `.arche` an initialisation is building right now is not the
    /// failed clone's to delete, even though a finished build is exactly what that call removes
    /// ([`take_back_a_build_nobody_is_using`]). What a build fills is also what a removal deletes
    /// from the inside out, so it is this use - and not the `init.lock` the removal takes away first
    /// - that covers the build.
    #[test]
    fn a_directory_an_initialisation_is_filling_is_not_taken_back() {
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        let filling = match Initialisation::claim(root).unwrap() {
            ClaimOfADirectory::Taken(filling) => filling,
            _ => panic!("a directory this test just made was not a claim"),
        };
        let dir = root.join(ARCHE_DIR);

        assert!(
            !take_back_a_build_nobody_is_using(&dir).unwrap(),
            "the `.arche` an initialisation was filling was taken back by a failed clone's cleanup"
        );
        assert!(
            dir.join(INITIALISATION_LEASE).is_file(),
            "the claim of the build the removal was refused for was taken away from it"
        );

        // Given back, the failed build takes its directory with it: the refusal was about the
        // build, not about the directory.
        drop(filling);
        assert!(
            !dir.exists(),
            "a failed initialisation left the repository directory it made behind"
        );
    }

    /// The removal a failed initialisation takes its own directory back with is the directory's use
    /// alone as well, and a directory a command is working in is not one any removal may empty. What
    /// the failed build left stays - the tree as it stood, and the claim's name with it, free -
    /// instead of the repository the command is writing into being deleted underneath it.
    ///
    /// What it leaves has to be the leftover a rerun fills, and the name is the whole of why: the
    /// directory left with a head ref it had published and with its claim taken away is
    /// [`Occupancy::Damaged`], which `claim` answers `NotAClaim` about - the `already exists` no
    /// rerun gets past - while the same directory carrying a free `init.lock` is the claim the error
    /// of the failed build asks the caller to fill by running the command again.
    #[test]
    fn a_failed_initialisation_does_not_empty_a_directory_a_command_is_using() {
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        let filling = match Initialisation::claim(root).unwrap() {
            ClaimOfADirectory::Taken(filling) => filling,
            _ => panic!("a directory this test just made was not a claim"),
        };
        let dir = root.join(ARCHE_DIR);
        // A build that got as far as its head ref before it failed: a tree a removal would leave half
        // of, and one whose name is the only thing between the leftover and "damage".
        fs::create_dir_all(dir.join("refs/heads")).unwrap();
        fs::write(dir.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        fs::write(dir.join("refs/heads/main"), b"the commit the build made\n").unwrap();
        let using = UseOfADirectory::take(&dir)
            .unwrap()
            .expect("the use of a claim was a removal's");

        drop(filling);
        assert!(
            dir.is_dir(),
            "the directory a command was using was emptied by a failed initialisation"
        );
        assert!(
            dir.join("refs/heads/main").is_file(),
            "the head a failed build had published was taken away by the removal it was refused"
        );
        let claim_name = dir.join(INITIALISATION_LEASE);
        assert!(
            claim_name.is_file(),
            "the claim of a failed initialisation was taken away from the directory it left behind"
        );
        assert_eq!(
            Lease::state(&claim_name),
            LeaseState::Free,
            "the claim a failed initialisation left behind is still held by the build that failed"
        );
        assert_eq!(
            occupancy(&dir),
            Occupancy::Unfinished,
            "the leftover of a failed initialisation was not read as the claim a rerun fills"
        );
        let error = Repository::open(root).expect_err("the leftover of a failed build was opened");
        assert!(
            format!("{error:#}").contains("never finished"),
            "the leftover of a failed build was reported as something else: {error:#}"
        );

        // The leftover it could not remove is the one a rerun fills, instead of a directory a rerun
        // is blocked by.
        drop(using);
        assert!(
            matches!(
                Initialisation::claim(root).unwrap(),
                ClaimOfADirectory::Taken(_)
            ),
            "the leftover of a failed initialisation was not fillable"
        );
    }

    /// A take of a lease name says which of the two reasons it is not this caller's, and the two
    /// callers whose next step depends on it ([`Initialisation::claim`], [`CloneLease::take`]) pass
    /// that answer on instead of reading the name again afterwards: a name another holder has is a
    /// competitor to wait for, while a name that could not be asked about is nobody's refusal at
    /// all. A read after the take cannot tell them apart either, because the take is refused under
    /// `tmp/leases.lock` and that read is outside it.
    ///
    /// The name that cannot be asked about is an `init.lock` / `clone.lock` that is a symlink to
    /// itself: [`Lease::state`] answers `Unknown` for it (`ELOOP` is not "not there"), so a take of
    /// it is refused for what it could not read and not for a holder. Retrying that answer waits for
    /// a competitor that was never there, and reporting it as a holder sends the reader of a failed
    /// round at the scheduler instead of at the directory.
    #[test]
    fn a_take_says_whether_it_met_a_holder_or_a_name_that_could_not_be_asked_about() {
        let temp = TempDir::new().unwrap();
        let dir = temp.path().join(ARCHE_DIR);
        fs::create_dir_all(&dir).unwrap();
        let tmp = dir.join("tmp");

        // The answer of names another holder has, in this process: the claim and the marker a second
        // initialisation and a second clone are refused with.
        let held_claim = Lease::take(&dir.join(INITIALISATION_LEASE), &tmp)
            .unwrap()
            .expect("the claim was free");
        let held_marker = a_clone_lease_of(&dir);
        assert!(
            matches!(
                Initialisation::claim(temp.path()).unwrap(),
                ClaimOfADirectory::HeldByAnotherInitialisation
            ),
            "a claim another initialisation holds was not answered as one"
        );
        assert!(
            matches!(CloneLease::take(&dir).unwrap(), Take::HeldByAnotherHolder),
            "a marker another clone holds was not answered as one"
        );
        drop(held_claim);
        drop(held_marker);

        // The answer of names that cannot be asked about at all: the same directory, with each name
        // a symlink to itself.
        let claim_name = dir.join(INITIALISATION_LEASE);
        let marker_name = dir.join(CLONE_LEASE);
        fs::remove_file(&marker_name).unwrap();
        std::os::unix::fs::symlink(&claim_name, &claim_name).unwrap();
        std::os::unix::fs::symlink(&marker_name, &marker_name).unwrap();
        assert_eq!(
            Lease::state(&claim_name),
            LeaseState::Unknown,
            "the name of a claim that cannot be asked about was read as an answer"
        );
        assert!(
            matches!(
                Initialisation::claim(temp.path()).unwrap(),
                ClaimOfADirectory::CouldNotAsk
            ),
            "a claim that could not be asked about was reported as another initialisation's"
        );
        assert!(
            matches!(CloneLease::take(&dir).unwrap(), Take::CouldNotAsk),
            "a marker that could not be asked about was reported as another clone's"
        );
    }

    /// What one ask of a claim's name observed: the name as the ask found it, and what the take
    /// answered - one value, built in one place ([`Self::ask`]), because the second only means
    /// something next to the first.
    ///
    /// The claim a take was handed, if it was handed one, belongs to this value and goes back when
    /// it is dropped: what an observation is worth is read from it ([`Self::said`]), and reading is
    /// not the owner's job here - a caller that wants the claim to stay keeps it, instead of finding
    /// that the reading took it away.
    struct TakeOfAClaim {
        /// What the name said about its holder as this ask found it.
        state: LeaseState,
        /// What the take answered, and the claim it was handed if it answered with one.
        taken: Take<Lease>,
    }

    impl TakeOfAClaim {
        /// Ask as a second initialisation does: read the name, then take it, in that order and in
        /// one call.
        ///
        /// The two reads are one call so that no caller can take a name first and ask what was there
        /// after it, which would read every take of a held name as a name nobody held. Both are
        /// under the round this ask belongs to, which is what keeps the two about one round rather
        /// than about the two sides of a take that a competing round ended. What the take answered
        /// is the take's own, with the two answers that are not a claim said apart ([`Take`]), so
        /// "another initialisation holds it" and "the name could not be asked about" are not told
        /// apart by a second look at the name.
        fn ask(name: &Path, tmp: &Path) -> Result<Self> {
            let state = Lease::state(name);
            Ok(Self {
                state,
                taken: Lease::take_said_apart(name, tmp)?,
            })
        }

        /// What this observation is worth: whether it was an ask about the claim the test held, an
        /// ask about nothing, an ask that could not be made, or the rule this race is about seen
        /// broken.
        ///
        /// A name that has a holder and a take that says it is nobody's is a second initialisation
        /// being handed the claim of a live one - it would fill the directory the first one is
        /// filling, and the name the first one holds would be gone. Every later reader of that
        /// answer acts on it, so the ask that saw it reports it: a `Report` in which the run is
        /// covered by the very ask that saw the rule broken would say the opposite of what happened.
        fn said(&self) -> Result<Asked> {
            match (self.state, &self.taken) {
                // The name could not be asked about - as this ask looked, or as its take met it:
                // neither a rule broken nor an ask about anything, and the reader of the report is
                // sent to the directory rather than here.
                (LeaseState::Unknown, _) | (_, Take::CouldNotAsk) => Ok(Asked::CouldNotAsk(
                    "the claim of an initialisation could not be asked about".to_string(),
                )),
                // The name is somebody's, and its take was told so: the answer a second
                // initialisation has to be given while the claim is held, and the one this race
                // counts.
                (LeaseState::Held, Take::HeldByAnotherHolder) => Ok(Asked::AboutTheHold),
                // The name has a holder and the take says it is nobody's.
                (LeaseState::Held, Take::Taken(_)) => Err(anyhow::anyhow!(
                    "the claim of a live initialisation was handed out again"
                )),
                // Nothing to ask about: this round's name was not published yet, and what the take
                // was handed or told is about a name no round of this test holds.
                (_, _) => Ok(Asked::Nothing),
            }
        }
    }

    /// What a second initialisation asks of the claim this round holds: [`Lease::take`] of the
    /// claim's name - the question `Initialisation::claim` asks - and what its answer means
    /// ([`TakeOfAClaim::said`]).
    ///
    /// The harness sees that an ask ran and that a round of this test was in force ([`Racers::round`]
    /// and `crate::race::Rounds`), and this says what the ask was about ([`Asked`]), so the answer is
    /// not a formality: a take of a name that is held here and says it is nobody's is the claim of a
    /// live initialisation handed out again, and the ask that saw it reports it instead of counting
    /// itself as the coverage that says the two sides met.
    ///
    /// A function of the directory rather than a closure inside the race below, because the half of
    /// the coverage evidence the harness cannot see is this one: asked of a directory, and of a take
    /// that answers wrongly ([`TakeOfAClaim`]), it is a test of its own - one that fails when it
    /// stops telling "nothing to ask about" from "the claim of a live initialisation was handed out
    /// again".
    fn a_second_initialisation_of_a_claim(dir: &Path) -> Result<Asked> {
        let observed = match TakeOfAClaim::ask(&dir.join(INITIALISATION_LEASE), &dir.join("tmp")) {
            Ok(observed) => observed,
            // The name could not be looked at or taken at all: not a rule seen broken.
            Err(error) => return Ok(Asked::CouldNotAsk(format!("{error:#}"))),
        };
        observed.said()
    }

    /// The question of a second initialisation, asked of a directory instead of a race: the answers
    /// it has to tell apart, and the one it reports rather than counts. Swallowing the take that was
    /// told "nobody's" about a held claim - the `drop(claim)` this replaced - or answering "about
    /// what the test holds" to a name nothing held makes this test fail, which is what keeps the
    /// race's coverage evidence from being a claim nothing checks.
    #[test]
    fn the_question_of_a_second_initialisation_says_what_it_asked_about() {
        let temp = TempDir::new().unwrap();
        let dir = temp.path().join(ARCHE_DIR);
        fs::create_dir_all(&dir).unwrap();
        let tmp = dir.join("tmp");
        let name = dir.join(INITIALISATION_LEASE);

        // Nothing published yet: a second initialisation asking before this round's claim is taken
        // has nothing to ask about, and a race that counted it would have covered nothing.
        assert_eq!(
            a_second_initialisation_of_a_claim(&dir).unwrap(),
            Asked::Nothing,
            "an ask about a claim no round held was counted as an ask about a held claim"
        );

        let claim = Lease::take(&name, &tmp)
            .unwrap()
            .expect("the claim was free");
        assert_eq!(
            a_second_initialisation_of_a_claim(&dir).unwrap(),
            Asked::AboutTheHold,
            "an ask that was told a held claim was somebody's was not counted as an ask about it"
        );
        drop(claim);
        // The name a holder that is gone left behind: a take of it is a claim of this ask's own, not
        // an ask about the claim of a round.
        assert_eq!(
            a_second_initialisation_of_a_claim(&dir).unwrap(),
            Asked::Nothing,
            "a claim taken from a name no round held was counted as an ask about a held one"
        );

        // What the answers that no correct take gives are worth, built by hand: a held name handed
        // out again is the regression this race fails on, and the ask that meets it reports it.
        let handed_out = TakeOfAClaim {
            state: LeaseState::Held,
            taken: Lease::take_said_apart(&name, &tmp).unwrap(),
        };
        let error = handed_out.said().expect_err(
            "the claim of a live initialisation was handed out again and reported as coverage",
        );
        assert!(
            format!("{error:#}").contains("handed out again"),
            "the ask failed for another reason: {error:#}"
        );
        // The claim it was handed went back with the observation, and not by reading it.
        drop(handed_out);
        assert!(
            !name.exists(),
            "the claim handed to an ask outlived the observation it was part of"
        );
        // A name that cannot be asked about is neither of the two answers above.
        assert_eq!(
            TakeOfAClaim {
                state: LeaseState::Unknown,
                taken: Take::CouldNotAsk,
            }
            .said()
            .unwrap(),
            Asked::CouldNotAsk(
                "the claim of an initialisation could not be asked about".to_string()
            ),
            "a name that could not be asked about was reported as a rule that was seen broken"
        );
    }

    /// The claim's `init.lock` is published the way every other lease name is - built and locked
    /// under `tmp/` and renamed onto the name - so a second initialisation asking in the middle of
    /// that publication is never told the claim is nobody's. It would fill a directory the first
    /// one is filling, and the name the first one holds would be gone.
    ///
    /// Each round claims a directory of its own: giving a claim back removes the directory, and a
    /// directory that comes back carries a new `tmp/leases.lock`, so a shared one would let the two
    /// sides publish on behalf of two different lock files.
    ///
    /// The two sides are serialised by that lock - a take looks at the name and publishes it under
    /// it - so the regression this race fails on is a taker that checks and publishes without it.
    /// The evidence that they met is a competitor's take made while this thread said the claim's
    /// name was what its round held ([`Racers::round`]), and the round is given back by
    /// `Round::end`: a take published by one competitor never outlives its own ask, so "the name was
    /// held" and "the take was told nobody's" are two observations of one round
    /// ([`a_second_initialisation_of_a_claim`]). The window *inside* one take is what
    /// `util::tests::a_name_being_published_is_never_read_as_a_name_nobody_holds` asks about: a
    /// state-only reader is the only one that can meet it.
    #[test]
    fn a_claim_being_published_is_never_read_as_a_claim_nobody_owns() {
        let temp = TempDir::new().unwrap();
        let rounds = 200;
        let contenders = 3;
        let mut racers = Racers::new();
        for _ in 0..contenders {
            racers.spawn(
                "a second initialisation",
                a_second_initialisation_of_a_claim,
            );
        }
        racers.start();
        // The overlap is what this test is for: every round's claim is held until a competitor has
        // asked about it, so a run which scheduled the two sides apart fails as "not covered" at the
        // round it missed instead of passing without ever having raced anything. The bound is that
        // round's, not the test's: an earlier round's ask cannot cut the wait on a later one short.
        let waited_for = Duration::from_secs(5);
        for round in 0..rounds {
            let root = temp.path().join(format!("round-{round}"));
            let dir = root.join(ARCHE_DIR);
            fs::create_dir_all(&dir).unwrap();
            let name = dir.join(INITIALISATION_LEASE);
            // The claim this round is about, taken before the round is published: a round is the
            // window in which this thread holds the claim, and an ask about it is evidence only
            // while it is in force, so a round published for a claim that is not taken yet would
            // stand for a hold the test does not have - and would have to be given back holding
            // nothing whenever a competitor took the claim first, which the harness reads as a round
            // no ask was about. The window inside the take itself is not what this race is about (see
            // the doc above), so there is nothing here for the round to be published early for.
            let mut attempts = 0;
            let claim = loop {
                attempts += 1;
                assert!(
                    attempts <= 10_000,
                    "no claim got past the competitors in round {round}"
                );
                match Initialisation::claim(&root) {
                    Ok(ClaimOfADirectory::Taken(claim)) => break claim,
                    // A competitor holds the claim: the answer a second initialisation is given
                    // while the claim is held, and the one case this round retries.
                    Ok(ClaimOfADirectory::HeldByAnotherInitialisation) => continue,
                    // A directory that stopped being a claim: this round made its own directory and
                    // only leases are published in it, so the answer cannot be this round's - a
                    // competitor that gave the directory up as a repository while this round waited
                    // is a finding of its own rather than one more attempt.
                    Ok(ClaimOfADirectory::NotAClaim) => panic!(
                        "the directory of round {round} stopped being a claim, so no claim of this \
                     round could be taken"
                    ),
                    // A name that could not be asked about is no competitor - the take says so
                    // itself ([`Take`]) instead of the name being read back after it - and
                    // reporting it as one would send the reader of this failure at the scheduler
                    // instead of at the directory.
                    Ok(ClaimOfADirectory::CouldNotAsk) => panic!(
                        "the claim at {} could not be asked about, so no claim of round {round} was \
                     refused by a competitor",
                        name.display()
                    ),
                    Err(error) => panic!("claiming a free directory failed: {error:#}"),
                }
            };
            // The round this test is about, published once the claim is this thread's: every ask
            // counted for it is one about a claim the test holds.
            let held_by_round = racers.round(&dir);
            let covered = held_by_round.wait_for_a_covered_ask(waited_for);
            // Read while this round is still in force, so this is the state the asks of this round
            // saw: a claim handed out again leaves the name of the claim this thread holds elsewhere.
            assert_a_held_name_is_never_read_as_gone(&name, "a claim");
            // The claim is given back inside the end of the round: an ask counted there was one about
            // a claim this thread still had.
            held_by_round.end(|| drop(claim));
            if !covered {
                break;
            }
        }
        racers.finish().report();
    }

    /// The marker of a clone in `dir` as one look found it: `None` when there was no marker to ask
    /// about, and what it says about its holder when there was one.
    ///
    /// [`Lease::state`] alone tells neither: it answers `Free` both for a name nobody published and
    /// for one that is there with nobody holding it. Only the second is a marker this race can ask
    /// about, and a name is published with its lock already on it ([`take_lock_file`]), so a marker
    /// that is there with nobody holding it is the leftover of a clone that is gone - never a clone
    /// that is still filling the directory.
    fn a_clone_marker(dir: &Path) -> Option<LeaseState> {
        let name = dir.join(CLONE_LEASE);
        name.is_file().then(|| Lease::state(&name))
    }

    /// What one command opening a clone's directory observed: the marker as the call found it, and
    /// the marker after it - one value, because the second only means something next to the first.
    struct OpeningOfACloneDirectory {
        /// The marker as this ask found it, or `None` when there was none to ask about.
        found: Option<LeaseState>,
        /// The marker after the call, or `None` when it was taken down.
        left: Option<LeaseState>,
    }

    impl OpeningOfACloneDirectory {
        /// Open the directory as every command does: look at the marker, then forget a marker nobody
        /// holds ([`forget_clone_leftover`]). One call, so that both looks belong to the call this
        /// ask is about and not one to a look before it and one to a look after.
        fn open(dir: &Path) -> Self {
            let found = a_clone_marker(dir);
            forget_clone_leftover(dir);
            Self {
                found,
                left: a_clone_marker(dir),
            }
        }

        /// What this observation is worth: whether it was an ask about a marker the test held, an ask
        /// about nothing, an ask that could not be made, or the rule this race is about seen broken.
        ///
        /// The rule is one direction: a marker that was held as this call looked, and that is not held
        /// after it, was taken away from a clone that is still filling the directory. The other
        /// direction - a marker that was there with nobody holding it, and that the call left held - is
        /// not that rule: a name is published with its lock on it ([`take_lock_file`]), so the only
        /// marker a look can find with nobody holding it is the leftover of a clone that is gone, and
        /// a clone that starts in that directory takes that leftover over ([`CloneLease::take`]). The
        /// call was right either way, and the ask counts as nothing rather than as the coverage that
        /// says the two sides met. The ask that saw the rule broken reports it instead.
        fn said(&self) -> Result<Asked> {
            match (self.found, self.left) {
                // A look that could not be answered is neither of the answers below: not the
                // implementation breaking, and not this run's coverage.
                (Some(LeaseState::Unknown), _) | (_, Some(LeaseState::Unknown)) => {
                    Ok(Asked::CouldNotAsk(
                        "the marker of a clone could not be asked about".to_string(),
                    ))
                }
                // Nothing to ask about: no clone had a marker here as this ask looked, and a marker
                // published after that look is not what this ask was about.
                (None, _) => Ok(Asked::Nothing),
                // The marker of the clone this round is being filled for, left alone: the ask this
                // race counts.
                (Some(LeaseState::Held), Some(LeaseState::Held)) => Ok(Asked::AboutTheHold),
                // A marker whose holder was there as this ask looked, and is not any more: taken away
                // from a clone that is still filling the directory.
                (Some(LeaseState::Held), _) => Err(anyhow::anyhow!(
                    "the marker of a running clone was taken away"
                )),
                // A marker nobody held: the leftover of a clone that was killed. The call takes it
                // down, or a clone starting in this directory takes it over and holds it - what the
                // call is for either way, and no evidence about the rule this race is about. A name
                // published by a running clone cannot be what this look found: it appears with its
                // lock on it ([`take_lock_file`]).
                (Some(LeaseState::Free), _) => Ok(Asked::Nothing),
            }
        }
    }

    /// What a command opening a clone's directory asks: is the marker of a clone that is still
    /// running read as one nobody holds, and taken away? The two reads are one observation
    /// ([`OpeningOfACloneDirectory`]), and what it is worth is [`OpeningOfACloneDirectory::said`].
    ///
    /// A function of the directory rather than a closure inside the race below, because the half of
    /// the coverage evidence the harness cannot see is this one: asked of a directory, and of a call
    /// that answers wrongly, it is a test of its own - one that fails when it stops telling "nothing
    /// to ask about" from "the marker of a running clone was taken away".
    fn a_command_opening_the_directory(dir: &Path) -> Result<Asked> {
        OpeningOfACloneDirectory::open(dir).said()
    }

    /// The question of a command opening the directory, asked of a directory instead of a race: the
    /// answers it has to tell apart, and the one it reports rather than counts. Counting the ask that
    /// had nothing to ask about - or letting the call take a marker it found held - makes this test
    /// fail, which is what keeps the race's coverage evidence from being a claim nothing checks.
    #[test]
    fn the_question_of_a_command_opening_a_clone_directory_says_what_it_asked_about() {
        let temp = TempDir::new().unwrap();
        let dir = temp.path().join(ARCHE_DIR);
        fs::create_dir_all(&dir).unwrap();
        let name = dir.join(CLONE_LEASE);

        // A directory no clone is filling: there is no marker, so there is nothing to ask about.
        assert_eq!(
            a_command_opening_the_directory(&dir).unwrap(),
            Asked::Nothing,
            "an ask about a directory with no marker was counted as an ask about a held one"
        );

        let lease = a_clone_lease_of(&dir);
        assert_eq!(
            a_command_opening_the_directory(&dir).unwrap(),
            Asked::AboutTheHold,
            "an ask that found the marker of a running clone was not counted as an ask about it"
        );
        assert!(
            name.is_file(),
            "the marker of a running clone was taken away"
        );
        lease.finish();

        // The marker of a clone that was killed: the call takes it down, which is the other half of
        // the rule and no evidence about the window this race is about.
        fs::write(&name, b"").unwrap();
        assert_eq!(
            a_command_opening_the_directory(&dir).unwrap(),
            Asked::Nothing,
            "a leftover marker the call was right to take down was counted as an ask about a held one"
        );
        assert!(!name.exists(), "a leftover marker was left behind");

        // And the answers no correct call gives, built by hand: a marker of a running clone that the
        // call took away, and a marker that cannot be asked about at all. A call that found a marker
        // with nobody holding it and left it held is not one of them - that is a clone starting in a
        // directory a killed clone left, taking the leftover over, and a name published by a running
        // clone never looks like that ([`take_lock_file`] puts the lock on it first).
        assert_eq!(
            OpeningOfACloneDirectory {
                found: Some(LeaseState::Free),
                left: Some(LeaseState::Held),
            }
            .said()
            .unwrap(),
            Asked::Nothing,
            "a clone taking over the leftover of a killed clone was reported as a rule seen broken"
        );
        let error = OpeningOfACloneDirectory {
            found: Some(LeaseState::Held),
            left: None,
        }
        .said()
        .expect_err("a marker of a running clone taken away was reported as coverage");
        assert!(
            format!("{error:#}").contains("running clone"),
            "the ask failed for another reason: {error:#}"
        );
        assert_eq!(
            OpeningOfACloneDirectory {
                found: Some(LeaseState::Unknown),
                left: Some(LeaseState::Held),
            }
            .said()
            .unwrap(),
            Asked::CouldNotAsk("the marker of a clone could not be asked about".to_string()),
            "a marker that could not be asked about was reported as a rule that was seen broken"
        );
    }

    /// A clone's `clone.lock` is published the same way, and the same window is what
    /// [`forget_clone_leftover`] - what every command that opens a directory does to a marker nobody
    /// holds - asks about: a marker that is there with nobody holding it is the marker of a clone
    /// that is gone, and the call takes it down. On the marker of a clone that is still filling the
    /// directory, that removes a live clone's marker, and a rerun then takes the branches, commits,
    /// index and worktree built since with it.
    ///
    /// The round is published once the marker is taken, not before it: a round is the window in
    /// which this thread holds the marker, and an ask is evidence about it only while it is in force,
    /// so a round published for a take that has not happened yet would stand for a hold the test does
    /// not have - and would have to be given back holding nothing whenever the take is refused, which
    /// the harness reads as a round no ask was about. The window between the marker's appearance and
    /// its lock is inside `CloneLease::take`, and no ask of this race can be about it (below), so
    /// there is nothing here for the round to be published early for.
    ///
    /// What an ask can see of that window is the look, not the removal: the two sides publish and
    /// collect under `tmp/leases.lock`, so a call that looks while the marker is being published
    /// waits for the take to finish and then finds the marker held. A marker found with nobody
    /// holding it is therefore not the name of a clone that is still filling the directory - a name
    /// appears with its lock on it - but the leftover of a clone that is gone, which the call takes
    /// down or a clone starting here takes over, and the ask counts that as nothing
    /// ([`OpeningOfACloneDirectory::said`]). What the look does report is the other direction: a
    /// marker that was held as the call looked and is gone after it, the marker of a running clone
    /// taken away - reported, not counted as the coverage this race is for.
    ///
    /// A marker an ask found held is the marker of this round: the only other holder here is the
    /// competitor itself, which takes a marker nobody holds inside the call it asks with and finishes
    /// it there ([`forget_clone_leftover`]), so the read that ask makes before the call and the one
    /// it makes after are on the two sides of its own hold. That is why the round is published only
    /// once the marker is this thread's and given back before the marker is finished: a take the
    /// competitor refuses is retried outside any round, so no round of this test ever stands for a
    /// hold it does not have.
    ///
    /// The competitor asks for as long as the markers are published, not for a budget of its own:
    /// one that runs out before this loop ends leaves the rest of the rounds to a sequential take,
    /// which is the shape this test replaced. The clone finishes inside `Round::end`
    /// ([`CloneLease::finish`]), so an ask counted in a round was one about a marker this thread
    /// still held, and no marker of a clone that looks killed is left for the rounds after it.
    #[test]
    fn a_clone_marker_being_published_is_never_taken_away() {
        let temp = TempDir::new().unwrap();
        let dir = temp.path().join(ARCHE_DIR);
        fs::create_dir_all(&dir).unwrap();
        let name = dir.join(CLONE_LEASE);
        let rounds = 400;
        let mut racers = Racers::new();
        racers.spawn(
            "a command opening the directory",
            a_command_opening_the_directory,
        );
        racers.start();
        // The overlap is what this test is for: the marker of every round is held until the
        // competitor has opened the directory in that round, so a run which scheduled the two sides
        // apart fails as "not covered" at the round it missed. The bound is that round's, not the
        // test's: an earlier round's ask cannot cut the wait on a later one short.
        let waited_for = Duration::from_secs(5);
        let mut taken = 0;
        while taken < rounds {
            // The marker this round is about, taken before the round is published: a round is the
            // window in which this thread holds the marker, so it is published only once a take has
            // answered with it - a round published for a take that has not happened yet would stand
            // for a hold the test does not have. The stretch before the marker exists is not what
            // this test is for: the window between its appearance and its lock is inside the take,
            // and the state-only reader of
            // `util::tests::a_name_being_published_is_never_read_as_a_name_nobody_holds` is the one
            // that can meet it, while an ask of this race that gets there first finds nothing to ask
            // about ([`Asked`]).
            let mut attempts = 0;
            let lease = loop {
                attempts += 1;
                assert!(
                    attempts <= 10_000,
                    "no clone of {attempts} got the marker past the competitor in round {taken}"
                );
                match CloneLease::take(&dir) {
                    Ok(Take::Taken(lease)) => break lease,
                    // A competitor holds the marker: the answer a clone racing one is given, and
                    // the one case this round retries.
                    Ok(Take::HeldByAnotherHolder) => continue,
                    // A marker that could not be asked about is no competitor - the take says so
                    // itself ([`Take`]) - and reporting it as one would send the reader of this
                    // failure at the scheduler instead of at the directory, after 10,000 takes that
                    // could never be answered.
                    Ok(Take::CouldNotAsk) => panic!(
                        "the clone marker at {} could not be asked about, so no take of round {taken} \
                     was refused by a competitor",
                        name.display()
                    ),
                    Err(error) => panic!("taking a free clone marker failed: {error:#}"),
                }
            };
            // The round this test is about, published once the marker is this thread's: every ask
            // counted for it is one about a marker the test holds.
            let held_by_round = racers.round(&dir);
            let covered = held_by_round.wait_for_a_covered_ask(waited_for);
            // Read while this round is still in force, so this is the state the asks of this round
            // saw.
            assert_a_held_name_is_never_read_as_gone(&name, "a clone's marker");
            // The marker is given back inside the end of the round: an ask counted there was one
            // about a marker this thread still held. A clone finishes by taking its marker down
            // ([`CloneLease::finish`]); one that is dropped leaves the marker of a clone that looks
            // killed, and that leftover - not this clone - would be what the asks of the next round
            // find in the directory.
            held_by_round.end(|| lease.finish());
            if !covered {
                break;
            }
            taken += 1;
        }
        racers.finish().report();
    }

    /// What a clone reading a directory as its killed predecessor's leftover observed: what the
    /// directory's claim said about its holder as this ask found it, and what [`clone_leftover`]
    /// answered.
    struct AskOfALeftover {
        /// The claim as this ask found it.
        claim: LeaseState,
        /// Whether the directory was handed over as a leftover. The takeover is dropped with this
        /// value, so an ask that took one gives the directory back before its round ends.
        handed_over: bool,
    }

    impl AskOfALeftover {
        /// Ask as a clone's rerun does: read the claim, then ask whether the directory is a
        /// leftover, in that order and in one call.
        fn ask(dir: &Path) -> Result<Self> {
            let claim = Lease::state(&dir.join(INITIALISATION_LEASE));
            Ok(Self {
                claim,
                handed_over: clone_leftover(dir)?.is_some(),
            })
        }

        /// What this observation is worth: whether it was an ask about the claim the test held, an
        /// ask about nothing, an ask that could not be made, or the rule this race is about seen
        /// broken.
        ///
        /// The rule is one direction: a directory whose claim has a holder is somebody's build, and
        /// an answer that hands it over as a leftover is a removal of what that build is writing.
        /// The other direction - nobody holding the claim, and the directory handed over - is the
        /// leftover the call is for; it is an ask about no round's hold, and counts as nothing. The
        /// ask that saw the rule broken reports it rather than counting itself as the coverage that
        /// says the two sides met.
        fn said(&self) -> Result<Asked> {
            match (self.claim, self.handed_over) {
                // The claim could not be asked about: neither a rule broken nor an ask about
                // anything, and the reader of the report is sent to the directory rather than here.
                (LeaseState::Unknown, _) => Ok(Asked::CouldNotAsk(
                    "the claim of an initialisation could not be asked about".to_string(),
                )),
                // A directory an initialisation is filling, handed to a clone as its leftover: the
                // removal the answer is for deletes the `.arche` that initialisation is building.
                (LeaseState::Held, true) => Err(anyhow::anyhow!(
                    "the directory of a live initialisation was handed to a clone as its leftover"
                )),
                // The claim held as this ask looked, and nothing handed over: the answer a clone is
                // given about a directory somebody is filling, and the one this race counts.
                (LeaseState::Held, false) => Ok(Asked::AboutTheHold),
                // Nothing to ask about: this round's claim was not taken yet, or no directory is
                // there to ask about - and a takeover of a directory nobody holds is what this
                // call is for, not evidence about a round.
                (_, _) => Ok(Asked::Nothing),
            }
        }
    }

    /// What a clone's rerun asks of the directory it is about to build in: is this the leftover of
    /// a killed clone, or somebody's build? The two reads are one observation
    /// ([`AskOfALeftover`]), and what it is worth is [`AskOfALeftover::said`].
    fn a_clone_reading_the_directory_as_its_leftover(dir: &Path) -> Result<Asked> {
        let observed = match AskOfALeftover::ask(dir) {
            Ok(observed) => observed,
            // The directory could not be looked at or written at all: not a rule seen broken.
            Err(error) => return Ok(Asked::CouldNotAsk(format!("{error:#}"))),
        };
        observed.said()
    }

    /// The question of a clone reading a directory as its leftover, asked of a directory instead of
    /// a race: the answers it has to tell apart, and the one it reports rather than counts.
    /// Counting the ask that had nothing to ask about - or swallowing the takeover of a directory an
    /// initialisation is filling - makes this test fail, which is what keeps the race's coverage
    /// evidence from being a claim nothing checks.
    #[test]
    fn the_question_of_a_clone_reading_a_leftover_says_what_it_asked_about() {
        let error = AskOfALeftover {
            claim: LeaseState::Held,
            handed_over: true,
        }
        .said()
        .expect_err("a directory an initialisation is filling was reported as coverage");
        assert!(
            format!("{error:#}").contains("handed to a clone as its leftover"),
            "the ask failed for another reason: {error:#}"
        );
        assert_eq!(
            AskOfALeftover {
                claim: LeaseState::Held,
                handed_over: false,
            }
            .said()
            .unwrap(),
            Asked::AboutTheHold,
            "an ask that was refused a directory somebody is filling was not counted as one about it"
        );
        assert_eq!(
            AskOfALeftover {
                claim: LeaseState::Free,
                handed_over: true,
            }
            .said()
            .unwrap(),
            Asked::Nothing,
            "a takeover of a directory nobody holds was counted as an ask about a held claim"
        );
        assert_eq!(
            AskOfALeftover {
                claim: LeaseState::Unknown,
                handed_over: false,
            }
            .said()
            .unwrap(),
            Asked::CouldNotAsk(
                "the claim of an initialisation could not be asked about".to_string()
            ),
            "a claim that could not be asked about was reported as a rule that was seen broken"
        );
    }

    /// A directory's claim is what says somebody is filling it, so it is what a clone's leftover has
    /// to be taken back with: the marker a killed clone leaves is free for as long as the build that
    /// took the directory over runs, and a [`clone_leftover`] that answered on the marker alone
    /// handed that directory to a removal - the build went on writing into an `.arche` that was
    /// being emptied, and the claim its owner held was deleted by the same removal.
    ///
    /// Each round claims a directory of its own: giving a claim back removes the directory, and a
    /// directory that comes back carries a new `tmp/leases.lock`, so a shared one would let the two
    /// sides publish on behalf of two different lock files.
    ///
    /// The two sides are serialised by that lock - both take the directory's claim under it - so the
    /// regression this race fails on is a takeover that reads the marker and never takes the claim.
    /// The evidence that they met is a competitor's call made while this thread said the claim was
    /// what its round held ([`Racers::round`]), and the round is given back by `Round::end`: a
    /// takeover one competitor reads is dropped with the observation that read it, so "the claim was
    /// held" and "the directory was handed over as a leftover" are two observations of one round
    /// ([`a_clone_reading_the_directory_as_its_leftover`]).
    ///
    /// A takeover takes the directory's use, then the names of the directory (the marker among
    /// them), and then the claim, all as one question ([`clone_leftover`]), so one competitor can be
    /// refused by another before either of them asks the claim. That answer is the one a held claim
    /// earns - nothing is handed over, and the claim was held as this ask read it - which is why the
    /// ask reads the claim beside the answer: the round's hold is what the reading is about, and the
    /// removal a broken rule would do is what the answer would show.
    #[test]
    fn a_directory_being_filled_is_never_read_as_a_leftover() {
        let temp = TempDir::new().unwrap();
        let rounds = 200;
        let contenders = 3;
        let mut racers = Racers::new();
        for _ in 0..contenders {
            racers.spawn(
                "a clone reading a directory as its leftover",
                a_clone_reading_the_directory_as_its_leftover,
            );
        }
        racers.start();
        // The overlap is what this test is for: every round's claim is held until a competitor has
        // asked about it, so a run which scheduled the two sides apart fails as "not covered" at the
        // round it missed instead of passing without ever having raced anything.
        let waited_for = Duration::from_secs(5);
        for round in 0..rounds {
            let root = temp.path().join(format!("round-{round}"));
            let dir = root.join(ARCHE_DIR);
            fs::create_dir_all(&dir).unwrap();
            // What a kill between a clone's claim and its build leaves: the marker, with nobody
            // holding it, in the directory this round's build fills.
            fs::write(dir.join(CLONE_LEASE), b"").unwrap();
            let name = dir.join(INITIALISATION_LEASE);
            // The claim this round is about, taken before the round is published: a round is the
            // window in which this thread holds the claim, and an ask about it is evidence only
            // while it is in force, so a round published for a claim that is not taken yet would
            // stand for a hold the test does not have - a competitor that took the claim first is
            // why the take is retried here rather than inside the round.
            let mut attempts = 0;
            let claim = loop {
                attempts += 1;
                assert!(
                    attempts <= 10_000,
                    "no claim got past the competitors in round {round}"
                );
                match Lease::take_said_apart(&name, &dir.join("tmp")) {
                    Ok(Take::Taken(claim)) => break claim,
                    // A competitor holds the claim: the answer a second take is given while it is
                    // held, and the one case this loop retries.
                    Ok(Take::HeldByAnotherHolder) => continue,
                    // A claim that could not be asked about is no competitor - the take says so
                    // itself ([`Take`]) - and reporting it as one would send the reader of this
                    // failure at the scheduler instead of at the directory.
                    Ok(Take::CouldNotAsk) => panic!(
                        "the claim at {} could not be asked about, so no take of round {round} was \
                     refused by a competitor",
                        name.display()
                    ),
                    Err(error) => panic!("taking a free claim failed: {error:#}"),
                }
            };
            // The round this test is about, published once the claim is this thread's: every ask
            // counted for it is one about a claim the test holds.
            let held_by_round = racers.round(&dir);
            let covered = held_by_round.wait_for_a_covered_ask(waited_for);
            // Read while this round is still in force, so this is the state the asks of this round
            // saw: a claim handed out again leaves the name of the claim this thread holds
            // elsewhere.
            assert_a_held_name_is_never_read_as_gone(&name, "a claim");
            // The claim is given back inside the end of the round: an ask counted there was one
            // about a claim this thread still had.
            held_by_round.end(|| drop(claim));
            if !covered {
                break;
            }
        }
        racers.finish().report();
    }
}
