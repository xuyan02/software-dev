use super::*;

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
