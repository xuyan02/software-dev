use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Result;

use super::claim::INITIALISATION_LEASE;
use super::removal::take_the_directory_away;
use crate::util::{
    FileLock, Lease, LeaseState, Take, UseOfADirectory, lock_lease_names, take_lock_file,
};

/// Name of the lease a clone holds on the repository it fills, for the whole clone.
///
/// [`crate::lifecycle::claim::Initialisation`]'s lease covers the build alone: a clone does its transfer, the
/// branches it completes and the refs it points after it, in a directory that already
/// holds a repository ([`crate::lifecycle::claim::Occupancy::Repository`]) and carries no `init.lock`, which is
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

/// The lease a clone holds on the `.arche` it fills, until the clone ends.
///
/// A clone builds its repository with [`crate::lifecycle::claim::Initialisation`] and then keeps working in it:
/// the transfer, the branches it completes and the refs it points come after the build
/// published the head ref, the index and the worktree, and they are the longest and
/// most killable part of a clone. What a kill there leaves is a directory
/// [`crate::lifecycle::claim::occupancy`] reads as a repository with no `init.lock`, which is exactly what a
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
/// else's: a build that fills it ([`crate::lifecycle::claim::Initialisation::fill`]), or any command that opens the
/// repository in it ([`crate::object::repo::Repository::open`] - `arche fetch`, `arche pull`,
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

/// The hold a directory a killed clone left is taken back under.
///
/// The marker alone is not a claim on a directory: it says a clone was there, and it is free from
/// the moment the clone's build ended, while a directory is filled by taking `init.lock`
/// ([`crate::lifecycle::claim::Initialisation::claim`]), which never looks at the marker. A caller that removed the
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
    /// holds is nobody else's ([`crate::lifecycle::claim::Initialisation::claim`]).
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
    /// under the name it was moved to, so a kill during it leaves a name [`crate::lifecycle::removal::sweep_taken_back`]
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
/// ([`crate::lifecycle::claim::Initialisation::claim`]).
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
pub(crate) fn says_finished(path: &Path) -> bool {
    fs::read(path).is_ok_and(|content| content == CLONE_FINISHED)
}
