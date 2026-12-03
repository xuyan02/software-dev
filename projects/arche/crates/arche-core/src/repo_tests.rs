use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::Duration;

use tempfile::TempDir;

use super::*;
use crate::lifecycle::{
    CLONE_FINISHED, CLONE_LEASE, CloneLease, INITIALISATION_LEASE, Initialisation, clone_leftover,
    forget_clone_leftover, is_claim,
};
use crate::pack::PackRecord;
use crate::race::{Asked, Racers};
use crate::util::{Lease, LeaseState, assert_a_held_name_is_never_read_as_gone, fanout_path};

#[test]
fn init_creates_roots_and_commit() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let commit = repo.head().unwrap();
    assert_eq!(commit.message, "init");
    assert!(repo.find_by_qname("technical").is_ok());
    assert!(repo.find_by_qname("requirement").is_ok());
    assert!(repo.find_by_qname("concept").is_ok());
}

/// A record set written by an earlier version kept one lease file for all of its operations.
/// This version reads nothing from it, so opening the repository takes the name away - which
/// is the only moment a repository nobody writes to would lose it.
#[test]
fn opening_a_repository_removes_the_lease_file_an_earlier_version_shared() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let legacy = repo.dir().join("records.pass");
    fs::write(&legacy, b"").unwrap();
    drop(repo);

    let reopened = Repository::open(temp.path()).unwrap();
    assert!(
        !reopened.dir().join("records.pass").exists(),
        "the lease file an earlier version shared outlived the open"
    );
}

/// The two answers a caller that has to undo a failed initialisation needs apart:
/// "this call made the directory" and "somebody else did", from one atomic step.
#[test]
fn a_claim_on_a_directory_that_holds_a_repository_is_not_the_one_that_makes_it() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init_claiming(temp.path(), None)
        .unwrap()
        .unwrap();
    repo.create_technical_system("kept").unwrap();
    repo.add_all().unwrap();
    let kept = repo.commit_index("kept", false).unwrap();

    // The directory is there, so no second call may think it made it - and the
    // repository the first call built stays exactly as it is.
    assert!(
        Repository::init_claiming(temp.path(), None)
            .unwrap()
            .is_none(),
        "a second claim reported that it made a directory that was already there"
    );
    let reopened = Repository::open(temp.path()).unwrap();
    assert_eq!(reopened.head_commit().unwrap(), kept);
    assert_eq!(
        reopened.current_branch().unwrap(),
        repo.current_branch().unwrap()
    );

    // `init_with_source` keeps answering the same way for its callers.
    let error = Repository::init(temp.path()).unwrap_err();
    assert!(
        format!("{error:#}").contains("already exists"),
        "a second init failed for another reason: {error:#}"
    );
}

/// A claim that could not be filled is taken back: the error an initialisation
/// returns asks the caller to run it again, and a rerun is answered `already
/// exists` by the directory the failed one left, which `Repository::open` then
/// accepts as a repository - nothing tells it apart from a finished one.
#[test]
fn an_initialisation_that_fails_after_its_claim_takes_the_directory_back() {
    let temp = TempDir::new().unwrap();
    let claim = Initialisation::claim(temp.path()).unwrap().unwrap();
    // Make a step after the claim fail: the skeleton cannot be built around a
    // record that is a file where its store directory belongs.
    fs::write(claim.dir().join("objects"), b"").unwrap();
    let error = claim.fill(temp.path(), None).unwrap_err();
    assert!(
        format!("{error:#}").contains("objects"),
        "the initialisation failed for another reason: {error:#}"
    );
    assert!(
        !temp.path().join(ARCHE_DIR).exists(),
        "a failed initialisation left the repository directory it made behind"
    );
    // The rerun its error asks for works, instead of answering already exists.
    assert!(Repository::init(temp.path()).is_ok());
}

/// The same for the last step of the build: the bootstrap commit is written after
/// the skeleton, and a failure there has the same leftover to take back.
#[test]
fn an_initialisation_that_fails_to_bootstrap_takes_the_directory_back() {
    let temp = TempDir::new().unwrap();
    let claim = Initialisation::claim(temp.path()).unwrap().unwrap();
    // `config` is published by a rename, which cannot land on a directory.
    fs::create_dir(claim.dir().join("config")).unwrap();
    let error = claim.fill(temp.path(), None).unwrap_err();
    assert!(
        format!("{error:#}").contains("config"),
        "the initialisation failed for another reason: {error:#}"
    );
    assert!(
        !temp.path().join(ARCHE_DIR).exists(),
        "a failed initialisation left the repository directory it made behind"
    );
    assert!(Repository::init(temp.path()).is_ok());
}

/// The failure path above is the one the guard sees. An initialisation killed
/// between its claim and its bootstrap commit never reaches that path: the
/// `.arche` it made stays, its lease is released by the kernel, and no head is
/// ever written. That leftover is nobody's repository, so the rerun fills it
/// instead of answering `already exists` - and opening it says what it is
/// instead of failing on a head that was never there.
#[test]
fn an_initialisation_that_was_killed_is_filled_by_the_rerun() {
    let temp = TempDir::new().unwrap();
    let dir = temp.path().join(ARCHE_DIR);
    // What a killed `arche init` leaves after its claim: the directory with the
    // skeleton it was building, the lease file it held (free again), and no head.
    for child in ["objects", "symbols", "commits", "refs/heads", "tmp"] {
        fs::create_dir_all(dir.join(child)).unwrap();
    }
    fs::write(dir.join(INITIALISATION_LEASE), b"").unwrap();

    let error = Repository::open(temp.path()).expect_err("a claim was opened as a repository");
    assert!(
        format!("{error:#}").contains("never finished"),
        "an unfinished initialisation was reported as something else: {error:#}"
    );

    let repo = Repository::init(temp.path()).expect("the rerun the leftover asks for");
    assert!(repo.head_commit().is_ok(), "the rerun left no head");
    assert!(
        !dir.join(INITIALISATION_LEASE).exists(),
        "a finished initialisation left its lease behind"
    );
    assert!(Repository::open(temp.path()).is_ok());

    // The same leftover as an initialisation killed between `create_dir` and its
    // lease: no lease file, still no head. It is filled the same way.
    let temp = TempDir::new().unwrap();
    fs::create_dir(temp.path().join(ARCHE_DIR)).unwrap();
    assert!(Repository::init(temp.path()).is_ok());
}

/// The window a claim has to cover does not end at the bootstrap commit:
/// `bootstrap` publishes that commit first and the two snapshot tables after it,
/// so a kill in between leaves a directory holding a head ref, the objects the
/// commit names and no tables. It is still a claim - the build takes its lease
/// down only after the tables - so the rerun fills it instead of answering
/// `already exists`, and opening it says what it is instead of reading the
/// missing tables as an empty repository.
#[test]
fn a_claim_killed_after_the_bootstrap_commit_is_filled_by_the_rerun() {
    let temp = TempDir::new().unwrap();
    let dir = temp.path().join(ARCHE_DIR);
    let repo = Repository::init(temp.path()).unwrap();
    drop(repo);
    // What the kill leaves: the commit and its objects are published, the tables
    // are not, and the lease is still there with nobody holding it.
    fs::remove_file(dir.join("index")).unwrap();
    fs::remove_file(dir.join("worktree")).unwrap();
    fs::write(dir.join(INITIALISATION_LEASE), b"").unwrap();

    let error = Repository::open(temp.path()).expect_err("a half-published build was opened");
    assert!(
        format!("{error:#}").contains("never finished"),
        "the leftover of a half-published build was reported as something else: {error:#}"
    );

    let repo = Repository::init(temp.path()).expect("the rerun the leftover asks for");
    assert!(repo.head_commit().is_ok(), "the rerun left no head");
    assert!(
        !repo.index_snapshot().unwrap().is_empty(),
        "the rerun left the tables unpublished"
    );
    assert!(
        !dir.join(INITIALISATION_LEASE).exists(),
        "a finished initialisation left its lease behind"
    );
    assert!(Repository::open(temp.path()).is_ok());
}

/// `arche init` in a directory that already holds a repository is answered
/// `already exists` whatever state that repository is in, and it writes nothing to
/// find that out: a read-only checkout - the source of a local `arche clone`, a
/// shared mirror - has no lease to take and no `init.lock` to create, so a claim
/// that looked only after locking would answer with the lock file's error instead
/// of the repository's answer.
#[test]
fn a_repository_that_cannot_be_written_is_answered_already_exists() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    drop(repo);
    // What a lease this process cannot open looks like: the ordering is the point,
    // nothing may try to open it in a repository at all.
    fs::create_dir(temp.path().join(ARCHE_DIR).join(INITIALISATION_LEASE)).unwrap();

    let error = Repository::init(temp.path()).unwrap_err();
    assert!(
        format!("{error:#}").contains("already exists"),
        "a repository was not answered `already exists`: {error:#}"
    );
    assert!(
        !format!("{error:#}").contains("lock"),
        "a claim wrote into a repository it may not fill: {error:#}"
    );
    assert!(Repository::open(temp.path()).is_ok());
}

/// A claim another initialisation still holds is not taken over: the lease says
/// the directory has an owner, and that owner is filling it right now.
#[test]
fn a_claim_another_initialisation_holds_is_not_taken_over() {
    let temp = TempDir::new().unwrap();
    let dir = temp.path().join(ARCHE_DIR);
    fs::create_dir(&dir).unwrap();
    let held = lock_file(&dir.join(INITIALISATION_LEASE)).unwrap();
    assert!(
        Repository::init_claiming(temp.path(), None)
            .unwrap()
            .is_none(),
        "a claim took over a directory another initialisation is filling"
    );
    drop(held);
    assert!(
        Repository::init_claiming(temp.path(), None)
            .unwrap()
            .is_some(),
        "a claim did not take over the directory its owner gave up"
    );
}

/// A repository whose head ref is gone still has the tables its build published
/// and no lease: that is damage to a repository, not the leftover of a build, and
/// an initialisation that filled it would take its history with it.
#[test]
fn a_repository_whose_head_ref_is_gone_is_not_taken_over() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let branch = repo.current_branch().unwrap();
    drop(repo);
    fs::remove_file(temp.path().join(ARCHE_DIR).join("refs/heads").join(branch)).unwrap();

    assert!(
        Repository::init_claiming(temp.path(), None)
            .unwrap()
            .is_none(),
        "an initialisation took over a repository whose head ref is gone"
    );
    let error = Repository::init(temp.path()).unwrap_err();
    assert!(
        format!("{error:#}").contains("already exists"),
        "a second init failed for another reason: {error:#}"
    );
    assert!(
        Repository::open(temp.path()).is_ok(),
        "a repository that lost its head ref was reported as an unfinished initialisation"
    );
}

/// The lease a clone holds says whether the clone that made the directory finished, which
/// is an answer about that clone: once the directory is a repository somebody works in -
/// here the last thing a killed clone's directory is used for, opening it - the marker is
/// taken down and the next `clone_claiming` answers "already exists" instead of taking the
/// repository back as the killed clone's leftover.
#[test]
fn a_repository_that_was_used_after_a_killed_clone_is_not_its_leftover() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    repo.create_technical_system("kept").unwrap();
    repo.add_all().unwrap();
    let kept = repo.commit_index("kept", false).unwrap();
    drop(repo);
    let dir = temp.path().join(ARCHE_DIR);
    // What a clone killed in its transfer leaves: the repository its build published and
    // a lease nobody holds any more.
    fs::write(dir.join(CLONE_LEASE), b"").unwrap();
    assert!(
        clone_leftover(&dir).unwrap().is_some(),
        "the state a killed clone leaves was not read as one"
    );

    // Any command starts here.
    let used = Repository::open(temp.path()).unwrap();
    assert_eq!(used.head_commit().unwrap(), kept);
    assert!(
        !dir.join(CLONE_LEASE).exists(),
        "opening a repository left the marker that makes it a killed clone's leftover"
    );
    assert!(
        Repository::clone_claiming(temp.path(), None)
            .unwrap()
            .is_none(),
        "a rerun took back a repository that had been opened since the kill"
    );
    assert_eq!(
        Repository::open(temp.path())
            .unwrap()
            .head_commit()
            .unwrap(),
        kept,
        "the repository built after the kill went with the directory"
    );
}

/// A build that fills the claim of a clone killed before its bootstrap is the repository
/// that stays, so the clone's marker does not survive the build: a rerun must not read the
/// directory an `arche init` filled as that clone's leftover.
#[test]
fn a_build_that_fills_a_killed_clones_claim_takes_its_marker_down() {
    let temp = TempDir::new().unwrap();
    let dir = temp.path().join(ARCHE_DIR);
    fs::create_dir_all(&dir).unwrap();
    // A kill between the clone's claim and its bootstrap: both leases are free and nothing
    // is published yet.
    fs::write(dir.join(INITIALISATION_LEASE), b"").unwrap();
    fs::write(dir.join(CLONE_LEASE), b"").unwrap();

    // `arche init` takes the claim over and fills it.
    let filled = Repository::init_claiming(temp.path(), None)
        .unwrap()
        .expect("an initialisation did not take over the claim it was asked to fill");
    assert!(filled.head_commit().is_ok());
    assert!(
        !dir.join(CLONE_LEASE).exists(),
        "the marker of a killed clone outlived the build that filled its claim"
    );
    assert!(
        Repository::clone_claiming(temp.path(), None)
            .unwrap()
            .is_none(),
        "a rerun took back a repository an initialisation had just built"
    );
}

/// Only a marker no clone holds is taken down: the lease of a clone that is still running
/// is that clone's own answer, and taking it away would hand the directory to the next
/// clone while the first one is filling it.
#[test]
fn the_marker_of_a_running_clone_is_left_alone() {
    let temp = TempDir::new().unwrap();
    let dir = temp.path().join(ARCHE_DIR);
    fs::create_dir_all(&dir).unwrap();
    let lease = CloneLease::take(&dir).unwrap().expect("the lease was free");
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

    let lease = CloneLease::take(&dir).unwrap().expect("the lease was free");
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
    handed: Option<Lease>,
}

impl TakeOfAClaim {
    /// Ask as a second initialisation does: read the name, then take it, in that order and in
    /// one call.
    ///
    /// The two reads are one call so that no caller can take a name first and ask what was there
    /// after it, which would read every take of a held name as a name nobody held. Both are
    /// under the round this ask belongs to, which is what keeps the two about one round rather
    /// than about the two sides of a take that a competing round ended.
    fn ask(name: &Path, tmp: &Path) -> Result<Self> {
        let state = Lease::state(name);
        Ok(Self {
            state,
            handed: Lease::take(name, tmp)?,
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
        match (self.state, self.handed.is_some()) {
            // The name could not be asked about: neither a rule broken nor an ask about
            // anything, and the reader of the report is sent to the directory rather than here.
            (LeaseState::Unknown, _) => Ok(Asked::CouldNotAsk(
                "the claim of an initialisation could not be asked about".to_string(),
            )),
            (LeaseState::Held, true) => Err(anyhow::anyhow!(
                "the claim of a live initialisation was handed out again"
            )),
            // The name is somebody's, and its take was told so: the answer a second
            // initialisation has to be given while the claim is held, and the one this race
            // counts.
            (LeaseState::Held, false) => Ok(Asked::AboutTheHold),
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
    let claim = Lease::take(&name, &tmp)
        .unwrap()
        .expect("the claim was free");
    let handed_out = TakeOfAClaim {
        state: LeaseState::Held,
        handed: Some(claim),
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
            handed: None,
        }
        .said()
        .unwrap(),
        Asked::CouldNotAsk("the claim of an initialisation could not be asked about".to_string()),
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
                Ok(Some(claim)) => break claim,
                // A competitor holds the claim - the answer a second initialisation is given -
                // or the name cannot be asked about at all: `claim` answers both with `Ok(None)`
                // ([`take_lock_file`]), so the name is read back to tell them apart. Only a
                // holder is the competition this round retries.
                Ok(None) => match Lease::state(&name) {
                    // A competitor holds the claim: the answer a second initialisation is given
                    // while the claim is held, and the one case this round retries.
                    LeaseState::Held => continue,
                    // A name that could not be asked about is no competitor: `claim` folds it
                    // into the answer above, and reporting it as one would send the reader of
                    // this failure at the scheduler instead of at the directory.
                    LeaseState::Unknown => panic!(
                        "the claim at {} could not be asked about, so no claim of round {round} \
                         was refused by a competitor",
                        name.display()
                    ),
                    // The other `Ok(None)` of `claim`: a directory it will not fill as a claim.
                    // This round made its own directory and only leases are published in it, so
                    // the third answer cannot be this round's - and a directory that stopped
                    // being a claim is a finding of its own rather than one more attempt. What is
                    // left here is a name that changed hands between `claim`'s own look and this
                    // one, which the next claim decides.
                    LeaseState::Free => {
                        assert!(
                            is_claim(&dir),
                            "the directory of round {round} stopped being a claim, so no claim \
                             of this round could be taken"
                        );
                        continue;
                    }
                },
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
            (Some(LeaseState::Unknown), _) | (_, Some(LeaseState::Unknown)) => Ok(
                Asked::CouldNotAsk("the marker of a clone could not be asked about".to_string()),
            ),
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

    let lease = CloneLease::take(&dir)
        .unwrap()
        .expect("the marker was free");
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
                Ok(Some(lease)) => break lease,
                // A competitor holds the marker, or the name cannot be asked about at all:
                // `take_lock_file` folds the two into one answer, so the name is read back to
                // tell them apart. Only a holder is the competition this round retries.
                Ok(None) => match Lease::state(&name) {
                    // A competitor holds the marker - the answer a clone racing one is given - or
                    // the name changed hands between the take's own look and this one: the next
                    // take decides.
                    LeaseState::Held | LeaseState::Free => continue,
                    // A marker that could not be asked about is no competitor: reporting it as
                    // one would send the reader of this failure at the scheduler instead of at
                    // the directory, after 10,000 takes that could never be answered.
                    LeaseState::Unknown => panic!(
                        "the clone marker at {} could not be asked about, so no take of round \
                         {taken} was refused by a competitor",
                        name.display()
                    ),
                },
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

/// Opening a repository is a read, and the sweep it runs is maintenance: a
/// `tmp/` that cannot be swept - a read-only checkout, a shared mirror - must not
/// make every command fail. `gc` runs the same sweep and is where its failure is
/// reported.
#[test]
fn opening_a_repository_that_cannot_be_swept_still_opens_it() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let tmp = temp.path().join(ARCHE_DIR).join("tmp");
    drop(repo);
    // What a `tmp/` the sweep cannot lock looks like: `sweep.lock` is not a file
    // it can open.
    fs::remove_file(tmp.join("sweep.lock")).unwrap();
    fs::create_dir(tmp.join("sweep.lock")).unwrap();

    let reopened = Repository::open(temp.path())
        .expect("a repository whose tmp cannot be swept became unreadable");
    assert!(reopened.head_commit().is_ok());
    let error = reopened
        .gc()
        .expect_err("a sweep that cannot run was reported");
    assert!(
        format!("{error:#}").contains("sweep.lock"),
        "gc failed for another reason: {error:#}"
    );
}

#[test]
fn snapshot_reads_share_one_decode_until_the_file_changes() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let first = repo.worktree_snapshot().unwrap();
    assert!(Arc::ptr_eq(&first, &repo.worktree_snapshot().unwrap()));

    repo.create_requirement_story("shared").unwrap();
    let rewritten = repo.worktree_snapshot().unwrap();
    assert!(!Arc::ptr_eq(&first, &rewritten));
    assert!(
        rewritten
            .get(SymbolHash::of("requirement/story/shared"))
            .is_some()
    );
}

#[test]
fn snapshot_cache_sees_writes_from_other_handles() {
    let temp = TempDir::new().unwrap();
    let reader = Repository::init(temp.path()).unwrap();
    let technical = reader.find_by_qname("technical").unwrap();

    // A second handle stands in for another process that rewrites the
    // worktree snapshot; the reader must not keep serving its cached copy.
    let writer = Repository::open(temp.path()).unwrap();
    writer.create_requirement_story("cached").unwrap();
    drop(writer);

    assert!(reader.find_by_qname("requirement/story/cached").is_ok());
    assert_eq!(reader.find_by_qname("technical").unwrap(), technical);
}

/// Two requests that append to the same field are two read-modify-writes of
/// one table. The second one has to read the field with the first item in it,
/// instead of publishing the field it read before the first append: that
/// would drop the earlier item while both requests report success.
#[test]
fn concurrent_appends_to_one_field_keep_both_items() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    repo.create_requirement_story("order-story").unwrap();
    drop(repo);

    let root = temp.path().to_path_buf();
    let start = Arc::new(Barrier::new(3));
    let append = |text: &'static str| {
        let root = root.clone();
        let start = Arc::clone(&start);
        thread::spawn(move || {
            let repo = Repository::open(&root).unwrap();
            // Both requests have the repository open before either writes.
            start.wait();
            repo.doc_list_item_add("requirement/story/order-story", "requirement", text)
                .unwrap();
        })
    };
    let first = append("first");
    let second = append("second");
    start.wait();
    first.join().unwrap();
    second.join().unwrap();

    let repo = Repository::open(&root).unwrap();
    let hash = repo.find_by_qname("requirement/story/order-story").unwrap();
    let Object::RequirementStory(story) = repo.read(hash).unwrap() else {
        panic!("not a story");
    };
    let mut items = story.requirement().to_vec();
    items.sort();
    assert_eq!(
        items,
        ["first".to_owned(), "second".to_owned()],
        "the later request published the field it read before the earlier one"
    );
}

/// Two requests that add a module to the same system each create a module
/// entry and rewrite the parent system's module list. The second one has to
/// read the list with the first module in it, instead of publishing the list
/// it read: that would keep its own module entry in the table while no list
/// points at it - found by name, absent from every structure query, and
/// collected by `gc`.
#[test]
fn concurrent_module_creations_keep_both_modules() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    repo.create_technical_system("app").unwrap();
    drop(repo);

    let root = temp.path().to_path_buf();
    let start = Arc::new(Barrier::new(3));
    let create = |name: &'static str| {
        let root = root.clone();
        let start = Arc::clone(&start);
        thread::spawn(move || {
            let repo = Repository::open(&root).unwrap();
            start.wait();
            repo.create_technical_module("technical/app", name).unwrap();
        })
    };
    let first = create("first");
    let second = create("second");
    start.wait();
    first.join().unwrap();
    second.join().unwrap();

    let repo = Repository::open(&root).unwrap();
    let parent = repo.find_by_qname("technical/app").unwrap();
    let Object::TechnicalSystem(system) = repo.read(parent).unwrap() else {
        panic!("technical/app is not a system");
    };
    let modules = match repo.read(system.modules().get()).unwrap() {
        Object::ObjectList(list) => {
            let mut modules = list
                .items()
                .iter()
                .map(|item| repo.resolve(repo.read(*item).unwrap().qname()).unwrap())
                .collect::<Vec<_>>();
            modules.sort();
            modules
        }
        other => panic!("modules is {}", other.kind().name()),
    };
    assert_eq!(
        modules,
        [
            "technical/app/first".to_owned(),
            "technical/app/second".to_owned()
        ],
        "the parent system lists only the module the later request created"
    );
    assert!(repo.find_by_qname("technical/app/first").is_ok());
    assert!(repo.find_by_qname("technical/app/second").is_ok());
}

/// An operation saves the objects it creates before it publishes the entries
/// that point at them, and `gc` deletes every object no table or commit
/// mentions. The pass therefore has to wait for the operation: the bytes it
/// would delete cannot be recovered, and the entry that lands afterwards
/// points at nothing.
#[test]
fn gc_waits_for_an_operation_that_has_not_published_its_objects_yet() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    repo.create_requirement_story("order-story").unwrap();
    drop(repo);
    let root = temp.path().to_path_buf();

    let (saved_tx, saved) = mpsc::channel();
    let (publish_tx, publish) = mpsc::channel();
    let writer = {
        let root = root.clone();
        thread::spawn(move || {
            let repo = Repository::open(&root).unwrap();
            // What a rebase, a bootstrap or a transport does: hold collection
            // off, save the records, and publish the reference to them later.
            let _write = repo.write_guard().unwrap();
            let qname = repo.intern("requirement/story/draft").unwrap();
            let hash = repo
                .save_object(&Object::ObjectList(ObjectList {
                    qname,
                    name: repo.intern("draft").unwrap(),
                    parent: repo.intern("requirement/story").unwrap(),
                    items: Vec::new(),
                }))
                .unwrap();
            saved_tx.send(()).unwrap();
            publish.recv().unwrap();
            // Publishing the entry is a separate step; the object is on disk
            // and unreferenced until it lands.
            let mut edit = repo.editable_worktree_snapshot().unwrap();
            edit.insert(qname, hash);
            repo.write_snapshot(SnapshotName::Worktree, &edit).unwrap();
            hash
        })
    };
    saved.recv().unwrap();

    let collected = Arc::new(AtomicBool::new(false));
    let collector = {
        let root = root.clone();
        let collected = Arc::clone(&collected);
        thread::spawn(move || {
            let repo = Repository::open(&root).unwrap();
            let removed = repo.gc().unwrap();
            collected.store(true, Ordering::SeqCst);
            removed
        })
    };
    thread::sleep(Duration::from_millis(100));
    assert!(
        !collected.load(Ordering::SeqCst),
        "gc ran inside an operation that had saved but not published its object"
    );

    publish_tx.send(()).unwrap();
    let saved = writer.join().unwrap();
    collector.join().unwrap();

    let repo = Repository::open(&root).unwrap();
    assert_eq!(
        repo.find_by_qname("requirement/story/draft").unwrap(),
        saved,
        "the operation's entry is in the table"
    );
    repo.read(saved)
        .expect("the object the operation published is still on disk");
}

/// Replacing the whole worktree table is a producer as well: the publish
/// normalises the references in it and saves the objects it rewrote *before*
/// the table that points at them lands, so a collection pass must not run
/// inside that window either.
#[test]
fn replacing_the_worktree_table_waits_for_a_collection_pass() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    repo.create_requirement_story("order-story").unwrap();
    drop(repo);
    let root = temp.path().to_path_buf();

    let (held_tx, held) = mpsc::channel();
    let (release_tx, release) = mpsc::channel();
    let collector = {
        let root = root.clone();
        thread::spawn(move || {
            let repo = Repository::open(&root).unwrap();
            // What `gc` takes first.
            let _collection = repo.collection_guard().unwrap();
            held_tx.send(()).unwrap();
            release.recv().unwrap();
        })
    };
    held.recv().unwrap();

    let (published_tx, published) = mpsc::channel();
    let publisher = {
        let root = root.clone();
        thread::spawn(move || {
            let repo = Repository::open(&root).unwrap();
            let snapshot = repo.worktree_snapshot().unwrap();
            repo.write_snapshot(SnapshotName::Worktree, snapshot.as_ref())
                .unwrap();
            published_tx.send(()).unwrap();
        })
    };
    assert!(
        published.recv_timeout(Duration::from_millis(100)).is_err(),
        "the replace published while a collection pass held the lock"
    );

    release_tx.send(()).unwrap();
    published.recv_timeout(Duration::from_secs(10)).unwrap();
    publisher.join().unwrap();
    collector.join().unwrap();
}

/// The other side of the same lock: an object nothing points at is still
/// collected, so holding collection off never turns `gc` into a no-op.
#[test]
fn gc_removes_an_object_no_table_or_commit_points_at() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let qname = repo.intern("requirement/story/abandoned").unwrap();
    let abandoned = repo
        .save_object(&Object::ObjectList(ObjectList {
            qname,
            name: repo.intern("abandoned").unwrap(),
            parent: repo.intern("requirement/story").unwrap(),
            items: Vec::new(),
        }))
        .unwrap();
    assert!(repo.read(abandoned).is_ok());

    let removed = repo.gc().unwrap();
    assert_eq!(
        removed.objects, 1,
        "gc collected exactly the object no reference points at"
    );
    assert!(
        removed.symbols >= 2,
        "the qname and the name of the collected object are collected with it"
    );
    assert_eq!(removed.commits, 0, "nothing was committed here");
    assert!(repo.read(abandoned).is_err());
    assert!(repo.find_by_qname("requirement/story").is_ok());
    assert_eq!(
        repo.resolve(SymbolHash::of("requirement/story")).unwrap(),
        "requirement/story",
        "the names of what is still reachable are readable"
    );
}

/// A listing read while a collection pass is running names what is left, not what the
/// pass started from.
///
/// A transfer asks for a name, gets nothing, and asks for the listing again: the name it
/// lost is one the pass removed, so the second answer has to be the record set the pass
/// has produced so far. The version alone cannot say that - it moves once for the whole
/// pass, so a listing computed in the middle of it is keyed on the version the pass is
/// still at, and keeping it means every later read of the listing in that pass is served
/// the record set the pass has already left behind. A transfer then fails with "a fresh
/// listing still names it" instead of repairing itself, which is the invariant a `gc`
/// that may run next to a transfer rests on.
#[test]
fn a_listing_read_during_a_collection_pass_names_what_is_left() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let abandoned = |name: &str| {
        let qname = repo.intern(&format!("requirement/story/{name}")).unwrap();
        repo.save_object(&Object::ObjectList(ObjectList {
            qname,
            name: repo.intern(name).unwrap(),
            parent: repo.intern("requirement/story").unwrap(),
            items: Vec::new(),
        }))
        .unwrap()
    };
    let first = abandoned("first");
    let second = abandoned("second");
    let (first_name, second_name) = (
        relative_record("objects", first.0),
        relative_record("objects", second.0),
    );
    let listed = repo.all_record_listing().unwrap();
    assert!(listed.contains(&first_name) && listed.contains(&second_name));

    // The pass, up to the moment its first record is gone: this is the state a `gc` is
    // in while it deletes what no reference reaches, with its version already recorded and
    // its lease held for as long as the guard is.
    let pass = repo.write_guard().unwrap();
    repo.remove_record_file(&fanout_path(&repo.dir.join("objects"), first.0))
        .unwrap();
    let during = repo.all_record_listing().unwrap();
    assert!(
        !during.contains(&first_name),
        "a listing read while the pass runs named a record the pass has removed"
    );

    // A record the pass removes after a listing was computed in the middle of it: the
    // listing that is read next cannot be the one computed a moment ago.
    repo.remove_record_file(&fanout_path(&repo.dir.join("objects"), second.0))
        .unwrap();
    let during_again = repo.all_record_listing().unwrap();
    assert!(
        !during_again.contains(&second_name),
        "a listing was answered with a record set the pass had already left behind"
    );
    drop(pass);

    // The pass is over: the records are still gone, and the answer is the one the
    // transfers of the settled repository get.
    let after = repo.all_record_listing().unwrap();
    assert!(!after.contains(&first_name) && !after.contains(&second_name));
    assert!(repo.read(first).is_err() && repo.read(second).is_err());
}

/// A repository written by an older version converges to the cacheable
/// format on the first read, so a checkout that is only ever queried stops
/// decoding the whole table on every lookup.
#[test]
fn legacy_snapshot_is_upgraded_by_a_read() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let path = repo.dir.join("worktree");
    let snapshot = repo.worktree_snapshot().unwrap().as_ref().clone();

    let mut legacy = b"IDX2".to_vec();
    legacy.push(2);
    legacy.extend_from_slice(&(snapshot.entries().len() as u32).to_le_bytes());
    for (qname, hash) in snapshot.entries() {
        legacy.extend_from_slice(qname.0.as_bytes());
        legacy.extend_from_slice(hash.0.as_bytes());
    }
    write_atomic(&path, &legacy, &repo.tmp).unwrap();
    drop(repo);

    let reopened = Repository::open(temp.path()).unwrap();
    assert!(reopened.find_by_qname("technical").is_ok());
    assert_eq!(&fs::read(&path).unwrap()[..4], b"IDX3");
    assert!(reopened.find_by_qname("technical").is_ok());
}

#[test]
fn source_fetch_uses_a_normal_git_directory() {
    let source = TempDir::new().unwrap();
    let git = |args: &[&str]| {
        let status = Command::new("git")
            .arg("-C")
            .arg(source.path())
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    };
    git(&["init", "--quiet"]);
    git(&["config", "user.email", "test@example.com"]);
    git(&["config", "user.name", "Tester"]);
    fs::write(source.path().join("README.md"), "source\n").unwrap();
    git(&["add", "README.md"]);
    git(&["commit", "-q", "-m", "initial"]);

    let workspace = TempDir::new().unwrap();
    let repo = Repository::init(workspace.path()).unwrap();
    repo.set_source_url(source.path().to_str().unwrap())
        .unwrap();
    drop(repo);
    let repo = Repository::open(workspace.path()).unwrap();
    repo.source_fetch().unwrap();

    assert!(workspace.path().join(".git").is_dir());
    assert!(!workspace.path().join(".arche/source.git").exists());
    assert_eq!(
        fs::read_to_string(workspace.path().join("README.md")).unwrap(),
        "source\n"
    );
    let ignore = fs::read_to_string(workspace.path().join(".gitignore")).unwrap();
    assert!(ignore.lines().any(|line| line.trim() == ".arche/"));
    repo.source_status().unwrap();
}

#[test]
fn migrates_legacy_source_cache_directory() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let old = temp.path().join(".arche/source");
    fs::create_dir_all(&old).unwrap();
    fs::write(old.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::write(
        temp.path().join(".git"),
        "gitdir: .arche/source/worktrees/root\n",
    )
    .unwrap();
    drop(repo);

    Repository::open(temp.path()).unwrap();

    assert!(temp.path().join(".arche/source.git/HEAD").is_file());
    assert!(!old.exists());
    let pointer = fs::read_to_string(temp.path().join(".git")).unwrap();
    assert!(
        pointer.contains(".arche/source.git/worktrees/root"),
        "{pointer}"
    );
}

#[test]
fn checkout_tracks_a_fetched_remote_branch() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let head = repo.head_commit().unwrap();
    crate::protocol::write_ref_file(
        repo.dir(),
        "refs/remotes/origin/project-document-test",
        head,
    )
    .unwrap();
    repo.checkout("project-document-test", false).unwrap();
    assert_eq!(
        repo.current_branch().unwrap(),
        "project-document-test".to_string()
    );
}

#[test]
fn create_system_updates_worktree_then_commits() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let (qname, _) = repo.create_technical_system("app").unwrap();
    assert_eq!(repo.resolve(qname).unwrap(), "technical/app");
    assert!(repo.find_by_qname("technical/app").is_ok());
    assert_eq!(repo.log(None).unwrap().len(), 1);

    repo.add_all().unwrap();
    repo.commit_index("add app", false).unwrap();
    let log = repo.log(None).unwrap();
    assert_eq!(log.len(), 2);
    assert_eq!(log[0].1.message, "add app");
}

/// A request that asks for the first commits of a history is asking for a part
/// that does not depend on how long the rest is, so the walk stops there: what
/// lies below the last commit it printed is not read - and a history that loops
/// below that point is therefore not refused by a request that never reaches it.
#[test]
fn a_log_that_asks_for_a_few_commits_reads_no_further() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let head = repo.head_commit().unwrap();
    let head_commit = repo.read_commit(head).unwrap();

    // A commit on top of the branch, and then the branch's own record rewritten
    // to point at it: `head -> second -> head` is a chain that never ends.
    let second = CommitHash(Hash32::sha256(b"the second commit of a loop"));
    let commit = Commit {
        parent: Some(head),
        root: head_commit.root,
        message: "second".to_owned(),
        author: "client".to_owned(),
        timestamp: 0,
        objects: head_commit.objects.clone(),
    };
    let path = crate::util::fanout_path(&repo.dir().join("commits"), second.0);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, commit.encode()).unwrap();
    let looped = Commit {
        parent: Some(second),
        ..head_commit
    };
    let path = crate::util::fanout_path(&repo.dir().join("commits"), head.0);
    fs::write(&path, looped.encode()).unwrap();

    let tip = repo.log(Some(1)).unwrap();
    assert_eq!(tip.len(), 1, "asking for one commit read more than one");
    assert_eq!(tip[0].0, head);
    let first_two = repo.log(Some(2)).unwrap();
    assert_eq!(first_two.len(), 2);
    assert_eq!(first_two[1].0, second);

    // The whole history still refuses a chain that leads back into itself.
    let error = repo.log(None).unwrap_err();
    assert!(format!("{error:#}").contains("loops back"), "{error:#}");
}

#[test]
fn comments_are_stored_outside_object_graph() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    repo.create_technical_system("app").unwrap();
    repo.set_document_text("technical/app", "position", "定位")
        .unwrap();
    repo.add_all().unwrap();
    repo.commit_index("add app", false).unwrap();
    let before = repo.find_by_qname("technical/app").unwrap();
    let comment = repo.comment_add("technical/app", "补充错误码").unwrap();
    assert_eq!(comment.id, 1);
    assert_eq!(comment.target, "technical/app");
    assert_eq!(repo.find_by_qname("technical/app").unwrap(), before);
    let comments = repo
        .comment_list(Some("technical/app"), CommentFilter::default())
        .unwrap();
    assert_eq!(comments.len(), 1);
    assert_eq!(comments[0].body, "补充错误码");
    repo.comment_resolve(comment.id, "已补充错误码", "reviewer-agent")
        .unwrap();
    let comments = repo.comment_list(None, CommentFilter::default()).unwrap();
    assert!(comments[0].resolved);
    assert_eq!(comments[0].conclusion, "已补充错误码");
    assert_eq!(comments[0].resolved_by, "reviewer-agent");
}

#[test]
fn comments_can_be_listed_for_a_subtree() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    repo.create_technical_namespace("technical", "ns").unwrap();
    repo.create_technical_class(None, Some("technical/namespace/ns"), "Foo")
        .unwrap();
    repo.add_all().unwrap();
    repo.commit_index("add ns", false).unwrap();
    repo.comment_add("technical/namespace/ns", "命名空间评论")
        .unwrap();
    let class = repo
        .comment_add("technical/namespace/ns/Foo", "类型评论")
        .unwrap();

    assert_eq!(
        repo.comment_list(Some("technical/namespace/ns"), CommentFilter::default())
            .unwrap()
            .len(),
        1
    );
    let subtree = repo
        .comment_list_subtree("technical/namespace/ns", CommentFilter::default())
        .unwrap();
    assert_eq!(subtree.len(), 2);
    assert!(
        subtree
            .iter()
            .any(|comment| comment.target == "technical/namespace/ns/Foo")
    );

    repo.comment_resolve(class.id, "已处理", "reviewer")
        .unwrap();
    assert_eq!(
        repo.comment_list_subtree(
            "technical/namespace/ns",
            CommentFilter {
                open_only: true,
                ..Default::default()
            }
        )
        .unwrap()
        .len(),
        1
    );
}

#[test]
fn comments_are_branch_scoped_and_merge_across_workspaces() {
    let source_temp = TempDir::new().unwrap();
    let source = Repository::init(source_temp.path()).unwrap();
    source.create_technical_system("app").unwrap();
    source.add_all().unwrap();
    source.commit_index("add app", false).unwrap();
    source.comment_add("technical/app", "主分支评论").unwrap();
    source.branch_create("feature").unwrap();
    source.checkout("feature", false).unwrap();
    source.comment_add("technical/app", "功能分支评论").unwrap();
    assert_eq!(
        source
            .comment_list(None, CommentFilter::default())
            .unwrap()
            .len(),
        1,
        "comment list must be scoped to the current branch"
    );
    assert_eq!(
        source
            .comment_list_on("main", None, CommentFilter::default())
            .unwrap()
            .len(),
        1
    );
    let exported = source.export_comments().unwrap();

    let target_temp = TempDir::new().unwrap();
    let target = Repository::init(target_temp.path()).unwrap();
    target.create_technical_system("app").unwrap();
    target.add_all().unwrap();
    target.commit_index("add app", false).unwrap();
    target.comment_add("technical/app", "本地评论").unwrap();
    target.import_comments(&exported, false).unwrap();

    let main = target
        .comment_list_on("main", None, CommentFilter::default())
        .unwrap();
    assert_eq!(main.len(), 2);
    assert_ne!(main[0].id, main[1].id);
    assert_eq!(
        target
            .comment_list_on("feature", None, CommentFilter::default())
            .unwrap()[0]
            .body,
        "功能分支评论"
    );
}

#[test]
fn concepts_can_share_a_name_across_dimensions() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    repo.concept_create("concept/domain/agent", "智能体", "现实中的智能机器")
        .unwrap();
    repo.concept_create(
        "concept/requirement/agent",
        "智能体",
        "用户感知到的智能虚拟对象",
    )
    .unwrap();
    repo.concept_create("concept/technical/agent", "智能体", "程序中的内存对象")
        .unwrap();
    let concept = repo.concept_list().unwrap();
    assert_eq!(concept.len(), 3);
    let names = concept
        .iter()
        .map(|(_, concept)| concept.display_name.clone())
        .collect::<Vec<_>>();
    assert_eq!(names, vec!["智能体", "智能体", "智能体"]);
    assert!(repo.check().unwrap().is_empty());
}

#[test]
fn slash_separated_branches_are_created_listed_and_deleted() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    repo.branch_create("requirements/abc").unwrap();
    repo.checkout("requirements/abc", false).unwrap();
    assert_eq!(repo.current_branch().unwrap(), "requirements/abc");
    assert!(
        repo.branch_list()
            .unwrap()
            .contains(&"requirements/abc".to_string())
    );
    repo.checkout("main", false).unwrap();
    repo.branch_delete("requirements/abc").unwrap();
    assert!(
        !repo
            .branch_list()
            .unwrap()
            .contains(&"requirements/abc".to_string())
    );
    repo.branch_delete("requirements/abc").unwrap();
}

/// A ref listing answers which branches the repository has now, and another
/// client may delete one while the listing is made - Foundry deletes a branch
/// after every merge. A branch that is gone is a branch the listing does not
/// have, not a failed listing: a fetch that happened to run at that moment
/// would otherwise fail as a whole.
#[test]
fn a_ref_that_is_gone_while_it_is_listed_is_not_a_failed_listing() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    repo.create_technical_system("app").unwrap();
    repo.set_document_text("technical/app", "position", "定位")
        .unwrap();
    repo.add_all().unwrap();
    let head = repo.commit_index("init", true).unwrap();
    // The entry is there and the file it names is not: what a ref deleted
    // between the directory read and the file read looks like.
    std::os::unix::fs::symlink("removed", repo.dir().join("refs/heads/vanished")).unwrap();

    assert_eq!(
        repo.branch_refs().unwrap(),
        vec![("main".to_owned(), head)],
        "a ref that is gone failed the whole listing"
    );
    assert_eq!(repo.branch_list().unwrap(), vec!["main".to_owned()]);
}

#[test]
fn requirement_story_v2_links_supporters_functions_and_protagonist() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let (protagonist, _) = repo.create_requirement_user("protagonist", "主角").unwrap();
    let protagonist = repo.resolve(protagonist).unwrap();
    let (support, _) = repo.create_requirement_user("support", "辅助用户").unwrap();
    let support = repo.resolve(support).unwrap();
    repo.create_requirement_system("系统").unwrap();
    repo.create_requirement_module("requirement/system/系统", "模块")
        .unwrap();
    let (function, _) = repo
        .create_requirement_function("requirement/system/系统/模块", "功能")
        .unwrap();
    let function = repo.resolve(function).unwrap();
    let (story, _) = repo.create_requirement_story("旅程").unwrap();
    let story = repo.resolve(story).unwrap();

    repo.set_refs(&story, "supporters", &[support]).unwrap();
    repo.set_refs(&story, "protagonist", &[protagonist])
        .unwrap();
    repo.set_refs(&story, "functions", &[function]).unwrap();
    repo.import_doc_json(
        &story,
        r#"{"fields":{
            "narrative":{"type":"DocumentParagraphList","items":[
                {"type":"DocumentText","content":[{"type":"text","text":"主角打开列表，选择一项并完成操作。"}]},
                {"type":"DocumentText","content":[{"type":"text","text":"其他用户收到结果并确认。"}]}
            ]},
            "requirement":{"type":"DocumentList","items":[
                {"type":"text","text":"满足主角快速完成操作的需求。"}
            ]}
        }}"#,
    )
    .unwrap();

    let hash = repo.find_by_qname(&story).unwrap();
    let Object::RequirementStory(story) = repo.read(hash).unwrap() else {
        panic!("not a story");
    };
    assert_eq!(story.supporters().len(), 1);
    assert!(
        !story
            .supporters()
            .as_slice()
            .contains(&story.protagonist().get())
    );
    assert_eq!(story.functions().len(), 1);
    assert!(!story.protagonist().is_zero());
    assert!(story.narrative().get() != ObjectHash::ZERO);
    assert!(!story.requirement().is_empty());
}

#[test]
fn requirement_users_are_appended_to_the_root_user_list() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let (user, hash) = repo
        .create_requirement_user("project-sponsor", "项目发起人")
        .unwrap();
    let qname = repo.resolve(user).unwrap();
    assert!(qname.starts_with("requirement/user/"), "{qname}");
    let root = repo.find_by_qname("requirement").unwrap();
    let root = repo.read(root).unwrap();
    let Object::RequirementRoot(root) = root else {
        panic!("requirement is not a root");
    };
    let list = repo.read(root.user).unwrap();
    let Object::ObjectList(list) = list else {
        panic!("requirement/user is not a list");
    };
    assert_eq!(list.items, vec![hash]);
    assert!(repo.find_by_qname(&qname).is_ok());

    repo.import_doc_json(
        &qname,
        r#"{"fields":{
            "display_name":"修改后的发起人",
            "priority":2,
            "needs":{"type":"DocumentList","items":[{"type":"text","text":"能够初始化平台"}]}
        }}"#,
    )
    .unwrap();
    repo.set_scalar(&qname, "occupation", "管理员").unwrap();
    let hash = repo.find_by_qname(&qname).unwrap();
    let Object::RequirementUser(user) = repo.read(hash).unwrap() else {
        panic!("not a user");
    };
    assert_eq!(user.display_name(), "修改后的发起人");
    assert_eq!(user.occupation(), "管理员");
    assert_eq!(user.priority(), 2);
    assert!(!user.needs().is_empty());
}

#[test]
fn requirement_hierarchy_is_explicit() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let (system, _) = repo.create_requirement_system("仓库系统").unwrap();
    let (module, _) = repo
        .create_requirement_module("requirement/system/仓库系统", "订单管理")
        .unwrap();
    let (function, _) = repo
        .create_requirement_function("requirement/system/仓库系统/订单管理", "创建订单")
        .unwrap();
    assert_eq!(repo.resolve(system).unwrap(), "requirement/system/仓库系统");
    assert_eq!(
        repo.resolve(module).unwrap(),
        "requirement/system/仓库系统/订单管理"
    );
    assert_eq!(
        repo.resolve(function).unwrap(),
        "requirement/system/仓库系统/订单管理/创建订单"
    );
    assert!(
        repo.find_by_qname("requirement/system/仓库系统/订单管理")
            .is_ok()
    );
}

#[test]
fn document_fields_are_typed_and_authorable() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let system = "requirement/system/仓库系统";
    let module = "requirement/system/仓库系统/订单管理";
    repo.create_requirement_system("仓库系统").unwrap();
    repo.create_requirement_module(system, "订单管理").unwrap();
    repo.create_requirement_function(module, "创建订单")
        .unwrap();
    let story = "requirement/story/order-story";
    repo.create_requirement_story("order-story").unwrap();

    repo.doc_list_add(story, "requirement").unwrap();
    repo.doc_list_item_add(story, "requirement", "满足创建订单的需求")
        .unwrap();

    let hash = repo.find_by_qname(story).unwrap();
    let Object::RequirementStory(story) = repo.read(hash).unwrap() else {
        panic!("not a story");
    };
    assert_eq!(story.requirement(), ["满足创建订单的需求"]);
}

#[test]
fn action_functions_reject_inputs_and_outputs() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let system = "requirement/system/仓库系统";
    let module = "requirement/system/仓库系统/订单管理";
    let function = "requirement/system/仓库系统/订单管理/关闭订单";
    repo.create_requirement_system("仓库系统").unwrap();
    repo.create_requirement_module(system, "订单管理").unwrap();
    repo.create_requirement_function(module, "关闭订单")
        .unwrap();
    repo.set_scalar(function, "type", "2").unwrap();
    repo.doc_list_item_add(function, "inputs", "关闭原因")
        .unwrap();
    repo.doc_list_item_add(function, "outputs", "关闭结果")
        .unwrap();
    let errors = repo.check().unwrap();
    assert!(
        errors
            .iter()
            .any(|error| error.contains("must not have inputs")),
        "{errors:?}"
    );
    assert!(
        errors
            .iter()
            .any(|error| error.contains("must not have outputs")),
        "{errors:?}"
    );
}

#[test]
fn display_and_notification_functions_reject_effects() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let system = "requirement/system/仓库系统";
    let module = "requirement/system/仓库系统/订单管理";
    let display_function = "requirement/system/仓库系统/订单管理/查看订单";
    let notification_function = "requirement/system/仓库系统/订单管理/订单通知";
    repo.create_requirement_system("仓库系统").unwrap();
    repo.create_requirement_module(system, "订单管理").unwrap();
    repo.create_requirement_function(module, "查看订单")
        .unwrap();
    repo.create_requirement_function(module, "订单通知")
        .unwrap();
    repo.set_scalar(display_function, "type", "3").unwrap();
    repo.set_scalar(notification_function, "type", "4").unwrap();
    repo.doc_list_item_add(display_function, "effects", "订单状态变为关闭")
        .unwrap();
    repo.doc_list_item_add(notification_function, "effects", "订单状态变为关闭")
        .unwrap();
    let errors = repo.check().unwrap();
    assert_eq!(
        errors
            .iter()
            .filter(|error| error.contains("must not have effects"))
            .count(),
        2,
        "{errors:?}"
    );
}

/// The number of pack files one repository holds.
fn pack_count(repo: &Repository) -> usize {
    fs::read_dir(repo.dir().join("packs"))
        .unwrap()
        .filter_map(|entry| entry.ok())
        .filter(|entry| {
            entry
                .path()
                .extension()
                .is_some_and(|extension| extension == "pack")
        })
        .count()
}

/// A transfer publishes what arrived as a pack of its own, and the packs the
/// repository already holds are not rewritten for it: a pack is published under the
/// name of its record set and never grown in place, so merging the new records into an
/// old pack would make each push write - and fsync - the whole of it. What a push
/// costs on the writing side is what the push carried.
#[test]
fn pack_arrivals_publishes_what_arrived_without_rewriting_the_packs_there() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    repo.create_technical_system("one").unwrap();
    assert!(repo.pack_arrivals().unwrap() > 0);
    let first = repo.pack_files().unwrap().remove(0);
    let before = fs::read(&first).unwrap();

    repo.create_technical_system("two").unwrap();
    assert!(
        repo.pack_arrivals().unwrap() > 0,
        "the arrival is published"
    );

    assert_eq!(
        pack_count(&repo),
        2,
        "each pass published a pack of its own"
    );
    assert_eq!(
        fs::read(&first).unwrap(),
        before,
        "the pack the repository already held was written again"
    );
    assert!(repo.find_by_qname("technical/one").is_ok());
    assert!(repo.find_by_qname("technical/two").is_ok());

    let hash = repo.find_by_qname("technical/one").unwrap();
    let hex = hash.to_hex();
    let relative = format!("objects/{}/{}/{}", &hex[..2], &hex[2..4], hex);
    let bytes = repo.record_bytes(&relative).unwrap().unwrap();
    assert!(
        bytes.starts_with(b"DSO2"),
        "the record moved into the first pack"
    );
}

/// A repository prepared for a server that cannot read the indexed pack is all v1, and a
/// transfer leaves it that way: what arrived is published as a v1 pack of its own. Writing
/// the arrival in the current format would leave that server unable to read the repository,
/// while the push or the fetch that did it reports success - the conversion is the
/// maintenance form's job, and it is what `arche repack` says it does.
#[test]
fn pack_arrivals_keeps_a_repository_of_legacy_packs_legacy() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    repo.create_technical_system("one").unwrap();
    assert!(repo.repack_legacy().unwrap() > 0);
    assert!(
        !crate::pack::is_indexed(&repo.pack_files().unwrap()[0]).unwrap(),
        "the repository is not prepared for a server that reads the v1 pack"
    );

    repo.create_technical_system("two").unwrap();
    assert!(repo.pack_arrivals().unwrap() > 0);

    let packs = repo.pack_files().unwrap();
    assert_eq!(packs.len(), 2, "the arrival did not get a pack of its own");
    assert!(
        packs
            .iter()
            .all(|path| !crate::pack::is_indexed(path).unwrap()),
        "a transfer wrote the current format into a repository prepared for a legacy server"
    );
    assert!(repo.find_by_qname("technical/one").is_ok());
    assert!(repo.find_by_qname("technical/two").is_ok());

    // The other direction: the explicit maintenance form converts the set.
    assert!(repo.repack().unwrap() > 0);
    let packs = repo.pack_files().unwrap();
    assert_eq!(packs.len(), 1);
    assert!(
        crate::pack::is_indexed(&packs[0]).unwrap(),
        "repack did not write the format it asks for"
    );
    assert!(repo.find_by_qname("technical/one").is_ok());
}

/// A transfer between two directories copies record trees file by file, and an object, a
/// symbol and a commit survive that: a record is stored under the hash of its content, so
/// the file that arrived under a name is that record. A pack is the exception - its format
/// is the format of the repository that holds it - so a pack copied byte for byte from a
/// repository prepared the other way would leave the receiving repository with a record it
/// cannot serve, while the transfer reports success. It is published the way an arriving
/// pack is published: in this repository's format, under the name its records earn.
#[test]
fn a_pack_of_another_repository_is_published_in_this_ones_format() {
    // The sending repository holds the current (indexed) format, and the record it carries
    // is one this test looks for in the other repository afterwards.
    let local_dir = TempDir::new().unwrap();
    let local = Repository::init(local_dir.path()).unwrap();
    local.create_technical_system("one").unwrap();
    assert!(local.pack_arrivals().unwrap() > 0);
    assert!(
        local
            .pack_files()
            .unwrap()
            .iter()
            .all(|path| crate::pack::is_indexed(path).unwrap()),
        "the sending repository is not in the format this test starts from"
    );
    let carried = local.find_by_qname("technical/one").unwrap();

    // The receiving repository is prepared for a server that reads only the v1 pack.
    let remote_dir = TempDir::new().unwrap();
    let remote = Repository::init(remote_dir.path()).unwrap();
    remote.create_technical_system("remote").unwrap();
    assert!(remote.repack_legacy().unwrap() > 0);
    let held = remote.pack_files().unwrap();
    assert!(
        held.iter()
            .all(|path| !crate::pack::is_indexed(path).unwrap())
    );

    assert!(remote.publish_packs_of(&local).unwrap() > 0);

    assert!(
        remote.has_record(PackKind::Object, carried.0).unwrap(),
        "the records of the arriving pack are not served by the repository that took it"
    );
    assert!(
        remote
            .pack_files()
            .unwrap()
            .iter()
            .all(|path| !crate::pack::is_indexed(path).unwrap()),
        "a pack arrived in the other format and became a record this repository cannot serve"
    );
    assert!(
        held.iter().all(|path| path.is_file()),
        "the pack the repository already held was replaced by the arrival"
    );
    assert!(
        local
            .pack_files()
            .unwrap()
            .iter()
            .all(|path| crate::pack::is_indexed(path).unwrap()),
        "the transfer converted the sending repository instead of the arriving pack"
    );
}

/// A same-machine transfer stages the packs it carries in a leased area, like a fetch, and
/// gives that area up the same way a fetch does: publishing moves the records, and the
/// session's lease goes with the area it belongs to. A lease left behind has no area next to
/// it - the residue a sweep exists to collect - and a repository that only ever takes local
/// pushes never runs one, so it would collect one such file per transfer for its whole life.
#[test]
fn a_local_transfer_gives_up_the_area_it_staged_the_packs_in() {
    let local_dir = TempDir::new().unwrap();
    let local = Repository::init(local_dir.path()).unwrap();
    local.create_technical_system("one").unwrap();
    assert!(local.pack_arrivals().unwrap() > 0);

    let remote_dir = TempDir::new().unwrap();
    let remote = Repository::init(remote_dir.path()).unwrap();
    assert!(remote.publish_packs_of(&local).unwrap() > 0);

    let incoming = remote.dir().join("incoming");
    let left: Vec<_> = if incoming.is_dir() {
        fs::read_dir(&incoming)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect()
    } else {
        Vec::new()
    };
    assert!(
        left.is_empty(),
        "the transfer left {:?} in the staging directory",
        left
    );
}

/// The name a pack is stored under is the hash of the record set it holds, but the file
/// under that name does not always hold it: a version that appended to a pack without
/// renaming leaves a file whose name describes the set it grew from. So "a file of that
/// name is there" is not "this repository holds that record set" - a transfer that read it
/// that way would skip the set it came for, and the push or the fetch would report success
/// over records that never arrived.
#[test]
fn a_pack_whose_name_describes_another_set_is_not_one_this_repository_holds() {
    let local_dir = TempDir::new().unwrap();
    let local = Repository::init(local_dir.path()).unwrap();
    local.create_technical_system("one").unwrap();
    assert!(local.pack_arrivals().unwrap() > 0);
    let carried = local.find_by_qname("technical/one").unwrap();
    let arriving = local.pack_files().unwrap();
    assert_eq!(arriving.len(), 1);
    let name = crate::pack::stored_name(&arriving[0]).unwrap();

    let remote_dir = TempDir::new().unwrap();
    let remote = Repository::init(remote_dir.path()).unwrap();
    remote.create_technical_system("remote").unwrap();
    assert!(remote.repack().unwrap() > 0);
    let held = remote.pack_files().unwrap();
    assert_eq!(held.len(), 1);
    assert_ne!(
        crate::pack::stored_name(&held[0]).unwrap(),
        name,
        "the two repositories were taken to hold the same record set"
    );
    // The file of the arriving set's name holds another set - what a pack that was appended
    // to without being renamed looks like.
    let namesake = remote
        .dir()
        .join("packs")
        .join(format!("{}.pack", name.to_hex()));
    fs::rename(&held[0], &namesake).unwrap();

    assert!(
        remote.publish_packs_of(&local).unwrap() > 0,
        "the set the transfer came for was skipped because a file of its name was there"
    );
    assert!(
        remote
            .has_packed_record(PackKind::Object, carried.0)
            .unwrap(),
        "the records of the arriving pack never arrived"
    );
}

/// The judgement every place makes - does the file earn the name it is stored under - has
/// four answers ([`crate::pack::Occupant`]), and a name under a file whose records earn no
/// name is one this repository serves nothing from: a transfer carries the set that earns
/// it, and the publication takes the name for it.
#[test]
fn a_name_a_file_without_a_record_set_holds_is_free_for_the_set_it_earns() {
    let local_dir = TempDir::new().unwrap();
    let local = Repository::init(local_dir.path()).unwrap();
    local.create_technical_system("one").unwrap();
    assert!(local.pack_arrivals().unwrap() > 0);
    let carried = local.find_by_qname("technical/one").unwrap();
    let arriving = local.pack_files().unwrap();
    assert_eq!(arriving.len(), 1);
    let name = crate::pack::stored_name(&arriving[0]).unwrap();

    let remote_dir = TempDir::new().unwrap();
    let remote = Repository::init(remote_dir.path()).unwrap();
    let target = remote
        .dir()
        .join("packs")
        .join(format!("{}.pack", name.to_hex()));
    fs::create_dir_all(target.parent().unwrap()).unwrap();
    // A pack a writer was killed in the middle of: the header promises records the file
    // does not hold, so the file is there and nothing can be served from it.
    fs::write(
        &target,
        [b"PAK2".as_slice(), &[1], &3u32.to_le_bytes()].concat(),
    )
    .unwrap();
    assert_eq!(
        crate::pack::occupant(&target, name),
        crate::pack::Occupant::Unreadable
    );

    assert!(
        remote.publish_packs_of(&local).unwrap() > 0,
        "the set the transfer came for was skipped for a file that holds no set at all"
    );
    assert_eq!(
        crate::pack::stored_name(&target).unwrap(),
        name,
        "the set that arrived is not stored under the name it earns"
    );
    assert!(
        remote
            .has_packed_record(PackKind::Object, carried.0)
            .unwrap(),
        "the records of the arriving pack never arrived"
    );
}

/// The fold is part of the same rule: a set that grows past `MAX_PACKS` is folded into one
/// pack in the format the set was in, so a repository prepared for a server that cannot read
/// the indexed pack stays one that server can read however long it is pushed to.
#[test]
fn a_legacy_pack_set_that_is_folded_stays_legacy() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    repo.create_technical_system("first").unwrap();
    assert!(repo.repack_legacy().unwrap() > 0);

    let mut folded = false;
    for index in 0..MAX_PACKS {
        repo.create_technical_system(&format!("system-{index}"))
            .unwrap();
        repo.pack_arrivals().unwrap();
        let packs = repo.pack_files().unwrap();
        assert!(
            packs
                .iter()
                .all(|path| !crate::pack::is_indexed(path).unwrap()),
            "a transfer wrote the current format into a repository prepared for a legacy server"
        );
        folded |= packs.len() == 1;
    }
    assert!(folded, "the pack set was never folded into one");
    assert!(repo.find_by_qname("technical/first").is_ok());
    for index in 0..MAX_PACKS {
        assert!(
            repo.find_by_qname(&format!("technical/system-{index}"))
                .is_ok(),
            "system-{index} was lost by the fold"
        );
    }
}

/// A pass with nothing to publish still repairs the name of the one pack there is: a pack
/// written by a version that appended to it without renaming carries the name of the set it
/// started with, and a transfer decides "these records are already here" from that name.
#[test]
fn pack_arrivals_names_a_pack_its_records_no_longer_earn() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    repo.create_technical_system("one").unwrap();
    assert!(repo.pack_arrivals().unwrap() > 0);
    let earned = repo.pack_files().unwrap().remove(0);
    let stale = earned.with_file_name("appended.pack");
    fs::rename(&earned, &stale).unwrap();

    assert_eq!(
        repo.pack_arrivals().unwrap(),
        0,
        "a pass with nothing loose published something"
    );

    let packs = repo.pack_files().unwrap();
    assert_eq!(packs.len(), 1);
    assert_eq!(
        packs[0], earned,
        "the pack kept the name its records no longer earn"
    );
    assert!(!stale.exists());
    assert!(repo.find_by_qname("technical/one").is_ok());
}

/// The maintenance form is the one that folds the set: `arche repack` answers "one
/// pack holds everything", which is what a repository that has accumulated packs is
/// asked to become.
#[test]
fn repack_folds_the_packs_into_one() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    repo.create_technical_system("one").unwrap();
    repo.pack_arrivals().unwrap();
    repo.create_technical_system("two").unwrap();
    repo.pack_arrivals().unwrap();
    assert_eq!(pack_count(&repo), 2);

    assert!(repo.repack().unwrap() > 0, "the packs are folded");

    assert_eq!(pack_count(&repo), 1, "the packs it replaced are gone");
    assert!(repo.find_by_qname("technical/one").is_ok());
    assert!(repo.find_by_qname("technical/two").is_ok());
    let hash = repo.find_by_qname("technical/two").unwrap();
    let hex = hash.to_hex();
    let relative = format!("objects/{}/{}/{}", &hex[..2], &hex[2..4], hex);
    assert!(repo.record_bytes(&relative).unwrap().is_some());
}

/// A pack of its own per transfer is bounded: past `MAX_PACKS` the set is folded into
/// one pack again, so a repository that is pushed to for ever does not end up as one
/// file - and one index read per lookup - per push.
#[test]
fn a_pack_set_that_grows_past_the_limit_is_folded_into_one() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let mut folded = false;
    for index in 0..=MAX_PACKS {
        repo.create_technical_system(&format!("system-{index}"))
            .unwrap();
        repo.pack_arrivals().unwrap();
        assert!(
            pack_count(&repo) <= MAX_PACKS,
            "the pack set grew past the limit: {} packs",
            pack_count(&repo)
        );
        folded |= pack_count(&repo) == 1;
    }
    assert!(folded, "the pack set was never folded into one");
    // Every record is still readable, whichever pack holds it.
    for index in 0..=MAX_PACKS {
        assert!(
            repo.find_by_qname(&format!("technical/system-{index}"))
                .is_ok(),
            "system-{index} was lost by the fold"
        );
    }
}

/// A publish that cannot write its temporary file leaves the records where they were:
/// they are still loose, still readable, and the next pass publishes them. What is
/// never left behind is a pack that holds half of them.
#[test]
fn a_failed_publish_leaves_the_arrivals_loose() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    repo.create_technical_system("kept").unwrap();
    let hash = repo.find_by_qname("technical/kept").unwrap();

    // The temporary area is a file, so the pack cannot be written.
    let blocked = repo.dir().join("tmp");
    let _ = fs::remove_dir_all(&blocked);
    fs::write(&blocked, b"a file where the temporary area should be").unwrap();
    repo.pack_arrivals()
        .expect_err("a pack was published without a temporary area");

    assert_eq!(
        pack_count(&repo),
        0,
        "a pack was published from a failed pass"
    );
    let hex = hash.to_hex();
    let relative = format!("objects/{}/{}/{}", &hex[..2], &hex[2..4], hex);
    assert!(
        repo.dir().join(&relative).is_file(),
        "the record the pass could not publish was moved anyway"
    );
    assert!(repo.record_bytes(&relative).unwrap().is_some());

    // Once the area can be used, the pass publishes them.
    fs::remove_file(&blocked).unwrap();
    assert!(repo.pack_arrivals().unwrap() > 0);
    assert_eq!(pack_count(&repo), 1);
    assert!(repo.find_by_qname("technical/kept").is_ok());
}

/// `repack --legacy` asks for the records in the v1 format, for a server that
/// cannot read an indexed pack. The state a clone, a push or a plain
/// `arche repack` leaves behind is exactly one indexed pack and no loose
/// records, and that was the state the command did nothing on: the pass read
/// "this pack is already indexed" as "there is nothing to do", printed
/// `packed 0 records` and left the v2 pack where it was.
#[test]
fn repack_legacy_rewrites_a_pack_that_is_indexed() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    repo.create_technical_system("one").unwrap();
    assert!(repo.repack().unwrap() > 0);
    let packs = repo.pack_files().unwrap();
    assert_eq!(packs.len(), 1);
    assert!(crate::pack::is_indexed(&packs[0]).unwrap());

    let packed = repo.repack_legacy().unwrap();
    assert!(
        packed > 0,
        "the same records are written in the other format"
    );
    let packs = repo.pack_files().unwrap();
    assert_eq!(packs.len(), 1, "the pack that was replaced is gone");
    assert!(
        !crate::pack::is_indexed(&packs[0]).unwrap(),
        "the pack is written in the format a server that cannot read v2 reads"
    );
    let records = crate::pack::decode(&fs::read(&packs[0]).unwrap()).unwrap();
    assert!(!records.is_empty(), "the pack still holds the records");
    let hash = repo.find_by_qname("technical/one").unwrap();
    assert!(repo.read(hash).is_ok(), "the records are readable from it");
}

/// The other side of the same check: a pack already written in the format the
/// call asks for is left alone, so `repack` and `repack --legacy` both stay
/// idempotent.
#[test]
fn repack_leaves_a_pack_that_already_has_the_format_it_asks_for() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    repo.create_technical_system("one").unwrap();
    assert!(repo.repack().unwrap() > 0);
    assert_eq!(
        repo.repack().unwrap(),
        0,
        "an indexed pack is what a repack writes"
    );

    assert!(repo.repack_legacy().unwrap() > 0);
    assert_eq!(
        repo.repack_legacy().unwrap(),
        0,
        "a v1 pack is what a legacy repack writes"
    );
    assert!(
        repo.repack().unwrap() > 0,
        "and the other format is rewritten"
    );
}

/// What a push publishes before the ref transaction is asked whether the branch
/// may move: a commit and the snapshot it carries, with no ref naming either.
/// A refused push - a stale expectation, a non-fast-forward, a record the
/// server cannot read back - leaves exactly this behind.
fn an_upload_no_ref_names(repo: &Repository) -> Result<(CommitHash, ObjectHash)> {
    let head = repo.head()?;
    let qname = repo.intern("requirement/story/refused")?;
    let object = repo.save_object(&Object::ObjectList(ObjectList {
        qname,
        name: repo.intern("refused")?,
        parent: repo.intern("requirement/story")?,
        items: Vec::new(),
    }))?;
    let mut snapshot = Snapshot::from_entries(head.objects.clone());
    snapshot.insert(qname, object);
    let commit = Commit {
        parent: Some(repo.head_commit()?),
        root: head.root,
        message: "a push the server refused".to_owned(),
        author: "client".to_owned(),
        timestamp: 1,
        objects: snapshot.entries().to_vec(),
    };
    let hash = repo.commits.write(&commit)?;
    Ok((hash, object))
}

/// A commit is reachable from a ref, not from being stored here. A refused push
/// leaves a commit and the snapshot it uploaded behind with no ref naming them,
/// and while every stored commit was a root the pass collected nothing of it: a
/// shared server kept one full design snapshot per refused push, for ever.
#[test]
fn gc_collects_an_upload_no_ref_names() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let (commit, object) = an_upload_no_ref_names(&repo).unwrap();
    assert!(repo.read_commit(commit).is_ok());
    assert!(repo.read(object).is_ok());

    let removed = repo.gc().unwrap();
    assert_eq!(removed.commits, 1, "the refused commit is collected");
    assert!(removed.objects >= 1, "and the snapshot it carried");
    assert!(removed.symbols >= 1, "and the names those records carry");
    assert!(repo.read_commit(commit).is_err());
    assert!(repo.read(object).is_err());
    // What the refs name is untouched.
    assert!(repo.log(None).is_ok());
    assert!(repo.find_by_qname("requirement/story").is_ok());
}

/// A transfer repacks after every push, so on a shared server those records are
/// inside a pack by the time anyone collects them, where a file name cannot
/// tell them apart from the live ones. A pass that only removed loose files
/// reported `removed 0` there while the snapshot stayed on disk.
#[test]
fn gc_collects_an_upload_a_pack_holds() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let (commit, object) = an_upload_no_ref_names(&repo).unwrap();
    assert!(repo.repack().unwrap() > 0);
    assert!(
        list_files(&repo.dir.join("objects")).unwrap().is_empty(),
        "the repack moved every record into the pack"
    );
    assert!(
        repo.read_commit(commit).is_ok(),
        "the refused commit is in the pack"
    );
    let pack = repo.pack_files().unwrap().remove(0);

    let removed = repo.gc().unwrap();
    assert_eq!(removed.commits, 1, "the refused commit is collected");
    assert!(removed.objects >= 1, "and the snapshot it carried");
    assert!(repo.read_commit(commit).is_err());
    assert!(repo.read(object).is_err());
    // The pack was rewritten as the record set that is left, under the name
    // that set earns, and the branch is still read from it.
    let packs = repo.pack_files().unwrap();
    assert_eq!(packs.len(), 1);
    assert_ne!(
        packs[0], pack,
        "the pack holds other records, so it is a different file"
    );
    assert!(repo.log(None).is_ok());
    let head = repo.read_commit(repo.head_commit().unwrap()).unwrap();
    for (_, object) in &head.objects {
        repo.read(*object).unwrap();
    }
    // The pack it wrote holds only reachable records, so a second pass finds
    // nothing left to do.
    assert_eq!(repo.gc().unwrap(), Collected::default());
}

/// The format belongs to the packs a pass rewrites, not to the pass: a
/// repository prepared with `repack --legacy` for a server that cannot read
/// the indexed pack is exactly what those records are for, so a collection
/// that wrote the current format would make the whole repository unreadable
/// for that server while reporting success.
#[test]
fn gc_keeps_the_legacy_format_of_the_pack_it_rewrites() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let (commit, object) = an_upload_no_ref_names(&repo).unwrap();
    assert!(repo.repack_legacy().unwrap() > 0);
    let pack = repo.pack_files().unwrap().remove(0);
    assert!(
        !crate::pack::is_indexed(&pack).unwrap(),
        "the repository is prepared for a server that reads the v1 pack"
    );

    let removed = repo.gc().unwrap();
    assert_eq!(removed.commits, 1, "the refused commit is collected");
    assert!(removed.objects >= 1, "and the snapshot it carried");
    assert!(repo.read_commit(commit).is_err());
    assert!(repo.read(object).is_err());
    // The pack is a different file - it holds the records that are left - but
    // it is still the format the repository was prepared in, and what it
    // holds can be read and collected once more.
    let packs = repo.pack_files().unwrap();
    assert_eq!(packs.len(), 1);
    assert!(
        !crate::pack::is_indexed(&packs[0]).unwrap(),
        "the collection wrote the pack back in the current format"
    );
    assert!(repo.log(None).is_ok());
    let head = repo.read_commit(repo.head_commit().unwrap()).unwrap();
    for (_, object) in &head.objects {
        repo.read(*object).unwrap();
    }
    assert_eq!(repo.gc().unwrap(), Collected::default());
}

/// Refs are the roots, not the commits that are stored: a branch and the
/// history it was built on survive a pass, including a commit another branch
/// names.
#[test]
fn gc_keeps_every_commit_a_ref_names() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    repo.branch_create("side").unwrap();
    let side = repo.head_commit().unwrap();
    repo.create_technical_system("kept").unwrap();
    repo.add_all().unwrap();
    let head = repo.commit_index("keep it", false).unwrap();
    assert_ne!(head, side);

    let removed = repo.gc().unwrap();
    assert_eq!(removed.commits, 0, "every commit is on a branch");
    assert_eq!(removed.objects, 0, "and every object is on a commit");
    assert!(repo.read_commit(head).is_ok());
    assert!(repo.read_commit(side).is_ok());
    assert_eq!(repo.log(None).unwrap().len(), 2);
}

/// The pass walks every ref's parent chain, and a chain is made of records
/// another end uploaded: a commit whose `parent` leads back into it must not keep
/// the pass - and the maintenance lock it holds - going. What ends that walk is
/// the set of commits already accounted for, not the bound on a chain: that is
/// also why a repository holding many branches is not refused, since the set
/// dedupes what the branches share instead of counting their histories together.
#[test]
fn gc_walks_a_history_that_loops_once() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    repo.create_technical_system("main").unwrap();
    repo.add_all().unwrap();
    let first = repo.commit_index("first", false).unwrap();
    repo.create_technical_system("second").unwrap();
    repo.add_all().unwrap();
    let head = repo.commit_index("second", false).unwrap();
    repo.set_ref("refs/heads/main", head).unwrap();

    // A record stored under the ancestor's name whose content names the commit
    // after it as its parent: a chain another end uploaded, and no read path
    // refuses a record whose name does not describe its content.
    let ancestor = repo.read_commit(first).unwrap();
    let looping = Commit {
        parent: Some(head),
        ..ancestor
    };
    fs::write(
        fanout_path(&repo.dir.join("commits"), first.0),
        looping.encode(),
    )
    .unwrap();

    let removed = repo.gc().unwrap();
    assert!(
        repo.read_commit(head).is_ok(),
        "the pass collected a commit a ref names"
    );
    assert!(
        repo.read_commit(first).is_ok(),
        "the pass collected a commit on the looped chain: {} commits",
        removed.commits
    );
}

/// A name no record carries is not collected on its own: [`Repository::intern`]
/// is also how a caller asks for the hash of a name it only compares with, and
/// a producer interns the names of an object before it takes the maintenance
/// lock, so "stored but not named" is a state another operation can be in. What
/// the pass removes is the names of the records it removes.
#[test]
fn gc_leaves_a_name_no_record_carries() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let stray = repo.intern("a-name-no-object-carries").unwrap();

    let removed = repo.gc().unwrap();
    assert_eq!(removed.symbols, 0);
    assert_eq!(repo.resolve(stray).unwrap(), "a-name-no-object-carries");
}

#[test]
fn place_child_inserts_before_the_anchor() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let (system, _) = repo.create_requirement_system("platform").unwrap();
    let system_qname = repo.resolve(system).unwrap();
    let (a, _) = repo.create_requirement_module(&system_qname, "a").unwrap();
    let (_b, _) = repo.create_requirement_module(&system_qname, "b").unwrap();
    let (c, _) = repo.create_requirement_module(&system_qname, "c").unwrap();
    let a_qname = repo.resolve(a).unwrap();
    let c_qname = repo.resolve(c).unwrap();

    repo.place_child(&system_qname, &c_qname, &a_qname).unwrap();

    let (_, object) = repo.show_qname(&system_qname).unwrap();
    let PropertyValue::ObjectRef(list_hash) = object.get_property("modules").unwrap() else {
        panic!("modules is not a list");
    };
    let Object::ObjectList(list) = repo.read(list_hash).unwrap() else {
        panic!("modules is not an object list");
    };
    let names = list
        .items
        .iter()
        .map(|hash| repo.resolve(repo.read(*hash).unwrap().qname()).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        names,
        vec![c_qname.clone(), a_qname, format!("{system_qname}/b")]
    );

    // The field qname is the virtual tail anchor.
    repo.place_child(&system_qname, &c_qname, &format!("{system_qname}/modules"))
        .unwrap();
    let (_, object) = repo.show_qname(&system_qname).unwrap();
    let PropertyValue::ObjectRef(list_hash) = object.get_property("modules").unwrap() else {
        panic!("modules is not a list");
    };
    let Object::ObjectList(list) = repo.read(list_hash).unwrap() else {
        panic!("modules is not an object list");
    };
    assert_eq!(
        repo.resolve(repo.read(*list.items.last().unwrap()).unwrap().qname())
            .unwrap(),
        c_qname
    );
}

#[test]
fn place_child_orders_interaction_top_level() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let (requirement, _) = repo.create_requirement_system("platform").unwrap();
    let requirement_qname = repo.resolve(requirement).unwrap();
    let (system, _) = repo
        .create_interaction_system("platform", &requirement_qname, 1)
        .unwrap();
    let system_qname = repo.resolve(system).unwrap();
    let (a, _) = repo
        .create_interaction_page(&system_qname, "a", "A")
        .unwrap();
    let (_b, _) = repo
        .create_interaction_page(&system_qname, "b", "B")
        .unwrap();
    let (c, _) = repo
        .create_interaction_page(&system_qname, "c", "C")
        .unwrap();
    let a_qname = repo.resolve(a).unwrap();
    let c_qname = repo.resolve(c).unwrap();

    repo.place_child(&system_qname, &c_qname, &a_qname).unwrap();

    let (_, object) = repo.show_qname(&system_qname).unwrap();
    let PropertyValue::ObjectRefList(values) = object.get_property("top_level").unwrap() else {
        panic!("top_level is not a list");
    };
    let names = values
        .as_slice()
        .iter()
        .map(|hash| repo.resolve(repo.read(*hash).unwrap().qname()).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        names,
        vec![c_qname.clone(), a_qname, format!("{system_qname}/page/b")]
    );
}

#[test]
fn commits_the_missing_interaction_skeleton_to_main() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let skeleton_root = repo.head_commit().unwrap();
    let head = repo.read_commit(skeleton_root).unwrap();

    // Rewind main to a commit that predates the interaction space.
    let root_qname = repo.intern("root").unwrap();
    let interaction_qname = repo.intern("interaction").unwrap();
    let system_qname = repo.intern("interaction/system").unwrap();
    let flow_qname = repo.intern("interaction/flow").unwrap();
    let old_root_hash = head
        .objects
        .iter()
        .find(|(qname, _)| *qname == root_qname)
        .map(|(_, hash)| *hash)
        .unwrap();
    let Object::Root(mut old_root) = repo.read(old_root_hash).unwrap() else {
        panic!("root object");
    };
    old_root.interaction = ObjectHash::ZERO;
    let old_root_hash = repo.save_object(&Object::Root(old_root)).unwrap();
    let objects = head
        .objects
        .iter()
        .copied()
        .filter(|(qname, _)| {
            *qname != interaction_qname
                && *qname != system_qname
                && *qname != flow_qname
                && *qname != root_qname
        })
        .collect::<Vec<_>>();
    let mut snapshot = Snapshot::from_entries(objects);
    snapshot.insert(root_qname, old_root_hash);
    let old_main = repo
        .commit(
            Some(skeleton_root),
            old_root_hash,
            "pre interaction".to_owned(),
            "test",
            &snapshot,
        )
        .unwrap();

    let new_main = repo
        .ensure_interaction_skeleton_commit("main", "foundry")
        .unwrap()
        .expect("skeleton commit");
    assert!(repo.is_ancestor(old_main, new_main).unwrap());
    let commit = repo.read_commit(new_main).unwrap();
    assert!(
        commit
            .objects
            .iter()
            .any(|(qname, _)| *qname == interaction_qname)
    );
    assert!(
        commit
            .objects
            .iter()
            .any(|(qname, _)| *qname == system_qname)
    );
    assert!(commit.objects.iter().any(|(qname, _)| *qname == flow_qname));
    let root_hash = commit
        .objects
        .iter()
        .find(|(qname, _)| *qname == root_qname)
        .map(|(_, hash)| *hash)
        .unwrap();
    let Object::Root(root) = repo.read(root_hash).unwrap() else {
        panic!("root object");
    };
    assert!(!root.interaction.is_zero());

    // Running it again is a no-op.
    assert!(
        repo.ensure_interaction_skeleton_commit("main", "foundry")
            .unwrap()
            .is_none()
    );
}

#[test]
fn a_staging_area_of_a_push_session_is_collected_when_its_owner_is_gone() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let relative = format!("symbols/ab/cd/{}", "ab".repeat(32));

    // What a server push session leaves behind when it is killed: the area and
    // its lease, with nobody holding the lease any more.
    let (abandoned, lease) = repo.lease_incoming_session(PUSH_SESSION_PREFIX).unwrap();
    repo.stage_incoming(&abandoned, &relative, b"symbol")
        .unwrap();
    drop(lease);

    // A session that is still running keeps its area.
    let (running, lease) = repo.lease_incoming_session(PUSH_SESSION_PREFIX).unwrap();
    repo.stage_incoming(&running, &relative, b"symbol").unwrap();

    assert_eq!(repo.sweep_incoming(), 1);
    assert!(!repo.incoming_path(&abandoned).unwrap().exists());
    assert!(
        !repo
            .incoming_path(&abandoned)
            .unwrap()
            .with_extension("lock")
            .exists()
    );
    assert!(repo.incoming_path(&running).unwrap().exists());
    drop(lease);
}

/// A write is killed inside `tmp/` - the pack a push repacks is the largest
/// file one operation writes - and no other path looks there, so `gc` has to
/// collect it. What still has a writer is left alone: the file is held while it
/// is being filled.
#[test]
fn a_gc_collects_the_temporary_file_of_a_killed_writer() {
    use std::io::Write;

    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let tmp = repo.dir().join("tmp");
    fs::create_dir_all(&tmp).unwrap();
    // What a writer killed between creating the name and publishing it leaves:
    // the file, with nobody holding it.
    let leftover = crate::util::unique_tmp_path(&tmp, crate::util::TEMPORARY_PREFIX);
    fs::write(&leftover, b"a pack that was never published").unwrap();
    // A write that is still running keeps its file.
    let running = crate::util::write_temporary(&tmp, |file| {
        file.write_all(b"a pack being rewritten")?;
        Ok(())
    })
    .unwrap();

    repo.gc().unwrap();
    assert!(
        !leftover.exists(),
        "gc kept the file of a writer that was killed"
    );
    assert!(
        running.path().is_file(),
        "gc removed a file that is still being written"
    );
    let given_up = running.path().to_owned();
    drop(running);
    assert!(
        !given_up.exists(),
        "a write that was given up left its file behind"
    );

    // Opening a repository is the other recovery point, for one no `gc` has run
    // on since the write was killed.
    let leftover = crate::util::unique_tmp_path(&tmp, crate::util::TEMPORARY_PREFIX);
    fs::write(&leftover, b"another pack that was never published").unwrap();
    drop(repo);
    let repo = Repository::open(temp.path()).unwrap();
    assert!(
        !leftover.exists(),
        "opening the repository kept the file of a killed writer"
    );
    assert!(repo.dir().join("tmp").is_dir());
}

/// A publication is one change of the record set, whatever it carries.
///
/// The version is what a listing is keyed on, so the only thing it has to say about a
/// push is that the record set is a different one now: one record or ten thousand, the
/// version moves once. Counting per record made the cost of a push follow its size in
/// file system writes, and made the version file grow with every record the repository
/// ever moved.
#[test]
fn a_publication_records_one_change_whatever_it_carries() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let before = crate::records::version(repo.dir()).changes();
    let (id, lease) = repo.lease_incoming_session(PUSH_SESSION_PREFIX).unwrap();
    for text in ["a staged symbol", "another staged symbol"] {
        let relative = relative_record("symbols", SymbolHash::of(text).0);
        repo.stage_incoming(&id, &relative, text.as_bytes())
            .unwrap();
    }
    assert_eq!(repo.publish_incoming(&id).unwrap(), 2);
    drop(lease);
    assert_eq!(
        crate::records::version(repo.dir()).changes(),
        before + 1,
        "a publication of two records moved the version {before} -> {}",
        crate::records::version(repo.dir()).changes()
    );
}

/// The check a transfer's records pass before they are stored rests on the
/// record trees being content addressed: an object is stored under the hash of
/// the bytes that store it. If that ever stops holding, every publish refuses
/// its records, so the invariant is pinned here.
#[test]
fn an_object_record_is_named_after_its_content() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let hash = repo.find_by_qname("technical").unwrap();
    let bytes = repo
        .record_bytes(&relative_record("objects", hash.0))
        .unwrap()
        .expect("the record of a live object");
    assert_eq!(crate::store::object_record_name(&bytes).unwrap(), hash);
}

/// A push bundle - or a fetch from a server - names the record it carries, and
/// the name is the only thing that points at one. A record whose content its
/// name does not describe must therefore never be stored: it would replace what
/// this repository serves under that name with bytes nothing can read.
#[test]
fn a_record_whose_content_its_name_does_not_describe_is_not_published() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let hash = repo.find_by_qname("technical").unwrap();
    let relative = relative_record("objects", hash.0);
    let good = repo.record_bytes(&relative).unwrap().unwrap();

    let (id, lease) = repo.lease_incoming_session(PUSH_SESSION_PREFIX).unwrap();
    repo.stage_incoming(&id, &relative, b"DSO2\x01\x01 not this object")
        .unwrap();

    let error = repo.publish_incoming(&id).unwrap_err();
    assert!(
        format!("{error:#}").contains("is not the content its name is the hash of"),
        "{error:#}"
    );
    assert_eq!(repo.record_bytes(&relative).unwrap().unwrap(), good);
    assert!(repo.read(hash).is_ok());
    drop(lease);
}

/// A record that is here but cannot be served at all is the one case where a
/// transfer may write over it: the copy it brings is checked, so the repair
/// cannot be worse than what it replaces.
#[test]
fn a_record_that_cannot_be_served_is_repaired_by_the_copy_a_transfer_brings() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let hash = repo.find_by_qname("technical").unwrap();
    let relative = relative_record("objects", hash.0);
    let good = repo.record_bytes(&relative).unwrap().unwrap();
    fs::write(repo.dir().join(&relative), b"DSO2\x01\x01 truncat").unwrap();
    assert!(repo.read(hash).is_err());

    let (id, lease) = repo.lease_incoming_session(PUSH_SESSION_PREFIX).unwrap();
    repo.stage_incoming(&id, &relative, &good).unwrap();

    assert_eq!(repo.publish_incoming(&id).unwrap(), 1);
    assert_eq!(repo.record_bytes(&relative).unwrap().unwrap(), good);
    assert!(repo.read(hash).is_ok());
    drop(lease);
}

/// The record a client already has is carried by every push, and a transfer
/// that brings the same bytes must not write them again - nor replace them.
#[test]
fn a_record_this_repository_already_stores_is_not_published_again() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let hash = repo.find_by_qname("technical").unwrap();
    let relative = relative_record("objects", hash.0);
    let good = repo.record_bytes(&relative).unwrap().unwrap();

    let (id, lease) = repo.lease_incoming_session(PUSH_SESSION_PREFIX).unwrap();
    repo.stage_incoming(&id, &relative, &good).unwrap();

    assert_eq!(repo.publish_incoming(&id).unwrap(), 0);
    assert_eq!(repo.record_bytes(&relative).unwrap().unwrap(), good);
    drop(lease);
}

/// A same-machine transfer copies a record tree instead of staging it, and the judgement a
/// staged arrival gets has to be made there as well: a file standing under a record's name
/// is not the record. What this repository stores in a state it cannot serve is repaired by
/// the copy the transfer brought - the case a network fetch already repairs - instead of
/// being skipped for existing, which is what would have left the record broken in one
/// repository and repaired in the other for the same data.
#[test]
fn a_record_the_copy_of_another_repository_repairs_is_taken() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let hash = repo.find_by_qname("technical").unwrap();
    let relative = relative_record("objects", hash.0);
    let good = repo.record_bytes(&relative).unwrap().unwrap();
    fs::write(repo.dir().join(&relative), b"DSO2\x01\x01 truncat").unwrap();
    assert!(repo.read(hash).is_err());

    assert!(repo.adopt_record(PackKind::Object, hash.0, &good).unwrap());
    assert_eq!(repo.record_bytes(&relative).unwrap().unwrap(), good);
    assert!(repo.read(hash).is_ok());
}

/// What cannot be served is repaired; a record that is already here is not written again, and
/// one whose content its name does not describe is not stored at all - the answers a staged
/// arrival gets, given to the same data over the same machine.
#[test]
fn a_taken_record_is_not_rewritten_or_one_its_name_disagrees_with() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let hash = repo.find_by_qname("technical").unwrap();
    let relative = relative_record("objects", hash.0);
    let good = repo.record_bytes(&relative).unwrap().unwrap();

    // The same bytes are already here: nothing is written.
    assert!(!repo.adopt_record(PackKind::Object, hash.0, &good).unwrap());

    // Bytes under a name they do not describe are refused wherever they came from.
    let error = repo
        .adopt_record(PackKind::Object, hash.0, b"DSO2\x01\x01 not this object")
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("is not the content its name is the hash of"),
        "{error:#}"
    );
    assert_eq!(repo.record_bytes(&relative).unwrap().unwrap(), good);
    assert!(repo.read(hash).is_ok());
}

/// The change a taken record makes is recorded by its write, not announced by the transfer
/// afterwards: a same-machine transport takes every record of a copy through `adopt_record`
/// while it holds the guard of the receiving repository, so all of them land inside one
/// operation whose change is recorded - the reason it has nothing to report once the copy is
/// done, and what keeps a listing computed before the copy from staying the answer for the
/// record set it produced.
#[test]
fn a_taken_record_records_the_change_of_the_operation_it_lands_in() {
    let temp = TempDir::new().unwrap();
    let source_dir = temp.path().join("source");
    fs::create_dir_all(&source_dir).unwrap();
    let source = Repository::init(&source_dir).unwrap();
    source.create_technical_system("only-in-source").unwrap();
    source.add_all().unwrap();
    let hash = source.find_by_qname("technical/only-in-source").unwrap();
    let relative = relative_record("objects", hash.0);
    let good = source.record_bytes(&relative).unwrap().unwrap();
    let symbol = crate::SymbolHash::of("technical/only-in-source");
    let symbol_relative = relative_record("symbols", symbol.0);
    let symbol_bytes = source.record_bytes(&symbol_relative).unwrap().unwrap();

    let target_dir = temp.path().join("target");
    fs::create_dir_all(&target_dir).unwrap();
    let target = Repository::init(&target_dir).unwrap();
    let before = target.all_record_listing().unwrap();
    assert!(
        !before.iter().any(|name| name == relative),
        "the record is here before it was taken"
    );
    let version = crate::records::version(target.dir()).changes();

    let write = target.write_guard().unwrap();
    assert!(
        target
            .adopt_record(PackKind::Object, hash.0, &good)
            .unwrap()
    );
    let recorded = crate::records::version(target.dir()).changes();
    assert!(
        recorded > version,
        "the taken record did not record the change of its operation"
    );
    // The operation is the unit: the second record of the same copy is covered by the change
    // the first one recorded, and does not move the version again.
    assert!(
        target
            .adopt_record(PackKind::Symbol, symbol.0, &symbol_bytes)
            .unwrap()
    );
    assert_eq!(
        crate::records::version(target.dir()).changes(),
        recorded,
        "the copy recorded one change per record"
    );
    drop(write);

    let after = target.all_record_listing().unwrap();
    assert!(
        after.iter().any(|name| name == relative),
        "the listing computed before the write is still the answer for this repository"
    );
    assert!(after.iter().any(|name| name == symbol_relative));
}

/// A pack that arrives under a name its own records do not earn is stored under
/// the name they do earn, and the pack this repository serves under the name it
/// was offered is left alone: no bytes are published under a name that describes
/// other records, and the records that arrived are not dropped over it either.
#[test]
fn a_pack_is_stored_under_the_name_its_records_earn() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    repo.intern("technical/one").unwrap();
    repo.repack().unwrap();
    let stored = crate::util::list_files(&repo.dir().join("packs")).unwrap();
    assert_eq!(stored.len(), 1, "repack left {stored:?}");
    let name = stored[0]
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap()
        .to_owned();
    let good = fs::read(&stored[0]).unwrap();

    // A second, equally readable pack, offered under the first one's name.
    let other = TempDir::new().unwrap();
    let other_repo = Repository::init(other.path()).unwrap();
    other_repo.intern("technical/two").unwrap();
    other_repo.repack().unwrap();
    let other_packs = crate::util::list_files(&other_repo.dir().join("packs")).unwrap();
    let other_pack = fs::read(&other_packs[0]).unwrap();
    assert_ne!(other_pack, good);
    let other_name = crate::pack::stored_name(&other_packs[0]).unwrap().to_hex();
    assert_ne!(format!("{other_name}.pack"), name);

    let (id, lease) = repo.lease_incoming_session(PUSH_SESSION_PREFIX).unwrap();
    repo.stage_incoming(&id, &format!("packs/{name}"), &other_pack)
        .unwrap();

    assert_eq!(repo.publish_incoming(&id).unwrap(), 1);
    assert_eq!(
        fs::read(&stored[0]).unwrap(),
        good,
        "a pack replaced the one this repository serves under the name it was offered"
    );
    let repaired = repo.dir().join("packs").join(format!("{other_name}.pack"));
    assert_eq!(
        fs::read(&repaired).unwrap(),
        other_pack,
        "the pack that arrived under another name was not stored where its records earn"
    );
    drop(lease);
}

/// A pack stored under a name its records do not earn - what a version that
/// appended to a pack without renaming left behind - is moved to the name its
/// content earns when the pack that name belongs to arrives: the records it
/// holds stay readable, and nothing is replaced.
#[test]
fn a_pack_stored_under_a_name_its_records_do_not_earn_is_renamed_aside() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let first = PackRecord {
        kind: PackKind::Object,
        hash: Hash32::sha256(b"stale-pack-one"),
        payload: b"one".to_vec(),
    };
    let second = PackRecord {
        kind: PackKind::Object,
        hash: Hash32::sha256(b"stale-pack-two"),
        payload: b"two".to_vec(),
    };
    let stale = crate::pack::encode_indexed(std::slice::from_ref(&first));
    let wanted = crate::pack::record_set_name(&[first.clone(), second.clone()]).to_hex();
    let slot = repo.dir().join("packs").join(format!("{wanted}.pack"));
    fs::create_dir_all(repo.dir().join("packs")).unwrap();
    fs::write(&slot, &stale).unwrap();

    let arriving = crate::pack::encode_indexed(&[first.clone(), second.clone()]);
    let (id, lease) = repo.lease_incoming_session(PUSH_SESSION_PREFIX).unwrap();
    repo.stage_incoming(&id, &format!("packs/{wanted}.pack"), &arriving)
        .unwrap();
    assert_eq!(repo.publish_incoming(&id).unwrap(), 1);

    assert_eq!(fs::read(&slot).unwrap(), arriving);
    let earned = crate::pack::record_set_name(std::slice::from_ref(&first)).to_hex();
    assert_eq!(
        fs::read(repo.dir().join("packs").join(format!("{earned}.pack"))).unwrap(),
        stale,
        "the records the stale pack holds were dropped"
    );
    assert!(
        repo.has_packed_record(PackKind::Object, first.hash)
            .unwrap()
    );
    assert!(
        repo.has_packed_record(PackKind::Object, second.hash)
            .unwrap()
    );
    drop(lease);
}

/// A pack's name is only a name: the file standing on the one an arriving pack earns may
/// hold another record set, and so may the file standing on *that* one's name - what two
/// versions that appended to packs without renaming them leave behind. Naming the first
/// one aside hands the second one the name its records earn first, so every set stays
/// where its own name points at it, and nothing is dropped over a name.
#[test]
fn a_pack_whose_name_another_record_set_holds_is_named_aside_not_dropped() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let packs = repo.dir().join("packs");
    fs::create_dir_all(&packs).unwrap();
    let record = |payload: &[u8]| PackRecord {
        kind: PackKind::Object,
        hash: Hash32::sha256(payload),
        payload: payload.to_vec(),
    };
    let arriving = vec![record(b"arriving-set")];
    let standing = vec![record(b"set-on-the-arriving-name")];
    let holding = vec![record(b"set-on-the-standing-name")];
    let names = [
        crate::pack::record_set_name(&arriving),
        crate::pack::record_set_name(&standing),
        crate::pack::record_set_name(&holding),
    ];
    let [arriving_name, standing_name, holding_name] = names;
    assert!(
        arriving_name != holding_name && standing_name != holding_name,
        "the three sets were taken to be the same record set"
    );

    // `packs/<arriving>` holds the second set, and `packs/<second>` holds the third.
    let on = |name: Hash32| packs.join(format!("{}.pack", name.to_hex()));
    fs::write(on(arriving_name), crate::pack::encode_indexed(&standing)).unwrap();
    fs::write(on(standing_name), crate::pack::encode_indexed(&holding)).unwrap();

    let (id, lease) = repo.lease_incoming_session(PUSH_SESSION_PREFIX).unwrap();
    repo.stage_incoming(
        &id,
        &format!("packs/{}.pack", arriving_name.to_hex()),
        &crate::pack::encode_indexed(&arriving),
    )
    .unwrap();
    assert_eq!(repo.publish_incoming(&id).unwrap(), 1);

    // Each set is under the name its records earn, and the set that was on the arriving
    // pack's name was moved to its own instead of dropped over it.
    assert!(
        on(arriving_name).is_file(),
        "the arriving set was not stored"
    );
    assert_eq!(
        crate::pack::stored_name(&on(arriving_name)).unwrap(),
        arriving_name
    );
    for (path, name) in [
        (on(standing_name), standing_name),
        (on(holding_name), holding_name),
    ] {
        assert!(path.is_file(), "{} was dropped", path.display());
        assert_eq!(crate::pack::stored_name(&path).unwrap(), name);
    }
    for set in [&arriving, &standing, &holding] {
        for record in set {
            assert!(
                repo.has_packed_record(PackKind::Object, record.hash)
                    .unwrap(),
                "the records of a set that was already here were dropped"
            );
        }
    }
    drop(lease);
}

/// A pack and this repository's own copy of the record set it holds are one set stored
/// twice: the copy whose name does not describe its content is the one to drop, and the
/// name an arriving pack earns is free afterwards.
#[test]
fn a_pack_holding_a_set_that_is_here_under_its_name_is_the_copy_to_drop() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let packs = repo.dir().join("packs");
    fs::create_dir_all(&packs).unwrap();
    let record = |payload: &[u8]| PackRecord {
        kind: PackKind::Object,
        hash: Hash32::sha256(payload),
        payload: payload.to_vec(),
    };
    let arriving = vec![record(b"arriving-set")];
    let held = vec![record(b"set-stored-twice")];
    let arriving_name = crate::pack::record_set_name(&arriving);
    let held_name = crate::pack::record_set_name(&held);
    assert_ne!(arriving_name, held_name);

    let on = |name: Hash32| packs.join(format!("{}.pack", name.to_hex()));
    let held_bytes = crate::pack::encode_indexed(&held);
    fs::write(on(arriving_name), &held_bytes).unwrap();
    fs::write(on(held_name), &held_bytes).unwrap();

    let (id, lease) = repo.lease_incoming_session(PUSH_SESSION_PREFIX).unwrap();
    repo.stage_incoming(
        &id,
        &format!("packs/{}.pack", arriving_name.to_hex()),
        &crate::pack::encode_indexed(&arriving),
    )
    .unwrap();
    assert_eq!(repo.publish_incoming(&id).unwrap(), 1);

    assert_eq!(
        fs::read(on(held_name)).unwrap(),
        held_bytes,
        "the copy this repository serves under its own name was dropped"
    );
    assert_eq!(
        crate::pack::stored_name(&on(arriving_name)).unwrap(),
        arriving_name
    );
    assert!(
        repo.has_packed_record(PackKind::Object, held[0].hash)
            .unwrap()
    );
    assert!(
        repo.has_packed_record(PackKind::Object, arriving[0].hash)
            .unwrap()
    );
    drop(lease);
}

/// Naming a pack aside moves a file this repository already holds, so it waits until every
/// record of the area has checked out: a transfer that publishes nothing - one record its
/// name does not vouch for is enough - leaves the packs where they were. Moving it while the
/// area was still being checked would have renamed a record set on a transfer that then
/// reported it had published nothing.
#[test]
fn a_refused_transfer_moves_no_pack_of_this_repository() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let packs = repo.dir().join("packs");
    fs::create_dir_all(&packs).unwrap();
    let record = |payload: &[u8]| PackRecord {
        kind: PackKind::Object,
        hash: Hash32::sha256(payload),
        payload: payload.to_vec(),
    };
    let arriving = vec![record(b"arriving-set")];
    let standing = vec![record(b"set-on-the-arriving-name")];
    let arriving_name = crate::pack::record_set_name(&arriving);
    let standing_name = crate::pack::record_set_name(&standing);
    assert_ne!(arriving_name, standing_name);

    let slot = packs.join(format!("{}.pack", arriving_name.to_hex()));
    let standing_bytes = crate::pack::encode_indexed(&standing);
    fs::write(&slot, &standing_bytes).unwrap();

    let (id, lease) = repo.lease_incoming_session(PUSH_SESSION_PREFIX).unwrap();
    repo.stage_incoming(
        &id,
        &format!("packs/{}.pack", arriving_name.to_hex()),
        &crate::pack::encode_indexed(&arriving),
    )
    .unwrap();
    // Sorted after `packs/`, so the pack is checked - and, in a pass that repaired names
    // while it checked, would already have been moved - before this record is refused.
    repo.stage_incoming(
        &id,
        &format!("symbols/{}", Hash32::sha256(b"named-by-its-text").to_hex()),
        b"text that is not what the name hashes",
    )
    .unwrap();

    let error = repo.publish_incoming(&id).unwrap_err();
    assert!(
        format!("{error:#}").contains("is not the content its name is the hash of"),
        "{error:#}"
    );
    assert_eq!(
        fs::read(&slot).unwrap(),
        standing_bytes,
        "a transfer that published nothing moved a pack this repository holds"
    );
    assert!(
        !packs
            .join(format!("{}.pack", standing_name.to_hex()))
            .exists(),
        "a transfer that published nothing named a pack aside"
    );
    drop(lease);
}

/// Publishing a pack is a rename onto the name its records earn, and that name may already
/// hold a file whose records do not earn it - a pack a version appended to without renaming,
/// which is the state this repository is expected to carry. Overwriting it would drop the
/// records it holds, and only this file may hold them: so the file is given the name its own
/// records earn, and the arriving set lands on the name it earns.
#[test]
fn publishing_an_arrived_set_does_not_replace_the_set_stored_under_its_name() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let packs = repo.dir().join("packs");
    fs::create_dir_all(&packs).unwrap();
    let record = |payload: &[u8]| PackRecord {
        kind: PackKind::Object,
        hash: Hash32::sha256(payload),
        payload: payload.to_vec(),
    };
    let arriving = vec![record(b"arriving-set")];
    let standing = vec![record(b"set-on-the-arriving-name")];
    let arriving_name = crate::pack::record_set_name(&arriving);
    let standing_name = crate::pack::record_set_name(&standing);
    assert_ne!(arriving_name, standing_name);

    // The repository's own records are in a pack of their own, so what the transfer moves in
    // is the only thing the publication writes.
    repo.repack().unwrap();
    let slot = packs.join(format!("{}.pack", arriving_name.to_hex()));
    fs::write(&slot, crate::pack::encode_indexed(&standing)).unwrap();

    // The records a transfer moved in: loose object files, which is the shape every push,
    // fetch and clone leaves them in. Publishing them is what `pack_arrivals` does - the set
    // that arrived is written as a pack of its own, without reading the packs already here.
    for record in &arriving {
        let path = repo
            .dir()
            .join(crate::listing::relative_record("objects", record.hash));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, [b"DSO2".as_slice(), &record.payload].concat()).unwrap();
    }
    repo.pack_arrivals().unwrap();

    assert_eq!(
        crate::pack::stored_name(&slot).unwrap(),
        arriving_name,
        "the set that arrived is not stored under the name it earns"
    );
    let moved = packs.join(format!("{}.pack", standing_name.to_hex()));
    assert!(
        moved.is_file(),
        "the records the name held are gone: {} was replaced",
        slot.display()
    );
    assert_eq!(crate::pack::stored_name(&moved).unwrap(), standing_name);
    for set in [&arriving, &standing] {
        for record in set {
            assert!(
                repo.has_packed_record(PackKind::Object, record.hash)
                    .unwrap(),
                "a record set that was here before the publication is gone"
            );
        }
    }
}

/// Two arrivals can each earn a name the repository holds a different set on, and naming one
/// aside hands that other file the name *its* records earn - which may be the second entry of
/// the same list. So an entry that is already resolved is not a name still held by another set,
/// and the transfer publishes both.
#[test]
fn a_transfer_that_brings_two_sets_frees_every_name_it_needs() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let packs = repo.dir().join("packs");
    fs::create_dir_all(&packs).unwrap();
    let record = |payload: &[u8]| PackRecord {
        kind: PackKind::Object,
        hash: Hash32::sha256(payload),
        payload: payload.to_vec(),
    };
    let arriving = vec![record(b"arriving-set")];
    let standing = vec![record(b"set-on-the-arriving-name")];
    let holding = vec![record(b"set-on-the-standing-name")];
    let [arriving_name, standing_name, holding_name] = [
        crate::pack::record_set_name(&arriving),
        crate::pack::record_set_name(&standing),
        crate::pack::record_set_name(&holding),
    ];
    assert!(
        arriving_name != standing_name
            && arriving_name != holding_name
            && standing_name != holding_name,
        "the three sets were taken to be one"
    );

    // `packs/<arriving>` holds the second set, `packs/<second>` holds the third, and the
    // transfer brings the first and the second.
    let on = |name: Hash32| packs.join(format!("{}.pack", name.to_hex()));
    fs::write(on(arriving_name), crate::pack::encode_indexed(&standing)).unwrap();
    fs::write(on(standing_name), crate::pack::encode_indexed(&holding)).unwrap();

    let (id, lease) = repo.lease_incoming_session(PUSH_SESSION_PREFIX).unwrap();
    for (path, set) in [
        (format!("packs/{}.pack", arriving_name.to_hex()), &arriving),
        (format!("packs/{}.pack", standing_name.to_hex()), &standing),
    ] {
        repo.stage_incoming(&id, &path, &crate::pack::encode_indexed(set))
            .unwrap();
    }
    assert_eq!(
        repo.publish_incoming(&id).unwrap(),
        2,
        "a transfer that could publish both sets published neither"
    );

    for (path, name) in [
        (on(arriving_name), arriving_name),
        (on(standing_name), standing_name),
        (on(holding_name), holding_name),
    ] {
        assert!(path.is_file(), "{} is not there", path.display());
        assert_eq!(crate::pack::stored_name(&path).unwrap(), name);
    }
    for set in [&arriving, &standing, &holding] {
        for record in set {
            assert!(
                repo.has_packed_record(PackKind::Object, record.hash)
                    .unwrap(),
                "the records of a set that was here or arrived were dropped"
            );
        }
    }
    drop(lease);
}

/// One record set can be offered under two names - a listing that names the files a
/// repository holds, and a repository that keeps the same set twice under the names two
/// versions gave it. Both land on the name the set earns, so the name is freed once: the
/// second entry is a file the first one has already moved, and a transfer does not fail over
/// its own work.
#[test]
fn a_transfer_that_brings_one_set_twice_frees_its_name_once() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let packs = repo.dir().join("packs");
    fs::create_dir_all(&packs).unwrap();
    let record = |payload: &[u8]| PackRecord {
        kind: PackKind::Object,
        hash: Hash32::sha256(payload),
        payload: payload.to_vec(),
    };
    let arriving = vec![record(b"arriving-set")];
    let standing = vec![record(b"set-on-the-arriving-name")];
    let arriving_name = crate::pack::record_set_name(&arriving);
    let standing_name = crate::pack::record_set_name(&standing);
    assert_ne!(arriving_name, standing_name);

    let slot = packs.join(format!("{}.pack", arriving_name.to_hex()));
    fs::write(&slot, crate::pack::encode_indexed(&standing)).unwrap();

    let (id, lease) = repo.lease_incoming_session(PUSH_SESSION_PREFIX).unwrap();
    for name in [arriving_name, standing_name] {
        repo.stage_incoming(
            &id,
            &format!("packs/{}.pack", name.to_hex()),
            &crate::pack::encode_indexed(&arriving),
        )
        .unwrap();
    }
    assert_eq!(repo.publish_incoming(&id).unwrap(), 2);

    assert_eq!(crate::pack::stored_name(&slot).unwrap(), arriving_name);
    let moved = packs.join(format!("{}.pack", standing_name.to_hex()));
    assert_eq!(crate::pack::stored_name(&moved).unwrap(), standing_name);
    for set in [&arriving, &standing] {
        for record in set {
            assert!(
                repo.has_packed_record(PackKind::Object, record.hash)
                    .unwrap()
            );
        }
    }
    drop(lease);
}

/// A pack travels between two repositories prepared for different readers, and the format
/// of a record set belongs to the repository it lands in: a v1 pack published into a
/// repository whose packs are indexed is written as an indexed pack, and an indexed pack
/// published into a legacy repository as a v1 one. Elsewhere the sender would decide what
/// this repository is read with - a push reporting success and leaving a repository an
/// older server cannot read, which is what `arche repack --legacy` exists to prevent - and
/// the pack it could not read would stay there under a name a lookup then fails on.
#[test]
fn an_arrived_pack_is_published_in_the_format_the_repository_holds() {
    for (repository_legacy, arriving_legacy) in [(false, true), (true, false)] {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        repo.create_technical_system("here").unwrap();
        if repository_legacy {
            repo.repack_legacy().unwrap();
        } else {
            repo.repack().unwrap();
        }
        assert_eq!(
            repo.pack_files()
                .unwrap()
                .iter()
                .map(|path| crate::pack::is_indexed(path).unwrap())
                .collect::<Vec<_>>(),
            vec![!repository_legacy],
            "the repository was not prepared the way the test asks"
        );

        // What the other end would have pushed: one pack of its own, in its own format.
        let other = TempDir::new().unwrap();
        let other_repo = Repository::init(other.path()).unwrap();
        other_repo.create_technical_system("arrived").unwrap();
        if arriving_legacy {
            other_repo.repack_legacy().unwrap();
        } else {
            other_repo.repack().unwrap();
        }
        let arriving = other_repo.pack_files().unwrap().remove(0);
        let arrived = fs::read(&arriving).unwrap();
        let name = crate::pack::stored_name(&arriving).unwrap();
        let relative = format!("packs/{}.pack", name.to_hex());

        let (id, lease) = repo.lease_incoming_session(PUSH_SESSION_PREFIX).unwrap();
        repo.stage_incoming(&id, &relative, &arrived).unwrap();
        assert_eq!(
            repo.publish_incoming(&id).unwrap(),
            1,
            "the pack that arrived was not published"
        );
        drop(lease);

        let published = repo.dir().join(&relative);
        assert_eq!(
            crate::pack::is_indexed(&published).unwrap(),
            !repository_legacy,
            "a pack arrived in the other format and was published as it came \
             (repository legacy: {repository_legacy})"
        );
        assert_eq!(
            crate::pack::stored_name(&published).unwrap(),
            name,
            "the pack published under this name no longer holds the records that earn it"
        );
        assert!(
            crate::pack::decode(&arrived)
                .unwrap()
                .iter()
                .all(|record| repo.has_packed_record(record.kind, record.hash).unwrap()),
            "the records the arrived pack holds are not readable here"
        );
        assert_eq!(
            repo.pack_files()
                .unwrap()
                .iter()
                .map(|path| crate::pack::is_indexed(path).unwrap())
                .collect::<Vec<_>>(),
            vec![!repository_legacy, !repository_legacy],
            "the arrival left the repository in two formats"
        );
    }
}

/// A pack's name is the record set it holds, so the same records arranged in a
/// different file are the same pack: what is already stored holds them, and the
/// copy that arrived - laid out differently from the one written here - is not
/// published again.
#[test]
fn a_pack_that_holds_the_same_records_is_not_published_again() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let first = PackRecord {
        kind: PackKind::Object,
        hash: Hash32::sha256(b"same-set-one"),
        payload: b"one".to_vec(),
    };
    let second = PackRecord {
        kind: PackKind::Object,
        hash: Hash32::sha256(b"same-set-two"),
        payload: b"two".to_vec(),
    };
    let whole = crate::pack::encode_indexed(&[first.clone(), second.clone()]);

    // The same record set in a file that was not built the way a rewrite builds it:
    // one record is in it twice, so the bytes differ while the set the name spells is
    // the same one.
    let appended = crate::pack::encode_indexed(&[first.clone(), second.clone(), first.clone()]);
    let name = crate::pack::record_set_name(&[first, second]).to_hex();
    assert_ne!(
        appended, whole,
        "the test did not build a differently laid out pack"
    );

    let (id, lease) = repo.lease_incoming_session(PUSH_SESSION_PREFIX).unwrap();
    repo.stage_incoming(&id, &format!("packs/{name}.pack"), &whole)
        .unwrap();
    assert_eq!(repo.publish_incoming(&id).unwrap(), 1);
    let stored = repo.dir().join("packs").join(format!("{name}.pack"));
    assert_eq!(fs::read(&stored).unwrap(), whole);

    let (id, second_lease) = repo.lease_incoming_session(PUSH_SESSION_PREFIX).unwrap();
    repo.stage_incoming(&id, &format!("packs/{name}.pack"), &appended)
        .unwrap();
    assert_eq!(
        repo.publish_incoming(&id).unwrap(),
        0,
        "a pack holding records this repository already stores was published again"
    );
    assert_eq!(fs::read(&stored).unwrap(), whole);
    drop(lease);
    drop(second_lease);
}

/// A name another session already holds is answered with another name, not by
/// waiting for that session to finish: the push session registry opens areas
/// while holding its own lock, and a wait there would stop every push to the
/// repository for as long as the other session - a whole transfer, or an idle
/// deadline - lives.
#[test]
fn a_staging_area_name_another_session_holds_is_skipped() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();

    let name = crate::util::unique_session_id(PUSH_SESSION_PREFIX);
    let held = crate::maintenance::try_lease(repo.dir(), &name).unwrap();
    assert!(held.is_some(), "a free name was not leased");
    assert!(
        crate::maintenance::try_lease(repo.dir(), &name)
            .unwrap()
            .is_none(),
        "a name another session holds was handed out again"
    );
    drop(held);
    assert!(
        crate::maintenance::try_lease(repo.dir(), &name)
            .unwrap()
            .is_some(),
        "a name whose session is gone was not given out again"
    );

    // The generator itself hands out a different name every time, so two
    // sessions opened in one clock tick never meet.
    let (first, first_lease) = repo.lease_incoming_session(PUSH_SESSION_PREFIX).unwrap();
    let (second, second_lease) = repo.lease_incoming_session(PUSH_SESSION_PREFIX).unwrap();
    assert_ne!(first, second);
    assert!(repo.incoming_path(&first).unwrap().is_dir());
    assert!(repo.incoming_path(&second).unwrap().is_dir());
    drop([first_lease, second_lease]);
}

#[test]
fn a_ref_is_not_moved_to_a_commit_that_is_not_here() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let head = repo.head_commit().unwrap();
    let missing = CommitHash(Hash32::sha256(b"a commit that was never pushed"));

    let error = repo
        .update_ref_checked("refs/heads/other", None, missing, true)
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("not in this repository"),
        "{error:#}"
    );
    assert_eq!(repo.ref_hash("refs/heads/other").unwrap(), None);

    // The commit of a push that landed is accepted.
    repo.update_ref_checked("refs/heads/other", None, head, true)
        .unwrap();
    assert_eq!(repo.ref_hash("refs/heads/other").unwrap(), Some(head));

    // A commit record whose snapshot objects never arrived is refused too.
    let absent = ObjectHash(Hash32::sha256(b"an object that was never pushed"));
    let commit = Commit {
        parent: Some(head),
        root: absent,
        message: "half a push".to_owned(),
        author: "client".to_owned(),
        timestamp: 0,
        objects: vec![(SymbolHash::of("technical/app"), absent)],
    };
    let partial = commit.hash();
    let commit_path = crate::util::fanout_path(&repo.dir().join("commits"), partial.0);
    fs::create_dir_all(commit_path.parent().unwrap()).unwrap();
    fs::write(&commit_path, commit.encode()).unwrap();

    let error = repo
        .update_ref_checked("refs/heads/partial", None, partial, true)
        .unwrap_err();
    assert!(format!("{error:#}").contains("is missing"), "{error:#}");
    assert_eq!(repo.ref_hash("refs/heads/partial").unwrap(), None);
}

/// A record is filed under a name, and a push decides both. So a commit can
/// arrive whose `parent` is the name it is filed under: following that chain
/// never ends, and the request walking it holds `refs.lock` and the
/// maintenance lock, which stops every ref update and every collection pass of
/// the repository. The walk has to notice the loop instead of following it.
#[test]
fn a_ref_is_not_moved_to_a_commit_whose_history_loops() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let head_hash = repo.head_commit().unwrap();
    let head = repo.read_commit(head_hash).unwrap();

    let looped = CommitHash(Hash32::sha256(b"a commit filed under its own name"));
    let commit = Commit {
        parent: Some(looped),
        root: head.root,
        message: "loop".to_owned(),
        author: "client".to_owned(),
        timestamp: 0,
        objects: head.objects,
    };
    let path = crate::util::fanout_path(&repo.dir().join("commits"), looped.0);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, commit.encode()).unwrap();

    let (tx, rx) = mpsc::channel();
    let worker = repo.clone();
    thread::spawn(move || {
        let _ = tx.send(worker.update_ref_checked("refs/heads/looped", None, looped, true));
    });
    let result = rx
        .recv_timeout(Duration::from_secs(10))
        .expect("the ref update did not finish");
    let error = result.expect_err("a looped history was accepted");
    assert!(format!("{error:#}").contains("loops back"), "{error:#}");
    assert_eq!(repo.ref_hash("refs/heads/looped").unwrap(), None);
}

/// A record can be here and still be unreadable: a push that stopped in the
/// middle leaves a file, and a file is what an existence check looks at. The
/// branch would then be unopenable for every read, and `gc` keeps everything a
/// commit reaches, so nothing repairs it.
#[test]
fn a_ref_is_not_moved_to_a_record_that_cannot_be_read() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let head_hash = repo.head_commit().unwrap();

    // An object record with the right magic and kind and nothing else: what an
    // upload that stopped after the header leaves behind.
    let broken = ObjectHash(Hash32::sha256(b"an object whose fields never arrived"));
    let record = [b"DSO2".as_slice(), &[1], &[ObjectKind::Root.tag()]].concat();
    let path = crate::util::fanout_path(&repo.dir().join("objects"), broken.0);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, &record).unwrap();

    let commit = Commit {
        parent: Some(head_hash),
        root: broken,
        message: "half an object".to_owned(),
        author: "client".to_owned(),
        timestamp: 0,
        objects: vec![(SymbolHash::of("root"), broken)],
    };
    let hash = commit.hash();
    let path = crate::util::fanout_path(&repo.dir().join("commits"), hash.0);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, commit.encode()).unwrap();

    let error = repo
        .update_ref_checked("refs/heads/broken", None, hash, true)
        .unwrap_err();
    // The record is refused before it is even decoded: its content is not what
    // the name it is stored under hashes to, which is the same shortage of
    // bytes seen from the other side.
    assert!(
        format!("{error:#}").contains("is not the content its name is the hash of"),
        "{error:#}"
    );
    assert_eq!(repo.ref_hash("refs/heads/broken").unwrap(), None);
}

/// A symbol record is the text its name is the hash of, so a pair of halves
/// that disagree is a record this repository cannot serve.
#[test]
fn a_ref_is_not_moved_to_a_symbol_that_is_not_its_name() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let head_hash = repo.head_commit().unwrap();
    let head = repo.read_commit(head_hash).unwrap();

    let qname = SymbolHash(Hash32::sha256(b"a qname no record names"));
    let path = crate::util::fanout_path(&repo.dir().join("symbols"), qname.0);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, b"some other text").unwrap();

    let commit = Commit {
        parent: Some(head_hash),
        root: head.root,
        message: "a symbol that is not its name".to_owned(),
        author: "client".to_owned(),
        timestamp: 0,
        objects: vec![(qname, head.root)],
    };
    let hash = commit.hash();
    let path = crate::util::fanout_path(&repo.dir().join("commits"), hash.0);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, commit.encode()).unwrap();

    let error = repo
        .update_ref_checked("refs/heads/broken-symbol", None, hash, true)
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("is not the text its name is the hash of"),
        "{error:#}"
    );
    assert_eq!(repo.ref_hash("refs/heads/broken-symbol").unwrap(), None);
}

/// An object writes a symbol field even when it has no name in it - a story
/// without a protagonist, a field an older version of the format did not carry -
/// and no record is stored under zero. So a zero symbol is "no name", not a
/// record the branch cannot be served: a commit carrying such an object is
/// accepted.
#[test]
fn a_zero_symbol_is_a_field_an_object_does_not_have() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let (_, story) = repo.create_requirement_story("bare").unwrap();
    let object = repo.read(story).unwrap();
    assert!(
        object
            .symbols()
            .unwrap()
            .iter()
            .any(|symbol| symbol.is_zero()),
        "the story names a field it does not have"
    );

    let commit = Commit {
        parent: None,
        root: story,
        message: "a story without a protagonist".to_owned(),
        author: "client".to_owned(),
        timestamp: 0,
        objects: Vec::new(),
    };
    let hash = commit.hash();
    let path = crate::util::fanout_path(&repo.dir().join("commits"), hash.0);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, commit.encode()).unwrap();

    repo.update_ref_checked("refs/heads/unserved", None, hash, true)
        .unwrap();
    assert_eq!(repo.ref_hash("refs/heads/unserved").unwrap(), Some(hash));
}

/// An object record can be here, decode, and agree with the name it is stored
/// under, and still name a symbol this repository does not have: that is what a
/// push leaves behind when it carried the objects and every name but one. The
/// record-level check - name against content - cannot see it, while a read
/// through the branch resolves those names.
#[test]
fn a_ref_is_not_moved_to_a_commit_whose_object_names_a_missing_symbol() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let root = repo.find_by_qname("technical").unwrap();

    // One of the names the object writes, removed from the store the way an
    // upload that never carried it would leave it.
    let object = repo.read(root).unwrap();
    let named = object.symbols().unwrap();
    assert!(!named.is_empty(), "the root object names no symbol");
    let missing = named
        .into_iter()
        .find(|symbol| crate::util::fanout_path(&repo.dir().join("symbols"), symbol.0).is_file())
        .expect("the root object names a stored symbol");
    fs::remove_file(crate::util::fanout_path(
        &repo.dir().join("symbols"),
        missing.0,
    ))
    .unwrap();
    assert!(repo.resolve(missing).is_err());

    // A history of its own, so nothing but this commit is walked: the object is
    // servable under its own name, it is the name inside it that is not.
    let commit = Commit {
        parent: None,
        root,
        message: "an object whose name never arrived".to_owned(),
        author: "client".to_owned(),
        timestamp: 0,
        objects: Vec::new(),
    };
    let hash = commit.hash();
    let path = crate::util::fanout_path(&repo.dir().join("commits"), hash.0);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, commit.encode()).unwrap();

    let error = repo
        .update_ref_checked("refs/heads/unserved", None, hash, true)
        .unwrap_err();
    assert!(format!("{error:#}").contains("is missing"), "{error:#}");
    assert_eq!(repo.ref_hash("refs/heads/unserved").unwrap(), None);
}

/// A branch listing is what a fetch asks for, and a push repacks: afterwards
/// the symbol records are inside a pack and `symbols/` is empty, so a listing
/// built by scanning that directory leaves the fetching side without the
/// symbols its new objects name.
#[test]
fn a_branch_listing_names_symbols_that_live_in_a_pack() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let qname = repo.intern("technical/packed-symbol").unwrap();
    let relative = relative_record("symbols", qname.0);
    let files = repo
        .branch_record_listing("main")
        .unwrap()
        .expect("the branch the repository has");
    assert!(files.contains(&relative));

    repo.repack().unwrap();
    assert!(
        list_files(&repo.dir().join("symbols")).unwrap().is_empty(),
        "repack left loose symbols behind"
    );
    let files = repo
        .branch_record_listing("main")
        .unwrap()
        .expect("the branch the repository has");
    assert!(
        files.contains(&relative),
        "the listing lost a symbol that moved into a pack"
    );
    assert!(
        repo.record_bytes(&relative).unwrap().is_some(),
        "the listed path cannot be served"
    );
}

/// A branch that is not there is the listing's own answer, not a failed
/// listing: the branch is read once, inside the listing, so there is no second
/// read for a branch another client deletes in between, and a caller can
/// answer `BRANCH_NOT_FOUND` instead of a server error.
#[test]
fn a_listing_of_a_branch_that_is_not_there_is_an_empty_answer() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    assert!(
        repo.branch_record_listing("never-pushed")
            .unwrap()
            .is_none(),
        "a missing branch was reported as a listing, or as a failure"
    );
    assert!(repo.branch_record_listing("main").unwrap().is_some());
}

/// The walk over a commit chain is there to check what one update brought, not
/// what the repository already holds: a push uploads the commits down to the
/// value it expected the ref to have and no further, so that value is where
/// the walk ends. Walking through the history below it would make every ref
/// update read the whole repository - under `refs.lock`, on the path a push, a
/// `PUT refs`, a `REFSET` and a `pull --rebase` all take.
#[test]
fn a_ref_update_walks_no_further_than_the_value_it_expected() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let base = repo.head_commit().unwrap();
    let base_commit = repo.read_commit(base).unwrap();

    let next = Commit {
        parent: Some(base),
        root: base_commit.root,
        message: "one commit on top".to_owned(),
        author: "client".to_owned(),
        timestamp: 0,
        objects: base_commit.objects.clone(),
    };
    let next_hash = next.hash();
    let path = crate::util::fanout_path(&repo.dir().join("commits"), next_hash.0);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, next.encode()).unwrap();

    // A ref of its own, so the update below has a value to expect.
    repo.update_ref_checked("refs/heads/other", None, base, true)
        .unwrap();

    // The history under the value the update expects is this repository's own,
    // checked when the ref first reached it: a record missing there says
    // nothing about what this update brought, and must not refuse it.
    fs::remove_file(crate::util::fanout_path(
        &repo.dir().join("commits"),
        base.0,
    ))
    .unwrap();
    repo.update_ref_checked("refs/heads/other", Some(base), next_hash, true)
        .unwrap();
    assert_eq!(repo.ref_hash("refs/heads/other").unwrap(), Some(next_hash));

    // A commit above that value is what the update brought, and a chain that
    // does not lead back to it has to be readable all the way down.
    let missing = CommitHash(Hash32::sha256(b"a parent that was never pushed"));
    let orphan = Commit {
        parent: Some(missing),
        root: base_commit.root,
        message: "a parent that never arrived".to_owned(),
        author: "client".to_owned(),
        timestamp: 0,
        objects: base_commit.objects,
    };
    let orphan_hash = orphan.hash();
    let path = crate::util::fanout_path(&repo.dir().join("commits"), orphan_hash.0);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, orphan.encode()).unwrap();

    let error = repo
        .update_ref_checked("refs/heads/orphan", None, orphan_hash, true)
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("not in this repository"),
        "{error:#}"
    );
    assert_eq!(repo.ref_hash("refs/heads/orphan").unwrap(), None);
}

/// The commits between the value the update expected and `new` are what this
/// request brought: they are as new to this repository as `new` itself, and a
/// branch is read through its whole history - [`Repository::branch_record_listing`]
/// names the objects of every commit in it, and a client fails the whole fetch
/// of the first one that is gone. Checking the parent commits as records only
/// would move the ref onto a history nobody can fetch, and `gc` keeps that
/// history as reachable roots, so nothing would repair it.
#[test]
fn a_ref_is_not_moved_to_a_history_whose_records_are_missing() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let base = repo.head_commit().unwrap();
    let base_commit = repo.read_commit(base).unwrap();

    // A commit in the middle whose snapshot names an object no upload brought.
    let absent = ObjectHash(Hash32::sha256(b"an object the push left behind"));
    let middle = Commit {
        parent: Some(base),
        root: base_commit.root,
        message: "the commit in the middle".to_owned(),
        author: "client".to_owned(),
        timestamp: 1,
        objects: vec![(SymbolHash::of("technical/middle"), absent)],
    };
    let middle_hash = middle.hash();
    let path = crate::util::fanout_path(&repo.dir().join("commits"), middle_hash.0);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, middle.encode()).unwrap();

    // The tip itself is complete: what is missing is only in the history below
    // it, which the update brings all the same.
    let tip = Commit {
        parent: Some(middle_hash),
        root: base_commit.root,
        message: "the tip".to_owned(),
        author: "client".to_owned(),
        timestamp: 2,
        objects: base_commit.objects.clone(),
    };
    let tip_hash = tip.hash();
    let path = crate::util::fanout_path(&repo.dir().join("commits"), tip_hash.0);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, tip.encode()).unwrap();

    repo.update_ref_checked("refs/heads/other", None, base, true)
        .unwrap();
    let error = repo
        .update_ref_checked("refs/heads/other", Some(base), tip_hash, true)
        .unwrap_err();
    assert!(format!("{error:#}").contains("is missing"), "{error:#}");
    assert_eq!(repo.ref_hash("refs/heads/other").unwrap(), Some(base));
}

/// A failed checkout must not change the repository. The local branch it would
/// have created is a branch the user never switched to - `arche branch create`
/// then calls it "already exists" - and, when the commit it names cannot be
/// read, it is a `refs/heads/<branch>` that every read of the branch fails on.
#[test]
fn a_failed_checkout_leaves_no_branch_behind() {
    // A remote-tracking ref naming a commit this repository never received.
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let missing = CommitHash(Hash32::sha256(b"a commit the fetch never brought"));
    crate::protocol::write_ref_file(repo.dir(), "refs/remotes/origin/elsewhere", missing).unwrap();

    assert!(repo.checkout("elsewhere", false).is_err());
    assert_eq!(repo.ref_hash("refs/heads/elsewhere").unwrap(), None);
    assert_eq!(repo.current_branch().unwrap(), "main");

    // A branch only the remote has, checked out with local changes in the way.
    let head = repo.head_commit().unwrap();
    let head_commit = repo.read_commit(head).unwrap();
    crate::protocol::write_ref_file(repo.dir(), "refs/remotes/origin/next", head).unwrap();
    let mut dirty = repo.worktree_snapshot().unwrap().as_ref().clone();
    dirty.insert(SymbolHash::of("technical/dirty"), head_commit.root);
    repo.write_snapshot(SnapshotName::Worktree, &dirty).unwrap();

    let error = repo.checkout("next", false).unwrap_err();
    assert!(format!("{error:#}").contains("local changes"), "{error:#}");
    assert_eq!(repo.ref_hash("refs/heads/next").unwrap(), None);
    assert_eq!(repo.current_branch().unwrap(), "main");
}

/// The journal of a multi-ref update is replayed by `Repository::open`, so it is
/// on the path of every command: a journal cut short - what writing it in place
/// used to leave behind when the process was killed inside the write - has to
/// leave the repository openable. The ref a complete line names is applied, the
/// one a half line names keeps the value it already had, which is exactly the
/// state the killed process left.
#[test]
fn a_half_written_ref_journal_does_not_close_the_repository() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let head = repo.head_commit().unwrap();
    let journal = repo.dir().join("refs.transaction");
    let truncated = &head.to_hex()[..32];
    fs::write(
        &journal,
        format!(
            "refs/heads/kept\t{}\nrefs/heads/cut\t{truncated}\n",
            head.to_hex()
        ),
    )
    .unwrap();

    let reopened = Repository::open(temp.path()).expect("the repository stopped opening");
    assert_eq!(reopened.ref_hash("refs/heads/kept").unwrap(), Some(head));
    assert_eq!(reopened.ref_hash("refs/heads/cut").unwrap(), None);
    assert!(!journal.exists(), "the journal survived the replay");
}

/// A ref transaction is written before any ref moves and removed after the last
/// one, so a process killed in between is recovered from it on the next open -
/// and the refs it moved are all of them or, for a journal that never landed,
/// none.
#[test]
fn a_ref_transaction_lands_whole_and_leaves_no_journal() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let head = repo.head_commit().unwrap();

    repo.update_refs_transaction(&[
        ("refs/heads/one".to_owned(), None, head, true),
        ("refs/heads/two".to_owned(), None, head, true),
    ])
    .unwrap();

    assert!(!repo.dir().join("refs.transaction").exists());
    assert_eq!(repo.ref_hash("refs/heads/one").unwrap(), Some(head));
    assert_eq!(repo.ref_hash("refs/heads/two").unwrap(), Some(head));

    // A journal left by a killed update is applied when the repository opens.
    crate::protocol::write_ref_file(repo.dir(), "refs/heads/three", head).unwrap();
    fs::write(
        repo.dir().join("refs.transaction"),
        format!("refs/heads/three\t{}\n", head.to_hex()),
    )
    .unwrap();
    let reopened = Repository::open(temp.path()).unwrap();
    assert_eq!(reopened.ref_hash("refs/heads/three").unwrap(), Some(head));
}

/// A pack is stored under the hash of its content, so its name is the whole of
/// what a request for it asks for. A name nothing is stored under answers
/// "not here"; handing back the bytes of another pack would store one pack
/// under the other's name on the fetching side and lose what only the missing
/// one holds - silently, because a clone adopts what it can read.
#[test]
fn a_pack_that_is_not_stored_is_not_answered_with_another_pack() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    repo.intern("technical/a-record-to-pack").unwrap();
    repo.repack().unwrap();

    let packs = list_files(&repo.dir().join("packs")).unwrap();
    assert_eq!(packs.len(), 1, "repack left {packs:?}");
    let stored = packs[0].file_name().unwrap().to_str().unwrap().to_owned();
    assert!(
        repo.record_bytes(&format!("packs/{stored}"))
            .unwrap()
            .is_some(),
        "the pack cannot be served by its own name"
    );

    // A second pack in the directory - what a repack that was killed between
    // writing the new file and removing the old one leaves - must not answer
    // for a name of its own.
    let second = Hash32::sha256(b"a pack left behind by a killed repack").to_hex();
    fs::copy(
        &packs[0],
        repo.dir().join("packs").join(format!("{second}.pack")),
    )
    .unwrap();
    let absent = Hash32::sha256(b"a pack that was never pushed").to_hex();
    assert_eq!(
        repo.record_bytes(&format!("packs/{absent}.pack")).unwrap(),
        None,
        "a name nothing is stored under was answered with another pack"
    );
    assert!(
        repo.record_bytes(&format!("packs/{second}.pack"))
            .unwrap()
            .is_some(),
        "a pack that is a file of its own cannot be served"
    );
}

/// One edit is one change of the record set, however many records it writes: a listing is
/// keyed on "the set moved", not on how many objects it gained, and a change per record made
/// every edit pay an fsync of the record, an exclusive lock of the version file and a second
/// fsync - and made two writers of one repository queue on that lock once per object.
#[test]
fn an_edit_records_one_change_of_the_record_set() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let before = records::version(&repo.dir).changes();
    {
        let mut edit = repo.editable_worktree_snapshot().unwrap();
        for index in 0..8 {
            let qname = repo
                .intern(&format!("requirement/story/story{index}"))
                .unwrap();
            let hash = repo
                .save_object(&Object::ObjectList(ObjectList {
                    qname,
                    name: repo.intern(&format!("story{index}")).unwrap(),
                    parent: repo.intern("requirement/story").unwrap(),
                    items: Vec::new(),
                }))
                .unwrap();
            edit.insert(qname, hash);
        }
        repo.write_snapshot(SnapshotName::Worktree, &edit).unwrap();
    }
    assert_eq!(
        records::version(&repo.dir).changes() - before,
        1,
        "the edit recorded a change per record instead of one for the operation"
    );
}

/// A record a pack holds is a record the repository has. A repository is in that state after
/// any push, fetch or clone - each ends in a repack - and the trees it keeps its records in
/// are then empty, so an edit that asks only the loose tree reads every record it needs as
/// one the repository does not have: it rewrites them (a loose copy beside the pack, one
/// fsync each) and moves the version every cached listing is keyed on, for a publication of
/// nothing.
#[test]
fn an_edit_writes_no_record_a_pack_already_holds() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let qname = repo.intern("requirement/story/packed").unwrap();
    let object = Object::ObjectList(ObjectList {
        qname,
        name: repo.intern("packed").unwrap(),
        parent: repo.intern("requirement/story").unwrap(),
        items: Vec::new(),
    });
    let hash = repo.save_object(&object).unwrap();
    repo.repack().unwrap();
    assert!(
        repo.has_packed_record(PackKind::Object, hash.0).unwrap(),
        "the repack did not move the object into a pack"
    );
    let loose = || fanout_path(&repo.dir().join("objects"), hash.0);
    assert!(!loose().is_file(), "the repack left a loose object");

    let before = records::version(&repo.dir).changes();
    {
        let _write = repo.write_guard().unwrap();
        // The object and every name it carries are records the pack already has.
        assert_eq!(repo.intern("requirement/story/packed").unwrap(), qname);
        assert_eq!(repo.save_object(&object).unwrap(), hash);
    }
    assert_eq!(
        records::version(&repo.dir).changes(),
        before,
        "an edit that publishes records the pack already holds moved the version"
    );
    assert!(
        !loose().is_file(),
        "the edit published a loose copy of a record the pack holds"
    );
}

/// An operation that writes no record leaves the version where it was: a listing computed
/// before it stays the answer, which is what saving a record the repository already has
/// byte for byte has to cost - nothing.
#[test]
fn an_operation_that_writes_no_record_leaves_the_version_alone() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let qname = repo.intern("requirement/story/unchanged").unwrap();
    let object = Object::ObjectList(ObjectList {
        qname,
        name: repo.intern("unchanged").unwrap(),
        parent: repo.intern("requirement/story").unwrap(),
        items: Vec::new(),
    });
    let hash = repo.save_object(&object).unwrap();
    let before = records::version(&repo.dir).changes();
    assert_eq!(
        repo.save_object(&object).unwrap(),
        hash,
        "the same object was stored under another name"
    );
    assert_eq!(
        records::version(&repo.dir).changes(),
        before,
        "re-saving a record the repository holds moved the version every listing is keyed on"
    );
}
