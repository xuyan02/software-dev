//! What the two leases a directory's lifecycle is made of have to keep true: the claim's
//! `init.lock` ([`crate::lifecycle::Initialisation`]) and a clone's `clone.lock`
//! ([`crate::lifecycle::CloneLease`]), with what every command and rerun asks of them
//! ([`crate::lifecycle::forget_clone_leftover`], [`crate::lifecycle::clone_leftover`]).
//!
//! They are here and not next to the repository that calls them (`crate::object::repo`)
//! because the rule each one pins is the lifecycle's: a name is published with its lock on it,
//! so a name nobody holds is its holder's leftover and never a holder between two steps.
//!
//! The races are not here: a test that runs two sides against each other asks its question of a
//! directory through a function of its own, and the question, the ask and the race that uses it
//! are one subject - the evidence of a race - so they live with the harness that runs them
//! (`crate::race::lifecycle`). This file is what a change to the lifecycle rules has to keep
//! true; that one is what a change to a race has to keep true.

use std::fs;
use std::path::{Path, PathBuf};

use tempfile::TempDir;

use crate::lifecycle::claim::{INITIALISATION_LEASE, Initialisation, Occupancy, occupancy};
use crate::lifecycle::clone::{CLONE_FINISHED, CLONE_LEASE, CloneLease, says_finished};
use crate::lifecycle::removal::{
    TAKEN_BACK_MARK, TAKEN_BACK_MARK_CONTENT, TAKEN_BACK_PREFIX, a_name_of_its_own,
    take_the_directory_away,
};
use crate::lifecycle::{
    ClaimOfADirectory, clone_leftover, forget_clone_leftover, sweep_taken_back,
    take_back_a_build_nobody_is_using,
};
use crate::object::repo::ARCHE_DIR;
use crate::object::repo::Repository;
use crate::util::{Lease, LeaseState, Take, UseOfADirectory};

/// The marker of `dir` as a clone lease of this test's own: [`CloneLease::take`] says which
/// of the three things a marker is ([`Take`]), and a directory this test just made holds the
/// one of them that is nobody's.
pub(crate) fn a_clone_lease_of(dir: &Path) -> CloneLease {
    match CloneLease::take(dir).expect("the marker could not be taken") {
        Take::Taken(lease) => lease,
        Take::HeldByAnotherHolder => panic!("the marker of a fresh directory was held"),
        Take::CouldNotAsk => panic!("the marker of a fresh directory could not be asked about"),
    }
}

/// The inode behind a path: a lease name is published by *replacing* the name with a new
/// file ([`take_lock_file`](crate::util::take_lock_file)), so a name that still names the same
/// inode is a name no take of this crate took over - and one that names another inode is a
/// name that was taken over or published over.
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
/// What a takeover comes back with is the directory's claim
/// ([`CloneLeftover`](crate::lifecycle::clone::CloneLeftover)), so the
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

/// A `.arche` that names a directory rather than being one is not a claim, and filling it
/// would write into whatever it names: `create_dir` answers `AlreadyExists` for a link to a
/// directory, so the question a claim asks about the name is the only place the difference
/// can be read ([`crate::lifecycle::claim::is_claim`]). The directory the link names is
/// outside the root this initialisation was pointed at, and a build that filled it would
/// rename over its names, publish a repository there, and collect - from a root it does not
/// belong to - whatever that `gc` decided the repository no longer names.
#[test]
fn a_claim_does_not_fill_a_directory_its_name_is_a_link_to() {
    let temp = TempDir::new().unwrap();
    let root = temp.path().join("root");
    fs::create_dir(&root).unwrap();
    let elsewhere = temp.path().join("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();
    fs::write(elsewhere.join("notes.txt"), b"somebody else's work").unwrap();
    std::os::unix::fs::symlink(&elsewhere, root.join(ARCHE_DIR)).unwrap();

    assert_eq!(
        occupancy(&root.join(ARCHE_DIR)),
        Occupancy::Damaged,
        "a link to a directory was read as a claim of this root"
    );
    assert!(!crate::lifecycle::claim::is_claim(&root.join(ARCHE_DIR)));
    assert!(
        matches!(
            Initialisation::claim(&root).unwrap(),
            ClaimOfADirectory::NotAClaim
        ),
        "an initialisation claimed a directory its name is a link to"
    );
    assert!(
        !elsewhere.join("config").exists() && !elsewhere.join(INITIALISATION_LEASE).exists(),
        "a claim wrote into the directory the link named"
    );
}

/// A directory that holds a name this tool never writes is not a claim, however empty of a
/// repository it looks: what a build publishes renames over the names it writes, so filling
/// one of somebody else's directories in place would overwrite that tool's file with
/// `config`, `HEAD` or a ref, and its `gc` would then collect what is left among "objects the
/// repository does not name".
#[test]
fn a_claim_does_not_fill_a_directory_of_somebody_elses_names() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    let dir = root.join(ARCHE_DIR);
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("notes.txt"), b"not this tool's name").unwrap();

    assert_eq!(
        occupancy(&dir),
        Occupancy::Damaged,
        "a directory of somebody else's names was read as a claim"
    );
    assert!(
        matches!(
            Initialisation::claim(root).unwrap(),
            ClaimOfADirectory::NotAClaim
        ),
        "an initialisation filled a directory that holds names which are not its own"
    );
    assert_eq!(
        fs::read(dir.join("notes.txt")).unwrap(),
        b"not this tool's name",
        "a refused claim changed the directory it refused"
    );
}
