use super::*;

/// Open a repository before the race starts, and reach `start` either way.
///
/// A `Barrier` waits for a fixed number of participants: a worker that panics on its way
/// there - `Repository::open` failing is one of the states these two races are about - leaves
/// the main thread waiting for a participant that never arrives. The test then neither fails
/// nor returns, and the whole test binary (and the CI job) waits for the platform timeout, so
/// no other test in this file runs either. This opens the repository, but always arrives at
/// `start` first and lets the panic out afterwards, where `join` turns it into a visible
/// failure.
fn open_before_the_start(root: &Path, start: &Barrier) -> Repository {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| Repository::open(root))) {
        Ok(opened) => opened.expect("the repository opens"),
        Err(payload) => {
            start.wait();
            std::panic::resume_unwind(payload)
        }
    }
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
            // Both requests have the repository open before either writes.
            let repo = open_before_the_start(&root, &start);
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
            let repo = open_before_the_start(&root, &start);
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
    // A worker that panics before its first send would leave this `recv` waiting for a
    // participant that never arrives: the test would hang instead of failing, and the
    // binary it lives in would stop running every other case with it.
    saved
        .recv_timeout(Duration::from_secs(10))
        .expect("the writing thread did not reach the point where it had saved its object");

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
    held.recv_timeout(Duration::from_secs(10))
        .expect("the collecting thread did not take the collection lock");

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
