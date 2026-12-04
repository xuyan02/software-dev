use super::*;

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

    // `init_with_source` keeps answering the same way for its callers, and it answers with
    // the type a caller that serves requests needs: "the name is taken" is the request's
    // answer, and a directory that could not be written is not one.
    let error = Repository::init(temp.path()).unwrap_err();
    assert!(
        format!("{error:#}").contains("already exists"),
        "a second init failed for another reason: {error:#}"
    );
    let occupies = error
        .downcast_ref::<AlreadyExists>()
        .unwrap_or_else(|| panic!("a taken name was not answered as `AlreadyExists`: {error:#}"));
    assert_eq!(occupies.dir(), temp.path().join(ARCHE_DIR));
}

/// The one failure of `Repository::open` that is the caller's rather than the machine's: there
/// is no repository at the path it was given. A caller that serves requests answers it as the
/// request's ("no repository under this name", `404`) and everything else it finds there as its
/// own failure (`500`), so the two are told apart by type - the split `AlreadyExists` and
/// `InvalidBundleRecord` give the creation and the push routes.
#[test]
fn opening_a_path_that_holds_no_repository_is_the_callers_answer() {
    let temp = TempDir::new().unwrap();

    // Nothing there at all: a name to look at, not a server that failed.
    let missing = Repository::open(temp.path().join("typo")).unwrap_err();
    let no_repository = missing
        .downcast_ref::<NoSuchRepository>()
        .unwrap_or_else(|| {
            panic!("a path with no repository was not answered as one: {missing:#}")
        });
    assert_eq!(no_repository.root(), temp.path().join("typo"));
    assert!(!no_repository.is_unfinished_initialisation());
    assert!(
        format!("{no_repository}").contains("is not an Arche repository"),
        "the answer does not say there is no repository here: {no_repository}"
    );

    // The claim a killed `arche init` leaves: the same answer, said with the step that fills
    // it, because that is what the client does next.
    let claimed = temp.path().join("half");
    fs::create_dir_all(claimed.join(ARCHE_DIR)).unwrap();
    fs::write(claimed.join(ARCHE_DIR).join("init.lock"), b"").unwrap();
    let unfinished = Repository::open(&claimed).unwrap_err();
    let no_repository = unfinished
        .downcast_ref::<NoSuchRepository>()
        .unwrap_or_else(|| {
            panic!("an unfinished initialisation was answered otherwise: {unfinished:#}")
        });
    assert!(no_repository.is_unfinished_initialisation());
    assert!(
        format!("{no_repository}").contains("never finished"),
        "the answer does not say what the directory is: {no_repository}"
    );

    // A `.arche` that is there and cannot be read is not "no repository here": it is this
    // machine failing to open what the name addresses, and a caller answers it as its own
    // failure. The journal of a refs transaction that is not a file is what a damaged
    // repository looks like from here.
    let damaged = temp.path().join("damaged");
    Repository::init(&damaged).unwrap();
    fs::create_dir(damaged.join(ARCHE_DIR).join("refs.transaction")).unwrap();
    let error = Repository::open(&damaged).unwrap_err();
    assert!(
        error.downcast_ref::<NoSuchRepository>().is_none(),
        "a repository that could not be read was answered as no repository: {error:#}"
    );
}

/// The claim of `root`, for the tests below that build on one: [`Initialisation::claim`] answers
/// the four things a directory can be ([`ClaimOfADirectory`]), and a root this test just made is the one of
/// them that is a claim.
fn a_claim_of(root: &Path) -> Initialisation {
    match Initialisation::claim(root).expect("the claim could not be taken") {
        ClaimOfADirectory::Taken(claim) => claim,
        ClaimOfADirectory::NotAClaim => panic!("a directory this test made was not a claim"),
        ClaimOfADirectory::HeldByAnotherInitialisation => {
            panic!("the claim of a fresh directory was held")
        }
        ClaimOfADirectory::CouldNotAsk => {
            panic!("the claim of a fresh directory could not be asked about")
        }
    }
}

/// A claim that could not be filled is taken back: the error an initialisation
/// returns asks the caller to run it again, and a rerun is answered `already
/// exists` by the directory the failed one left, which `Repository::open` then
/// accepts as a repository - nothing tells it apart from a finished one.
#[test]
fn an_initialisation_that_fails_after_its_claim_takes_the_directory_back() {
    let temp = TempDir::new().unwrap();
    let claim = a_claim_of(temp.path());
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
    let claim = a_claim_of(temp.path());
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
