use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::{Context, Result};

use crate::util::UseOfADirectory;

/// The prefix a removal gives the name of the whole `.arche` it empties.
///
/// A removal is two steps: the directory is renamed to a name of its own under this prefix, and that
/// name is then emptied ([`take_the_directory_away`]). What a kill in between leaves is such a name,
/// collected by [`sweep_taken_back`] - and never a `.arche` that lost part of itself. That
/// distinction is the whole of the rule: a `.arche` is a repository, a claim a rerun may fill, or
/// damage ([`crate::lifecycle::claim::Occupancy`]), and only the middle one may be filled again - a tree emptied in place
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
pub(crate) const TAKEN_BACK_PREFIX: &str = ".arche-taken-back-";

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
pub(crate) const TAKEN_BACK_MARK: &str = ".arche-taken-away";

/// What a removal writes into a tree under [`TAKEN_BACK_MARK`]: nothing reads the words, they are what
/// a person who finds one of these trees is told about it.
pub(crate) const TAKEN_BACK_MARK_CONTENT: &[u8] =
    b"arche: this tree was moved away by a removal and is being emptied\n";

/// The name the removal in this process gives the `.arche` it moves away.
///
/// One name per removal, so two removals never meet on one: a removal that was killed leaves its
/// name for [`sweep_taken_back`], and the next removal must not be blocked by it.
pub(crate) fn a_name_of_its_own(root: &Path) -> PathBuf {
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
/// [`crate::lifecycle::claim::Occupancy::Damaged`], `claim` answers `already exists` about it, and the error a failed build
/// returns asks the caller to run the same command again.
///
/// A directory that cannot be marked or moved is a directory this removal did not take: the error says
/// so and nothing of the tree is removed, so what the caller finds is the left `.arche` with the names
/// it had, which is what says whether a rerun may fill it ([`crate::lifecycle::claim::Initialisation::take_back`],
/// [`crate::lifecycle::clone::CloneLeftover::take_back`]). The removal that moved the directory away and then failed to empty
/// the moved tree answers that error as well - the `.arche` is gone by then, and the name it was moved
/// to is what the next [`sweep_taken_back`] collects.
///
/// A move that answers `NotFound` is a tree that is not there any more, and that is the only thing it
/// can be: the name a tree is moved to is a name in the directory that holds the `.arche`, which is
/// there for as long as the `.arche` is (`TAKEN_BACK_PREFIX`). Nothing of such a tree was taken, which
/// is what the answer means - never the other way round, where a removal that moved nothing tells its
/// caller that the directory it left whole was emptied.
///
/// The caller holds the directory's use alone for the whole of this ([`crate::util::UseOfADirectory`]): a command
/// working in it, or a build filling it, is one the rename would take the directory out from under.
pub(crate) fn take_the_directory_away(dir: &Path) -> Result<()> {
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
/// Called where a `.arche` is claimed ([`crate::lifecycle::claim::Initialisation::claim`]) and where a root
/// that is not a repository is opened ([`crate::object::repo::Repository::open`], in the branch that refuses it - a removal that
/// was killed leaves no `.arche` at all, so an entry that refused a root with no `.arche` first would never
/// reach this), which are the two steps a rerun of the command that was killed takes: what a removal killed
/// half way left stops outliving the next command in the same directory. Opening a repository that has an
/// `.arche` does not sweep: that state is not one a removal leaves, and opening is the step of every request
/// a server answers.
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

/// Take back the `.arche` a build made, unless a command is working in it.
///
/// What a clone that fails *after* its build succeeded removes: the repository it published is not
/// the clone the caller asked for, and every error of the steps that follow the build asks the
/// caller to run the clone again - which only works in a directory that holds no repository
/// (`arche-client`'s `CloneCleanup`).
///
/// The removal is the directory's use alone ([`crate::util::UseOfADirectory`]): a command that opened the
/// repository this build published - an `arche fetch`, an `arche status`, a rerun reading it as
/// somebody's repository - is working in it, and the repository it is writing into is not the
/// failed build's to delete. `Ok(false)` is that answer: nothing was removed, the directory stays
/// what it is, and the rerun that follows takes it back when the command is done
/// ([`crate::lifecycle::clone::clone_leftover`]). A build filling the directory is one of its users as well
/// ([`crate::lifecycle::claim::Initialisation::claim`]), so the `.arche` another initialisation is building right now is not
/// taken back either - and the removal moves the whole tree away under that use
/// ([`take_the_directory_away`]), so it is the use and not the `init.lock` inside it that covers the
/// whole of it.
///
/// What a build that fails *inside* its own build leaves is not this call's: the claim it holds
/// removes it ([`crate::lifecycle::claim::Initialisation`]).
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
