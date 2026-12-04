use super::*;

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
/// the repository. A chain like that is a record whose bytes are not the commit
/// its name spells - the parent it names is its own name - so the commit is
/// refused as one no read can serve before the walk reaches it
/// (`Repository::check_commit_served`), and the loop check in
/// [`crate::ancestry`] stays the answer for a record set that loops some other
/// way. Either way the request ends, and the lock it holds is given back: that
/// is what the timeout below says.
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
    assert!(
        format!("{error:#}").contains("is not the content its name is the hash of"),
        "{error:#}"
    );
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

/// A new branch has no value it was based on, so the check of what it brings ends at
/// the commits this repository already serves - those a ref names - and not at the root
/// commit: a branch created from the tip of another one checks the commits it adds, and
/// the history under that tip is the repository's own past.
///
/// The record *under* the served tip is removed here to make the difference visible: an
/// update that walked the history under the tip would fail on it, and one that stops
/// there succeeds. That is also the case that used to make a deep repository unable to
/// create a branch at all - its whole history had to be walked, and a history deeper than
/// one walk may read was refused rather than leaving the past alone. The tip's own record
/// is not the one to remove: a tip this repository cannot serve is not a commit a branch
/// may be built on, and the update below is refused for exactly that reason
/// (`a_ref_update_does_not_build_on_a_commit_this_repository_cannot_serve`).
#[test]
fn a_ref_update_stops_at_a_commit_a_ref_already_serves() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let base = repo.head_commit().unwrap();
    let base_commit = repo.read_commit(base).unwrap();

    let middle = write_commit(&repo, base_commit.clone(), base, "the tip of main");
    let top = write_commit(&repo, base_commit.clone(), middle, "one commit on top");
    repo.update_ref_checked("refs/heads/main", Some(base), middle, false)
        .unwrap();

    // `middle` is what `refs/heads/main` names, so it is served: a branch created on top
    // of it does not read the history under it, and the record missing there is not paid
    // for. `base` itself is left out of the set for the same reason - its record is not
    // one this repository can serve.
    fs::remove_file(fanout_path(&repo.dir().join("commits"), base.0)).unwrap();
    assert_eq!(repo.served_commits(), HashSet::from([middle]));
    repo.update_ref_checked("refs/heads/next", None, top, false)
        .unwrap();
    assert_eq!(repo.ref_hash("refs/heads/next").unwrap(), Some(top));

    // A commit no ref names and whose parent is not served either is still what this
    // update brought: its chain is read, and a missing record in it refuses the update.
    let missing = CommitHash(Hash32::sha256(b"a parent that was never pushed"));
    let orphan = write_commit(
        &repo,
        base_commit,
        missing,
        "built on a commit no ref serves",
    );
    let error = repo
        .update_ref_checked("refs/heads/orphan", None, orphan, false)
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("not in this repository"),
        "{error:#}"
    );
    assert_eq!(repo.ref_hash("refs/heads/orphan").unwrap(), None);
}

/// The commits a branch serves are its tip *and the history under it*, and a branch is
/// created from those as often as from the tip itself: the base a fork last saw, the tip of
/// a branch another task has moved since, the value a clone was made at. A stop set of tips
/// alone left every one of those reading the whole history down to the root commit again:
/// the base is a commit this repository serves, so its history was checked when that branch
/// first reached it.
///
/// The record of the commit *below* the base that fork saw is removed here, which is what
/// makes the difference visible: an update that read under the base it was built on fails
/// on it. The base's own record is kept, because that is the commit the new branch is built
/// on - one this repository cannot serve is a commit no branch may be built on
/// (`a_ref_update_does_not_build_on_a_commit_this_repository_cannot_serve`).
#[test]
fn a_ref_update_stops_at_a_commit_a_ref_serves_under_its_tip() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let base = repo.head_commit().unwrap();
    let base_commit = repo.read_commit(base).unwrap();

    let behind = write_commit(&repo, base_commit.clone(), base, "the base a fork last saw");
    let tip = write_commit(&repo, base_commit.clone(), behind, "the tip of main");
    repo.update_ref_checked("refs/heads/main", Some(base), tip, false)
        .unwrap();

    // `behind` is under the tip of `main`, so this repository serves it - and no ref names
    // it, which is exactly what a stop set of tips did not cover.
    fs::remove_file(fanout_path(&repo.dir().join("commits"), base.0)).unwrap();
    assert_eq!(repo.served_commits(), HashSet::from([tip, behind]));

    let added = write_commit(&repo, base_commit, behind, "the branch's first commit");
    repo.update_ref_checked("refs/heads/next", None, added, false)
        .unwrap();
    assert_eq!(repo.ref_hash("refs/heads/next").unwrap(), Some(added));
}

/// A branch is only ever moved onto history this repository can serve, and a commit a branch
/// already serves is skipped by the walk of a later creation without being read: so "served"
/// has to be a commit that can be read back, and one that is the commit its own name spells.
/// A record that is missing, cut short, or written over by another content leaves the commit
/// out of that set - the walk then reaches it, fails on it, and refuses the update that would
/// build on it - while a branch built on the commits above it is still created.
///
/// A record that is not its own commit ends the chain as well: it is the only thing that would
/// say what is under the commit it stands for, and its bytes can name any parent at all. What
/// that costs - the history under the gap is read again rather than recognized - is the subject
/// of `a_ref_update_does_not_build_on_a_commit_a_damaged_record_names`; what it buys is that the
/// commits it names are not answered for as this repository's past.
#[test]
fn a_ref_update_does_not_build_on_a_commit_this_repository_cannot_serve() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let base = repo.head_commit().unwrap();
    let base_commit = repo.read_commit(base).unwrap();

    let behind = write_commit(&repo, base_commit.clone(), base, "the base a fork last saw");
    let tip = write_commit(&repo, base_commit.clone(), behind, "the tip of main");
    repo.update_ref_checked("refs/heads/main", Some(base), tip, false)
        .unwrap();
    assert_eq!(repo.served_commits(), HashSet::from([tip, behind, base]));

    // `behind` is a served commit until its record goes: a branch created on it is the case
    // a stop set of readable records used to accept, and a branch on top of it is not.
    fs::remove_file(fanout_path(&repo.dir().join("commits"), behind.0)).unwrap();
    assert_eq!(repo.served_commits(), HashSet::from([tip]));

    let built_on_the_tip = write_commit(&repo, base_commit.clone(), tip, "one commit on top");
    repo.update_ref_checked("refs/heads/above", None, built_on_the_tip, false)
        .unwrap();
    assert_eq!(
        repo.ref_hash("refs/heads/above").unwrap(),
        Some(built_on_the_tip)
    );

    let built_on_the_gap = write_commit(
        &repo,
        base_commit.clone(),
        behind,
        "built on the missing record",
    );
    let error = repo
        .update_ref_checked("refs/heads/below", None, built_on_the_gap, false)
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("not in this repository"),
        "{error:#}"
    );
    assert_eq!(repo.ref_hash("refs/heads/below").unwrap(), None);

    // A record whose bytes are not the commit its name spells is the same answer: the name
    // is the only thing that points at a record, so a read through it hands out something
    // else - which is what `verify_record` refuses everywhere else, and a stop cannot be a
    // commit it would refuse. Its bytes also name a parent, and that is exactly why the chain
    // ends here: what such a record says is under the commit it stands for is not this
    // repository's past.
    let other = write_commit(&repo, base_commit.clone(), base, "another commit");
    let path = fanout_path(&repo.dir().join("commits"), behind.0);
    fs::write(&path, repo.read_commit(other).unwrap().encode()).unwrap();
    assert_eq!(
        repo.served_commits(),
        HashSet::from([built_on_the_tip, tip])
    );
    let built_on_the_wrong_bytes = write_commit(
        &repo,
        base_commit.clone(),
        behind,
        "built on the overwritten record",
    );
    let error = repo
        .update_ref_checked("refs/heads/below", None, built_on_the_wrong_bytes, false)
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("not in this repository"),
        "{error:#}"
    );
    assert_eq!(repo.ref_hash("refs/heads/below").unwrap(), None);
}

/// A record that is not the commit its name spells says nothing trustworthy about what is under
/// the commit it stands for: its bytes can name any parent at all. The state where that matters
/// is the one a refused push leaves behind - commit records are published before the ref update
/// is checked, so the store holds commits no ref names and whose snapshot nothing ever checked.
/// Writing such a commit's name into a record on a served chain must not put it, or the history
/// it names, into the set a walk stops at: a stop is skipped without being read, so a branch
/// built on it would be accepted although nothing ever checked that history.
///
/// A branch built under the gap therefore reads that history again - the price of the record
/// being the only thing that names what is under it - while a branch built above the gap is
/// still created, and a branch built *on* the gap is refused: that commit is not served, and
/// the walk reads it.
#[test]
fn a_ref_update_does_not_build_on_a_commit_a_damaged_record_names() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let base = repo.head_commit().unwrap();
    let base_commit = repo.read_commit(base).unwrap();

    let low = write_commit(&repo, base_commit.clone(), base, "an old commit of main");
    let gap = write_commit(
        &repo,
        base_commit.clone(),
        low,
        "the record that will be damaged",
    );
    let tip = write_commit(&repo, base_commit.clone(), gap, "the tip of main");
    repo.update_ref_checked("refs/heads/main", Some(base), tip, false)
        .unwrap();
    assert_eq!(repo.served_commits(), HashSet::from([tip, gap, low, base]));

    // What a refused push leaves: a commit record under its own name, no ref naming it, and a
    // snapshot that was never served - nothing under that object hash was ever written.
    let unchecked = Commit {
        parent: Some(low),
        root: ObjectHash(Hash32::sha256(b"a snapshot that was never served")),
        message: "a commit a refused push left behind".to_owned(),
        author: "client".to_owned(),
        timestamp: 0,
        objects: Vec::new(),
    };
    let unchecked_hash = unchecked.hash();
    let stored = fanout_path(&repo.dir().join("commits"), unchecked_hash.0);
    fs::create_dir_all(stored.parent().unwrap()).unwrap();
    fs::write(&stored, unchecked.encode()).unwrap();

    // `gap`'s record is written over with a commit whose parent is that unchecked commit: the
    // bytes still say where the chain would go, and that is the point - nothing in it is this
    // repository's past.
    let stranger = Commit {
        parent: Some(unchecked_hash),
        root: base_commit.root,
        message: "bytes that name a commit nothing checked".to_owned(),
        author: "client".to_owned(),
        timestamp: 0,
        objects: base_commit.objects.clone(),
    };
    let path = fanout_path(&repo.dir().join("commits"), gap.0);
    fs::write(&path, stranger.encode()).unwrap();

    // The gap is out of the set, and so is everything its bytes name: a commit nothing checked
    // is not a stop, so a branch built on it is read and fails on the snapshot it claims.
    assert_eq!(repo.served_commits(), HashSet::from([tip]));
    let built_on_the_unchecked = write_commit(
        &repo,
        base_commit.clone(),
        unchecked_hash,
        "built on a commit nothing checked",
    );
    let error = repo
        .update_ref_checked("refs/heads/unchecked", None, built_on_the_unchecked, false)
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("cannot be served"),
        "{error:#}"
    );
    assert_eq!(repo.ref_hash("refs/heads/unchecked").unwrap(), None);

    // A branch built on the gap itself is refused as well: that commit is not served.
    let on_the_gap = write_commit(&repo, base_commit.clone(), gap, "built on the gap");
    let error = repo
        .update_ref_checked("refs/heads/on", None, on_the_gap, false)
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("not in this repository"),
        "{error:#}"
    );
    assert_eq!(repo.ref_hash("refs/heads/on").unwrap(), None);

    // A branch built above the gap is still created: what this repository serves above the gap
    // is a stop, and the damaged record is never read.
    let above = write_commit(&repo, base_commit, tip, "one commit on top of the tip");
    repo.update_ref_checked("refs/heads/above", None, above, false)
        .unwrap();
    assert_eq!(repo.ref_hash("refs/heads/above").unwrap(), Some(above));
}

/// A ref file this repository cannot read is a leftover a branch creation must not pay for.
/// The set a walk stops at is only ever used to *end* that walk - a branch left out of it
/// makes the walk read more of this repository's history and never less - so a file that
/// names no commit is left out of it instead of turning every new branch into a failure.
/// That is what a kill inside an older version's in-place ref write leaves behind, in
/// `refs/heads` as well as in `refs/remotes`.
///
/// Only `refs/heads` is read at all: a remote-tracking ref names another repository's
/// branch, and this repository's own history is what a walk may stop at.
#[test]
fn a_ref_a_branch_creation_cannot_read_does_not_refuse_it() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let base = repo.head_commit().unwrap();
    let base_commit = repo.read_commit(base).unwrap();
    let tip = write_commit(&repo, base_commit.clone(), base, "the tip of main");
    repo.update_ref_checked("refs/heads/main", Some(base), tip, false)
        .unwrap();

    // A remote-tracking ref and a branch ref that name no commit.
    let stale = repo.dir().join("refs/remotes/origin/main");
    fs::create_dir_all(stale.parent().unwrap()).unwrap();
    fs::write(&stale, b"").unwrap();
    fs::write(repo.dir().join("refs/heads/half-written"), b"0123456789").unwrap();

    // The listing this repository answers with is still strict - a branch ref that names
    // no commit is a listing this repository cannot give - and the set a walk stops at is
    // the one place that has to survive it.
    assert!(crate::protocol::local_refs(repo.dir()).is_err());
    assert_eq!(repo.served_commits(), HashSet::from([tip, base]));

    // A record under the served tip is removed, so a walk that read it would fail: the
    // update stops at the tip, and the leftovers did not refuse it.
    fs::remove_file(fanout_path(&repo.dir().join("commits"), base.0)).unwrap();
    let added = write_commit(&repo, base_commit, tip, "one commit on top");
    repo.update_ref_checked("refs/heads/next", None, added, false)
        .unwrap();
    assert_eq!(repo.ref_hash("refs/heads/next").unwrap(), Some(added));
}

/// Where a served chain goes is read from the start of each commit record, so the set a walk
/// stops at is read the same way whatever holds those records: after a push or a collection
/// pass has moved them into a pack, the tip and the commits under it are still what a branch
/// creation stops at.
#[test]
fn a_served_chain_is_read_through_a_pack() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let base = repo.head_commit().unwrap();
    let base_commit = repo.read_commit(base).unwrap();
    let behind = write_commit(&repo, base_commit.clone(), base, "under the tip");
    let tip = write_commit(&repo, base_commit.clone(), behind, "the tip of main");
    repo.update_ref_checked("refs/heads/main", Some(base), tip, false)
        .unwrap();

    // What a transfer leaves behind: the records of this repository are in a pack and the
    // loose commit files are gone.
    repo.pack_arrivals().unwrap();
    assert!(
        !fanout_path(&repo.dir().join("commits"), tip.0).exists(),
        "the commits were not packed"
    );

    assert_eq!(repo.served_commits(), HashSet::from([tip, behind, base]));
    let added = write_commit(&repo, base_commit, behind, "the branch's first commit");
    repo.update_ref_checked("refs/heads/next", None, added, false)
        .unwrap();
    assert_eq!(repo.ref_hash("refs/heads/next").unwrap(), Some(added));
}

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
