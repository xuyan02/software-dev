use super::*;

/// What a transfer asks before it skips a listed record is whether this repository *serves* it, and
/// a file that names a record without being it is not one it serves ([`Repository::serves_listed`]): bytes under a record's name that
/// are not that record cannot be read, are refused by the history that names them, and are kept by a
/// collection pass - so the transfer carries the record, and the copy that arrives repairs it
/// ([`Repository::adopt_record`]). The local transport repairs that state by taking every record it
/// copies; this is the same answer, asked by a fetch over a network - and it is asked here, in the
/// crate that answers it, because it is the repository's question and not the transport's.
#[test]
fn a_record_the_repository_cannot_serve_is_not_one_the_transfer_already_has() {
    use tempfile::TempDir;

    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    repo.create_technical_system("app").unwrap();
    let (hash, _) = repo
        .list_objects()
        .unwrap()
        .into_iter()
        .next()
        .expect("a repository that made an object holds none");
    let hex = hash.to_hex();
    let relative = format!("objects/{}/{}/{hex}", &hex[..2], &hex[2..4]);

    assert!(
        repo.serves_listed(&relative).unwrap(),
        "a record the repository wrote was answered as one it does not have"
    );

    // A writer killed halfway, an interrupted copy, a file an older version wrote: bytes under the
    // object's name that are not the object.
    std::fs::write(
        repo.dir().join(&relative),
        b"DSO2\x01\x00a file that names an object it is not",
    )
    .unwrap();
    assert!(
        !repo.serves_listed(&relative).unwrap(),
        "a file that names a record it is not was answered as the record"
    );
}

/// What a repository answers about what it serves is what a transfer acts on, and it is answered by
/// what can be read under the name rather than by the name existing: a loose record the repository
/// wrote is served, bytes under a record's name that are not that record are not, and a record a pack
/// holds is served although the loose name is gone - a repack moves the three trees into a pack.
#[test]
fn a_record_is_served_by_what_can_be_read_under_its_name() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let head = repo.head_commit().unwrap();
    let (qname, _) = repo.create_technical_system("app").unwrap();
    let (object, _) = repo
        .list_objects()
        .unwrap()
        .into_iter()
        .next()
        .expect("a repository that made an object holds none");

    for (kind, hash) in [
        (PackKind::Commit, head.0),
        (PackKind::Symbol, qname.0),
        (PackKind::Object, object.0),
    ] {
        assert!(
            repo.serves_record(kind, hash).unwrap(),
            "a record this repository wrote was answered as one it does not serve"
        );
        assert!(
            repo.serves_listed(&crate::listing::relative_record(
                match kind {
                    PackKind::Commit => "commits",
                    PackKind::Symbol => "symbols",
                    PackKind::Object => "objects",
                    PackKind::Pack => unreachable!("a pack is not a record of a tree"),
                },
                hash
            ))
            .unwrap(),
            "the name a listing gives for a record this repository wrote was answered as not served"
        );
    }

    // The same record under a pack: a repack moves every loose record into one, and what the name
    // answers afterwards is the pack it moved to.
    repo.pack_arrivals().unwrap();
    for (kind, hash) in [
        (PackKind::Commit, head.0),
        (PackKind::Symbol, qname.0),
        (PackKind::Object, object.0),
    ] {
        assert!(
            repo.serves_record(kind, hash).unwrap(),
            "a record a pack holds was answered as one this repository does not serve"
        );
    }

    // A writer killed halfway, an interrupted copy, a file an older version wrote: bytes under the
    // record's name that are not the record. The loose file is the one asked first, so what stands
    // there decides the answer even though a pack holds the record.
    let commit_name = crate::listing::relative_record("commits", repo.head_commit().unwrap().0);
    let loose = repo.dir().join(&commit_name);
    std::fs::create_dir_all(loose.parent().unwrap()).unwrap();
    std::fs::write(&loose, b"not that commit").unwrap();
    assert!(
        !repo
            .serves_record(PackKind::Commit, repo.head_commit().unwrap().0)
            .unwrap(),
        "a file that names a record it is not was answered as the record"
    );
}

/// The two failures an initialisation can answer are told apart, because a caller that
/// serves requests answers them differently: a name that is taken is `AlreadyExists` (the
/// request's answer), and a directory that cannot be built is the machine's (the server's
/// failure). Reported as one, a creation retried after a lost answer could only read a
/// `500` - "the server is broken" - about a name that is simply already there.
#[test]
fn a_failed_build_is_not_a_taken_name() {
    let temp = TempDir::new().unwrap();
    // A directory where the build publishes `index`: the claim is this call's, and the
    // build fails after it, which is the machine's answer and not one about the name.
    fs::create_dir_all(temp.path().join(ARCHE_DIR).join("index")).unwrap();
    let error = Repository::init(temp.path()).unwrap_err();
    assert!(
        error.downcast_ref::<AlreadyExists>().is_none(),
        "a build that could not finish was answered as a taken name: {error:#}"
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

/// A pack is what this repository answers "held" and "served" out of by index alone, so a
/// loose record whose content its name does not describe never enters one: the pass that
/// writes the pack refuses the file, publishes nothing, and leaves the file where it is -
/// "not served" is what makes a transfer carry it again, and the checked copy that arrives
/// is what repairs it ([`Repository::serves_record`]).
#[test]
fn a_loose_record_its_name_does_not_describe_is_not_published_into_a_pack() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let hash = repo.find_by_qname("technical").unwrap();
    let relative = relative_record("objects", hash.0);
    // A killed writer, an interrupted copy or an older version leaves bytes on the name
    // that are not the record there.
    fs::write(repo.dir().join(&relative), b"DSO2\x01\x01 truncat").unwrap();
    assert!(!repo.serves_record(PackKind::Object, hash.0).unwrap());

    let error = repo.repack().unwrap_err();
    assert!(
        format!("{error:#}").contains("is not the record"),
        "{error:#}"
    );
    assert!(
        repo.dir().join(&relative).is_file(),
        "the refused loose file was removed instead of left for a repair"
    );
    assert_eq!(
        fs::read_dir(repo.dir().join("packs"))
            .map(|entries| entries.count())
            .unwrap_or(0),
        0,
        "a pack was published holding a record its name does not describe"
    );
    assert!(!repo.serves_record(PackKind::Object, hash.0).unwrap());
}

/// A pack answers "this repository holds that name" out of its index alone - the question a
/// ref update asks about every commit it walks past, and the one a transfer asks about every
/// record a listing names - so what makes an index entry an answer about the record is the
/// check a pack is published with: every record of it is the payload the index points at. A
/// pack that names one commit and holds another's bytes - what a constructed push, or a fetch
/// from a server that answers the wrong bytes, brings - is refused whole, so no name in it
/// becomes a name this repository serves, and no commit it names becomes a commit a ref may be
/// built on.
///
/// A pack can hold a pack, and the records inside that one are records of this repository as
/// well ([`crate::pack::records_of`] lists them): they are checked the same way, because a
/// repack carries them on as records of the pack it writes.
#[test]
fn a_pack_naming_one_commit_and_holding_another_is_not_published() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let base = repo.head_commit().unwrap();
    let base_commit = repo.read_commit(base).unwrap();
    let held = write_commit(
        &repo,
        base_commit.clone(),
        base,
        "the commit the pack holds",
    );
    let held_record = repo
        .record_bytes(&relative_record("commits", held.0))
        .unwrap()
        .expect("the record of a commit that was just written");
    // The name the pack's index gives the record, and a name no record of this repository is
    // stored under: what a refused push leaves of a commit whose snapshot nothing served.
    let named = Commit {
        parent: Some(base),
        root: base_commit.root,
        message: "a commit whose record this repository never held".to_owned(),
        author: "client".to_owned(),
        timestamp: 0,
        objects: base_commit.objects.clone(),
    }
    .hash();

    let lying = PackRecord {
        kind: PackKind::Commit,
        hash: named.0,
        payload: held_record,
    };
    let name = crate::pack::record_set_name(std::slice::from_ref(&lying));
    let (id, lease) = repo.lease_incoming_session(PUSH_SESSION_PREFIX).unwrap();
    repo.stage_incoming(
        &id,
        &format!("packs/{}.pack", name.to_hex()),
        &crate::pack::encode_indexed(std::slice::from_ref(&lying)),
    )
    .unwrap();
    let error = repo.publish_incoming(&id).unwrap_err();
    assert!(
        format!("{error:#}").contains("does not hold the records its index names"),
        "{error:#}"
    );
    assert!(
        format!("{error:#}").contains("is not the record its index names"),
        "{error:#}"
    );
    assert_eq!(
        fs::read_dir(repo.dir().join("packs"))
            .map(|entries| entries.count())
            .unwrap_or(0),
        0,
        "a pack holding a record its index does not name was published"
    );
    assert!(!repo.serves_record(PackKind::Commit, named.0).unwrap());
    drop(lease);

    // The same index one level down: the outer pack names an inner pack, and the records the
    // inner index names are what a reader of this pack would be answered with.
    let inner = crate::pack::encode_indexed(std::slice::from_ref(&lying));
    let nested = PackRecord {
        kind: PackKind::Pack,
        // Named by the set it holds, so what refuses this pack is the lying record inside it
        // and not its own name (`check_records` judges both).
        hash: crate::pack::record_set_name(std::slice::from_ref(&lying)),
        payload: inner,
    };
    let name = crate::pack::record_set_name(std::slice::from_ref(&nested));
    let (id, lease) = repo.lease_incoming_session(PUSH_SESSION_PREFIX).unwrap();
    repo.stage_incoming(
        &id,
        &format!("packs/{}.pack", name.to_hex()),
        &crate::pack::encode_indexed(std::slice::from_ref(&nested)),
    )
    .unwrap();
    let error = repo.publish_incoming(&id).unwrap_err();
    assert!(
        format!("{error:#}").contains("is not the record its index names"),
        "{error:#}"
    );
    assert_eq!(
        fs::read_dir(repo.dir().join("packs"))
            .map(|entries| entries.count())
            .unwrap_or(0),
        0,
        "a pack whose records an index inside it names was published"
    );
    assert!(!repo.serves_record(PackKind::Commit, named.0).unwrap());
    drop(lease);
}

/// A pack is published in the format this repository holds, and that conversion is written from
/// the record section, not from the index that arrived beside it ([`crate::pack::write_in_format`]
/// walks the section and rebuilds the index). So what decides what lands is the section: a record
/// the index leaves out would be carried in by that conversion as a record of this repository -
/// under its own header's name, which nothing checked - while the file it landed in is named after
/// the set the index named. A pack of that shape is refused whole, the way one that names another
/// record's bytes is, and nothing of it is served.
#[test]
fn a_pack_whose_index_leaves_out_a_record_is_not_published() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    repo.create_technical_system("one").unwrap();
    // A repository whose packs are all v1 - the state `arche repack --legacy` leaves for a server
    // that cannot read v2 - writes an arriving v2 pack again in that format, which is the path
    // where a record the index does not name would be published.
    assert!(repo.repack().unwrap() > 0);
    assert!(repo.repack_legacy().unwrap() > 0);
    let packs_before = pack_count(&repo);

    let named = PackRecord {
        kind: PackKind::Symbol,
        hash: Hash32::sha256(b"the symbol the index names"),
        payload: b"the symbol the index names".to_vec(),
    };
    let held = PackRecord {
        kind: PackKind::Symbol,
        hash: Hash32::sha256(b"the symbol the index leaves out"),
        payload: b"the symbol the index leaves out".to_vec(),
    };
    let bytes = crate::pack::pack_with_index(&[named.clone(), held.clone()], &[(0, 0)]);
    let name = crate::pack::record_set_name(std::slice::from_ref(&named));
    let (id, lease) = repo.lease_incoming_session(PUSH_SESSION_PREFIX).unwrap();
    repo.stage_incoming(&id, &format!("packs/{}.pack", name.to_hex()), &bytes)
        .unwrap();
    let error = repo.publish_incoming(&id).unwrap_err();
    assert!(
        format!("{error:#}").contains("that its index does not name"),
        "{error:#}"
    );
    assert_eq!(
        pack_count(&repo),
        packs_before,
        "the arrival was published in this repository's format"
    );
    assert!(!repo.serves_record(PackKind::Symbol, held.hash).unwrap());
    assert!(!repo.serves_record(PackKind::Symbol, named.hash).unwrap());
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
        kind: PackKind::Symbol,
        hash: Hash32::sha256(b"stale-pack-one"),
        payload: b"stale-pack-one".to_vec(),
    };
    let second = PackRecord {
        kind: PackKind::Symbol,
        hash: Hash32::sha256(b"stale-pack-two"),
        payload: b"stale-pack-two".to_vec(),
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
        repo.has_packed_record(PackKind::Symbol, first.hash)
            .unwrap()
    );
    assert!(
        repo.has_packed_record(PackKind::Symbol, second.hash)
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
        kind: PackKind::Symbol,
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
                repo.has_packed_record(PackKind::Symbol, record.hash)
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
        kind: PackKind::Symbol,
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
        repo.has_packed_record(PackKind::Symbol, held[0].hash)
            .unwrap()
    );
    assert!(
        repo.has_packed_record(PackKind::Symbol, arriving[0].hash)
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
        kind: PackKind::Symbol,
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
    // An object record is the magic, the version, the kind and the fields, and its name is
    // the hash of the version, the kind and the fields - the payload a pack entry holds,
    // without the magic. A loose file is published into a pack only under the name its
    // content earns, so the sets this test moves in are records of the tree they stand in.
    let loose_record = |fields: &[u8]| {
        let mut loose = b"DSO2".to_vec();
        loose.push(1);
        loose.push(ObjectKind::TechnicalSystem.tag());
        loose.extend_from_slice(fields);
        loose
    };
    let record = |loose: &[u8]| PackRecord {
        kind: PackKind::Object,
        hash: crate::store::object_record_name(loose).unwrap().0,
        payload: loose[4..].to_vec(),
    };
    let arriving_loose = vec![loose_record(b"arriving-set")];
    let arriving = arriving_loose
        .iter()
        .map(|loose| record(loose))
        .collect::<Vec<_>>();
    let standing = vec![record(&loose_record(b"set-on-the-arriving-name"))];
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
    for (record, loose) in arriving.iter().zip(&arriving_loose) {
        let path = repo
            .dir()
            .join(crate::listing::relative_record("objects", record.hash));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, loose).unwrap();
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
        kind: PackKind::Symbol,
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
                repo.has_packed_record(PackKind::Symbol, record.hash)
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
        kind: PackKind::Symbol,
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
                repo.has_packed_record(PackKind::Symbol, record.hash)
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
        kind: PackKind::Symbol,
        hash: Hash32::sha256(b"same-set-one"),
        payload: b"same-set-one".to_vec(),
    };
    let second = PackRecord {
        kind: PackKind::Symbol,
        hash: Hash32::sha256(b"same-set-two"),
        payload: b"same-set-two".to_vec(),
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

/// A reader that is answering with a record decides what the record may cost: it is asked about
/// each piece and answers whether it wants the next one, and a record it refuses - larger than an
/// answer may be, or one the process has no room for - is not walked past the piece that was
/// refused. What this reads is a loose record, which is a file of its own; the same read of a
/// record a pack holds is `pack::tests::a_read_stops_at_the_piece_a_caller_does_not_want`.
#[test]
fn a_loose_record_is_read_a_piece_at_a_time_and_stops_when_the_reader_does() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let relative = "symbols/aa/bb/cc";
    let path = repo.dir().join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let payload = vec![b's'; 3 * 64 * 1024];
    fs::write(&path, &payload).unwrap();

    let mut pieces = 0;
    let mut read = 0;
    let here = repo
        .read_record(relative, &mut |piece| {
            pieces += 1;
            read += piece.len();
            Ok(false)
        })
        .unwrap();
    assert!(here, "the loose record was answered as not here");
    assert_eq!(
        pieces, 1,
        "the read went on past the piece that was refused"
    );
    assert_eq!(
        read,
        64 * 1024,
        "a read is a piece of the record, not all of it"
    );

    // And what reads it all gets the record, as one value and as pieces.
    let mut whole = Vec::new();
    assert!(
        repo.read_record(relative, &mut |piece| {
            whole.extend_from_slice(piece);
            Ok(true)
        })
        .unwrap()
    );
    assert_eq!(whole, payload);
    assert_eq!(repo.record_bytes(relative).unwrap().unwrap(), payload);

    // A name this repository does not have is `false`, which is `record_bytes`'s `None`.
    assert!(
        !repo
            .read_record("symbols/aa/bb/absent", &mut |_| Ok(true))
            .unwrap()
    );
    assert_eq!(repo.record_bytes("symbols/aa/bb/absent").unwrap(), None);
}

/// What a reader of `objects/<hash>` gets is the `DSO2` header once and the payload the pack
/// holds, however many pieces the payload is read in.
///
/// A pack stores a record as `version + kind + fields`, without the header a loose file carries
/// ([`crate::store::LooseInputObject::from_payload`]), so the header belongs to the read and not
/// to a piece of it: a header per piece gave a packed object the bytes `DSO2<piece>DSO2<piece>…`,
/// which is a record whose name and content disagree - refused by the check of a ref's target, by
/// a client's `publish_incoming`, and by `arche_client`'s `push_record`, which strips one header
/// and sends the rest as the payload. So the header is written before the first piece and the
/// answer is `DSO2` + the packed payload, which is the same record the loose file held.
#[test]
fn a_packed_object_is_answered_with_its_header_once() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    repo.create_technical_system("app").unwrap();
    // A document is one object, and this one is longer than a piece of a read (64 KiB) - the
    // size a record has to pass for the read to be one of several pieces.
    let text = "x".repeat(200 * 1024);
    let (_, object) = repo
        .set_document_text("technical/app", "position", &text)
        .unwrap();
    repo.pack_arrivals().unwrap();

    let relative = crate::listing::relative_record("objects", object.0);
    assert!(
        !repo.dir().join(&relative).exists(),
        "the loose object is still there, so this read did not come from the pack"
    );
    // What the pack holds under the name: the payload, without the header a loose file carries.
    let packed = crate::pack::find(repo.dir(), PackKind::Object, object.0)
        .unwrap()
        .expect("a record the repository wrote is not in its pack");
    assert!(
        packed.len() > 64 * 1024,
        "the payload is one piece, so this says nothing about a header per piece"
    );
    let mut expected = b"DSO2".to_vec();
    expected.extend_from_slice(&packed);

    // As pieces, with the header ahead of the first one.
    let mut pieces = Vec::new();
    assert!(
        repo.read_record(&relative, &mut |piece| {
            pieces.push(piece.to_vec());
            Ok(true)
        })
        .unwrap(),
        "a record the pack holds was answered as not here"
    );
    assert!(
        pieces.len() > 1,
        "the payload was read in one piece, so this says nothing about a header per piece"
    );
    assert_eq!(pieces[0], b"DSO2", "the read did not begin with a header");
    let answered: Vec<u8> = pieces.concat();
    assert_eq!(
        answered, expected,
        "the header was written once per piece instead of once per object"
    );
    assert_eq!(
        repo.record_bytes(&relative).unwrap().unwrap(),
        expected,
        "the record as one value is not the header and the payload the pack holds"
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

/// A record the repository holds bytes of that are not that record is not a record it has: the next
/// save of it writes it again, and that write is the one step that repairs it. Taking the name for
/// the record instead answers "already stored" about an object nothing can read, a history naming it
/// refused by the server (`verify_record`), and a collection pass could not collect it - and no
/// operation in the workspace would put it right.
#[test]
fn a_record_the_repository_cannot_serve_is_written_again_by_a_save() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let qname = repo.intern("requirement/story/unservable").unwrap();
    let object = Object::ObjectList(ObjectList {
        qname,
        name: repo.intern("unservable").unwrap(),
        parent: repo.intern("requirement/story").unwrap(),
        items: Vec::new(),
    });
    let hash = repo.save_object(&object).unwrap();
    let loose = fanout_path(&repo.dir().join("objects"), hash.0);
    let record = fs::read(&loose).unwrap();
    // A writer killed halfway, an interrupted copy, a file an older version wrote: bytes under the
    // object's name that are not the object.
    fs::write(&loose, b"DSO2\x01\x00a file that names an object it is not").unwrap();
    assert!(
        Object::load(&repo, hash).is_err(),
        "a file that names an object it is not was read as the object"
    );

    assert_eq!(
        repo.save_object(&object).unwrap(),
        hash,
        "the object was stored under another name"
    );
    assert_eq!(
        fs::read(&loose).unwrap(),
        record,
        "saving the object again left the bytes that name it without being it"
    );
    assert!(
        Object::load(&repo, hash).is_ok(),
        "the object a save repaired still cannot be read"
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
