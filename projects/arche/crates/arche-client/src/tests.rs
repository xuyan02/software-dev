use std::collections::{HashSet, VecDeque};
use std::io::BufRead;
use std::path::PathBuf;

use anyhow::{Result, bail};
use arche_core::pack::{PackKind, encode_bundle};
use arche_core::{CommitHash, Hash32, Repository, SymbolHash};

use std::io::Cursor;

/// A branch name is a query value, and `&`, `=`, `#` and `%` are legal in one
/// while meaning something else in a URL: concatenated into the request, `a&b`
/// asks about the branch `a`, `feat#x` sends `branch=feat` and drops `after=`,
/// and `100%` is not even a valid encoding. The name therefore crosses the wire
/// encoded, and the cursor - a record name the remote itself listed - as it
/// came.
#[test]
fn a_branch_name_that_holds_a_query_character_crosses_the_wire_encoded() {
    assert_eq!(
        listing_path("http://host/project", Some("a&b"), Some("objects/aa/bb/cc")),
        "http://host/project/files?branch=a%26b&after=objects/aa/bb/cc",
        "a branch name was concatenated into the query"
    );
    assert_eq!(
        listing_path("http://host/project", Some("feat#x"), None),
        "http://host/project/files?branch=feat%23x&after=",
        "a branch name was sent as a fragment"
    );
    assert_eq!(
        listing_path("http://host/project", None, None),
        "http://host/project/files?after="
    );
}

#[test]
fn reads_the_whole_file_list_before_getting_files() {
    let mut text = String::new();
    for index in 0..500 {
        text.push_str(&format!("objects/{index:04}/record\n"));
    }
    text.push_str("END\n");
    let mut reader = Cursor::new(text.into_bytes());
    let listing = read_ssh_file_list(&mut reader).unwrap();
    let files = listing.lines().collect::<Vec<_>>();
    assert_eq!(files.len(), 500);
    assert_eq!(files.last().unwrap(), &"objects/0499/record");
}

/// A listing line is read through the buffer, so a peer that never sends a
/// newline - or names a record with a line of any length - cannot decide how
/// much this process allocates for it.
#[test]
fn a_listing_line_beyond_the_limit_is_refused() {
    let mut reader = Cursor::new(format!("{}\n", "a".repeat(MAX_LISTED_NAME + 1)).into_bytes());
    let error = read_ssh_file_list(&mut reader).expect_err("an unbounded line was accepted");
    assert!(format!("{error:#}").contains("longer than"), "{error:#}");
}

#[test]
fn rejects_a_file_list_that_ends_without_end() {
    let mut reader = Cursor::new(b"objects/0001/record\n".to_vec());
    assert!(read_ssh_file_list(&mut reader).is_err());
}

/// The line bound and the name count are two limits whose product the other
/// end still decides, and the HTTP side bounds the same names by the body that
/// brings them. A listing of many short names is refused here for the same
/// reason: what is read is held as one listing, then queued, then checked
/// against the names already seen.
#[test]
fn a_listing_beyond_the_byte_budget_is_refused() {
    let name = format!("objects/ab/cd/{}\n", "ab".repeat(32));
    let mut text = String::new();
    while text.len() <= 1024 {
        text.push_str(&name);
    }
    text.push_str("END\n");
    let mut reader = Cursor::new(text.into_bytes());
    let error = read_ssh_listing(&mut reader, None, 1024, "ssh fetch file list")
        .expect_err("a listing larger than its budget was accepted");
    assert!(format!("{error:#}").contains("larger than"), "{error:#}");
}

/// A listing that fits the budget is read whole, including the first line when
/// the caller has already read it.
#[test]
fn a_listing_within_the_budget_is_read_whole() {
    let text = "objects/ab/cd/first\nsymbols/ab/cd/second\nEND\n";
    let mut reader = Cursor::new(text.as_bytes());
    let mut already = Cursor::new(text.as_bytes());
    let mut first = String::new();
    already.read_line(&mut first).unwrap();
    let listing =
        read_ssh_listing(&mut reader, None, MAX_LISTING_BODY, "ssh fetch file list").unwrap();
    assert_eq!(listing.lines().count(), 2);
    let listing = read_ssh_listing(
        &mut already,
        Some(first.trim_end()),
        MAX_LISTING_BODY,
        "ssh fetch file list",
    )
    .unwrap();
    assert_eq!(
        listing, "objects/ab/cd/first\nsymbols/ab/cd/second\n",
        "the first line the caller read was not part of the listing"
    );
}

/// A listing command that cannot answer gives one `ERR ...` line and no `END`, and the
/// session goes on with the next command: the line is the answer, not a name. A reader
/// that took it as a name and went on waiting for `END` would wait for a line the other
/// end never sends while that end waits for a command this one still holds the session
/// open for - both blocked, with nothing to end either.
#[test]
fn a_listing_refused_by_the_remote_ends_the_read() {
    /// An answer that is one refusal line and then nothing more: the other end has not
    /// closed its side, so the only thing a reader can do wrong here is ask again.
    struct RefusalThenTheNextCommand(Option<&'static [u8]>);

    impl std::io::Read for RefusalThenTheNextCommand {
        fn read(&mut self, _bytes: &mut [u8]) -> std::io::Result<usize> {
            panic!("the reader waited for END after the remote refused the listing")
        }
    }

    impl std::io::BufRead for RefusalThenTheNextCommand {
        fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
            match self.0 {
                Some(line) => Ok(line),
                None => panic!("the reader waited for END after the remote refused the listing"),
            }
        }

        fn consume(&mut self, amount: usize) {
            let line = self.0.expect("a consumed line was there to consume");
            let rest = &line[amount..];
            self.0 = (!rest.is_empty()).then_some(rest);
        }
    }

    let refusal = "ERR the refs of this repository cannot be read\n";
    let mut reader = RefusalThenTheNextCommand(Some(refusal.as_bytes()));
    let error = read_ssh_listing(&mut reader, None, MAX_LISTING_BODY, "ssh fetch refs")
        .expect_err("a refusal was read as a listing");
    let message = format!("{error:#}");
    assert!(
        message.contains("cannot be read"),
        "the words of the refusal were not reported: {message}"
    );

    // The same rule for the whole-listing shape the same read serves, and for a page
    // whose first line the caller had already read.
    let mut reader = RefusalThenTheNextCommand(Some(refusal.as_bytes()));
    let error = read_ssh_file_list(&mut reader).expect_err("a refusal was read as a listing");
    assert!(format!("{error:#}").contains("cannot be read"), "{error:#}");
}

/// The remote names where a page ends, so the transfer checks that the place
/// actually moved: a page whose cursor does not go past the one it was asked
/// with would ask for itself again, for ever.
#[test]
fn a_listing_cursor_that_does_not_move_is_refused() {
    let first = "objects/ab/cd/one".to_owned();
    assert_eq!(
        next_listing_cursor(None, Some(first.clone())).unwrap(),
        Some(first.clone())
    );
    assert_eq!(
        next_listing_cursor(
            Some("objects/ab/cd/one"),
            Some("objects/ab/cd/two".to_owned())
        )
        .unwrap(),
        Some("objects/ab/cd/two".to_owned())
    );
    assert_eq!(
        next_listing_cursor(Some("objects/ab/cd/one"), None).unwrap(),
        None
    );

    let error = next_listing_cursor(Some("objects/ab/cd/one"), Some(first))
        .expect_err("a cursor that did not move was followed");
    assert!(format!("{error:#}").contains("not past"), "{error:#}");
    let error = next_listing_cursor(
        Some("objects/ab/cd/two"),
        Some("objects/ab/cd/one".to_owned()),
    )
    .expect_err("a cursor that moved backwards was followed");
    assert!(format!("{error:#}").contains("not past"), "{error:#}");
}

/// A peer that keeps answering "there is more" must not decide how long the
/// transfer runs: the pages of one listing have a budget, and running out of it
/// fails the transfer instead of ending it early.
#[test]
fn a_listing_that_does_not_end_runs_out_of_pages() {
    let mut pages = 0;
    for _ in 0..MAX_LISTING_PAGES {
        count_listing_page(&mut pages).unwrap();
    }
    let error = count_listing_page(&mut pages).expect_err("a listing that never ended");
    assert!(format!("{error:#}").contains("did not end"), "{error:#}");
}

/// A page names the names after the cursor it was asked with, so a name at or
/// before that cursor is one the transfer has already passed - fetched, or
/// found it has - and a page that lists such names again cannot make it fetch
/// them a second time.
#[test]
fn a_name_the_transfer_has_passed_is_not_queued_again() {
    let mut pending = VecDeque::new();
    let mut seen = HashSet::new();
    extend_pending(
        &mut pending,
        &mut seen,
        [
            "objects/aa/one",
            "objects/bb/two",
            "objects/cc/three",
            "objects/cc/three",
        ],
        Some("objects/bb/two"),
    )
    .unwrap();
    assert_eq!(
        pending.iter().map(String::as_str).collect::<Vec<_>>(),
        ["objects/cc/three"],
        "a name the transfer had passed was queued, or a name of the page twice"
    );
}

/// What a pull decides before it reads a listing is only whether the remote has
/// the branch at all; everything else - which of its records are here - is
/// answered by walking that branch's listing (`Repository::branch_record_listing`
/// names every commit of the chain and every object of their snapshots), one stat
/// per name, asking only for what is missing. A judgement taken before the
/// listing cannot answer for that set: walking the history instead decodes every
/// commit and looks up every entry of every snapshot, entries repeated across
/// commits included, on every pull.
#[test]
fn a_branch_the_remote_does_not_name_has_nothing_to_carry() {
    let head = CommitHash(Hash32::sha256(b"a tip the remote lists"));
    let refs = vec![("main".to_owned(), head)];
    assert!(branch_named_by_the_remote(Some("main"), &refs));
    assert!(
        !branch_named_by_the_remote(Some("feature"), &refs),
        "a branch the remote does not name was given a listing to read"
    );
    assert!(
        branch_named_by_the_remote(None, &refs),
        "a transfer that asked for every record was told there is nothing to carry"
    );
}

/// A branch-scoped listing is one listing only while the branch it is computed
/// from stays put, and a ref is pointed only at a tip the listing it was read
/// against names. The first is a branch's own tip and never another branch's; the
/// second is what keeps a branch that moved under a walk - or a walk of every
/// record, which is computed from the record trees and not from the refs - from
/// being pointed at a tip whose records may have been listed by no page.
#[test]
fn a_listing_is_the_one_it_was_computed_from() {
    let first = CommitHash(Hash32::sha256(b"the tip the pages started from"));
    let second = CommitHash(Hash32::sha256(b"the tip the branch was rewritten to"));
    let before = vec![("main".to_owned(), first), ("other".to_owned(), first)];
    assert!(!listing_branch_moved("main", &before, &before));
    assert_eq!(listed_tip(&before, "main"), Some(first));

    let mut tip_moved = before.clone();
    tip_moved[0].1 = second;
    assert!(
        listing_branch_moved("main", &before, &tip_moved),
        "a branch listing whose tip moved was read as the same listing"
    );
    assert!(
        listed_tip(&tip_moved, "main") != Some(first),
        "a tip that moved was read as the tip the pages were computed under"
    );

    let mut other_moved = before.clone();
    other_moved[1].1 = second;
    assert!(
        !listing_branch_moved("main", &before, &other_moved),
        "a branch-scoped walk was restarted because another branch moved"
    );
    assert_eq!(
        listed_tip(&other_moved, "main"),
        Some(first),
        "a branch whose own tip stayed put was not pointed because another moved"
    );

    let branch_gone = vec![("main".to_owned(), first)];
    assert!(
        listing_branch_moved("other", &before, &branch_gone),
        "a branch the listing no longer names was read as unchanged"
    );
    assert_eq!(
        listed_tip(&branch_gone, "other"),
        None,
        "a branch the listing does not name was pointed from another branch's tip"
    );
}

/// A listing taken again after a collection pass names the records the earlier
/// walk already staged. Which ones is read from the staging area itself, one stat
/// per name: holding their names would make the transfer hold every name it
/// carried - the whole repository for a `clone` - which is what the paged listing
/// exists to avoid.
#[test]
fn a_record_this_transfer_staged_is_not_asked_for_again() {
    use tempfile::TempDir;

    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let staging = FetchStaging::new(&repo).unwrap();
    let relative = format!("symbols/ab/{}", "ab".repeat(32));
    assert!(!staging.holds(&relative).unwrap(), "nothing was staged yet");
    staging.stage(&relative, b"a staged record").unwrap();
    assert!(
        staging.holds(&relative).unwrap(),
        "a record this transfer staged was asked for again"
    );
    assert!(!staging.holds("symbols/cd/cd").unwrap());
    assert!(
        !staging.holds("../config").unwrap(),
        "a name outside the record trees was answered as staged"
    );
}

/// A branch the remote deleted - Foundry deletes one after every merge - used to
/// leave `refs/remotes/origin/<branch>` behind, and that ref is the value a push
/// sends as the one the remote branch must still have: every later push of the
/// branch failed with "ref changed", and the `arche pull` that error asks for
/// touched nothing, because a pull only moves the refs its listing names. What the
/// listing no longer names goes with the branch.
#[test]
fn a_branch_the_remote_no_longer_lists_loses_its_remote_tracking_ref() {
    use tempfile::TempDir;

    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let head = repo.head_commit().unwrap();
    repo.set_ref("refs/remotes/origin/merged", head).unwrap();
    repo.set_ref("refs/remotes/origin/main", head).unwrap();

    let staging = FetchStaging::new(&repo).unwrap();
    // The listing is applied under the lock it is read under; a test takes it the
    // same way the transfer does.
    let remotes = repo.lock_remote_refs().unwrap();
    let stale = staging
        .publish_and_point_at(
            &remotes,
            &[("main".to_owned(), head)],
            &[("main".to_owned(), head)],
            None,
            true,
        )
        .unwrap();
    drop(staging);

    assert!(
        stale.is_empty(),
        "a branch whose listing was read against its own tip was left behind: {stale:?}"
    );
    assert_eq!(
        repo.ref_hash("refs/remotes/origin/merged").unwrap(),
        None,
        "a branch the remote no longer has kept its remote-tracking ref"
    );
    assert_eq!(
        repo.ref_hash("refs/remotes/origin/main").unwrap(),
        Some(head),
        "a branch the remote still lists lost its remote-tracking ref"
    );
}

/// A transfer reads the ref listing it applies under the lock that also covers
/// writing the refs: that is what keeps a listing older than another transfer's
/// write from pruning the branch ref that transfer just wrote.
#[test]
fn a_transfer_reads_the_refs_under_the_lock_that_writes_them() {
    struct LockedTransport {
        head: CommitHash,
        lock: PathBuf,
        reads: usize,
    }

    impl Transport for LockedTransport {
        fn refs(&mut self, failure: Failure) -> Result<Vec<(String, CommitHash)>> {
            self.reads += 1;
            // The first read is the one that may explain a failed answer; the read that
            // applies the refs happens under the lock and must not read a body.
            assert_eq!(
                failure == Failure::Explained,
                self.reads == 1,
                "the refs were read with the wrong amount of the answer allowed"
            );
            // The refs this transfer applies are the last ones it reads, and that
            // read is the step with writing them.
            if self.reads > 1 {
                assert!(
                    arche_core::util::try_lock_file(&self.lock)?.is_none(),
                    "the refs were read without the lock that writes them"
                );
            }
            Ok(vec![("main".to_owned(), self.head)])
        }

        fn listing(
            &mut self,
            _branch: Option<&str>,
            _after: Option<&str>,
        ) -> Result<RecordListing> {
            Ok(RecordListing::Names {
                listing: String::new(),
                next: None,
                scoped: true,
            })
        }

        fn record(&mut self, relative: &str) -> Result<Option<Vec<u8>>> {
            bail!("a listing with no names asked for {relative}")
        }

        fn source(&mut self) -> Result<Option<String>> {
            Ok(None)
        }

        fn comments(&mut self) -> Result<Option<Vec<u8>>> {
            Ok(None)
        }
    }

    use tempfile::TempDir;

    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let head = repo.head_commit().unwrap();
    let mut transport = LockedTransport {
        head,
        lock: repo.dir().join("remotes.lock"),
        reads: 0,
    };
    fetch_over(&repo, None, &mut transport).unwrap();
    assert_eq!(
        transport.reads, 2,
        "the transfer did not read the refs twice"
    );
    assert_eq!(
        repo.ref_hash("refs/remotes/origin/main").unwrap(),
        Some(head),
        "the branch the remote names was not pointed"
    );
}

/// The refs a transfer writes from are read under the lock that writes them, but the wait a
/// busy server asks for is not part of that step: the answer says that nothing of the
/// request was done, so it is sent again - and the wait before that attempt is spent with
/// the lock released, so another `fetch`, `pull` or `push` of this workspace waits for one
/// ref request rather than for the remote's whole retry schedule.
#[test]
fn a_busy_ref_read_is_waited_out_without_holding_the_lock_that_writes_the_refs() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, mpsc};

    struct BusyTransport {
        head: CommitHash,
        lock: PathBuf,
        reads: usize,
        /// Set by the transfer that took the lock while this one waited for its next attempt.
        waited_outside: Arc<AtomicBool>,
        /// Told that the read under the lock was answered as busy, so the lock is free.
        busy: mpsc::Sender<()>,
    }

    impl Transport for BusyTransport {
        fn refs(&mut self, _failure: Failure) -> Result<Vec<(String, CommitHash)>> {
            self.reads += 1;
            let refs = vec![("main".to_owned(), self.head)];
            match self.reads {
                // The first read of a transfer is not the one it writes from: it is made
                // before the lock, as everything that waits on the remote is.
                1 => Ok(refs),
                // The read the refs are written from, answered the way a full server does:
                // nothing of this request was done, and it can be sent again.
                2 => {
                    assert!(
                        arche_core::util::try_lock_file(&self.lock)?.is_none(),
                        "the refs were read without the lock that writes them"
                    );
                    self.busy.send(()).unwrap();
                    Err(ServerBusy::new("fetch refs", "too many connections".to_owned()).into())
                }
                // The same read, sent again. The lock was free while the client waited for
                // the next attempt - so the transfer that was waiting on it could have
                // written the refs, which is why the lock may not cover the wait.
                _ => {
                    assert!(
                        arche_core::util::try_lock_file(&self.lock)?.is_none(),
                        "the refs were read without the lock that writes them"
                    );
                    assert!(
                        self.waited_outside.load(Ordering::SeqCst),
                        "the wait between two attempts of a busy read was spent holding the \
                         lock that writes the refs"
                    );
                    Ok(refs)
                }
            }
        }

        fn listing(
            &mut self,
            _branch: Option<&str>,
            _after: Option<&str>,
        ) -> Result<RecordListing> {
            Ok(RecordListing::Names {
                listing: String::new(),
                next: None,
                scoped: true,
            })
        }

        fn record(&mut self, relative: &str) -> Result<Option<Vec<u8>>> {
            bail!("a transfer with no branch asked for {relative}")
        }

        fn source(&mut self) -> Result<Option<String>> {
            Ok(None)
        }

        fn comments(&mut self) -> Result<Option<Vec<u8>>> {
            Ok(None)
        }
    }

    use tempfile::TempDir;

    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let head = repo.head_commit().unwrap();
    let (busy, was_busy) = mpsc::channel();
    let waited_outside = Arc::new(AtomicBool::new(false));
    let waiting = {
        let repo = repo.clone();
        let waited_outside = Arc::clone(&waited_outside);
        std::thread::spawn(move || {
            was_busy.recv().unwrap();
            // The attempt that was refused gave the lock back, so another transfer gets it
            // while the client waits for its next attempt.
            let held = repo.lock_remote_refs().unwrap();
            waited_outside.store(true, Ordering::SeqCst);
            drop(held);
        })
    };
    let mut transport = BusyTransport {
        head,
        lock: repo.dir().join("remotes.lock"),
        reads: 0,
        waited_outside: Arc::clone(&waited_outside),
        busy,
    };
    fetch_over(&repo, None, &mut transport).unwrap();
    waiting.join().unwrap();
    assert_eq!(
        transport.reads, 3,
        "the read that was answered busy was not sent again"
    );
    assert_eq!(
        repo.ref_hash("refs/remotes/origin/main").unwrap(),
        Some(head),
        "the branch the remote named was not pointed"
    );
}

/// A push publishes a branch and records the tip it left on the remote: that ref is
/// what the next push sends as the branch's `expected`, so a workspace that pushed
/// and did not fetch in between would otherwise judge its own move as another
/// client's and be refused.
#[test]
fn a_local_push_records_the_tip_it_left_on_the_remote() {
    use tempfile::TempDir;

    let remote_dir = TempDir::new().unwrap();
    let remote = Repository::init(remote_dir.path()).unwrap();
    remote.create_technical_system("app").unwrap();
    remote.add_all().unwrap();
    remote.commit_index("init", true).unwrap();
    let workspace = TempDir::new().unwrap();
    let repo = clone_from(
        remote_dir.path().to_str().unwrap(),
        workspace.path().join("clone"),
        Some("main"),
    )
    .unwrap();
    repo.create_technical_system("main").unwrap();
    repo.add_all().unwrap();
    let head = repo.commit_index("init", true).unwrap();

    push(&repo, false).unwrap();
    assert_eq!(
        remote.ref_hash("refs/heads/main").unwrap(),
        Some(head),
        "the push did not move the remote branch"
    );
    assert_eq!(
        repo.ref_hash("refs/remotes/origin/main").unwrap(),
        Some(head),
        "the push did not record the tip it left on the remote"
    );

    // A second push with no fetch in between publishes nothing and is not refused.
    repo.comment_add("technical/main", "一条评论").unwrap();
    push(&repo, false).unwrap();
}

/// A push from a local path copies record trees, and a pack is the one file it must not
/// copy: the pack's format belongs to the repository that holds it, so a workspace holding
/// the current (indexed) packs pushing into a repository prepared with
/// `arche repack --legacy` would leave that repository with a v2 pack its server cannot read,
/// while the push reports success. What the push carries is published in the remote's format
/// instead.
#[test]
fn a_local_push_writes_the_packs_it_carries_in_the_remotes_format() {
    use tempfile::TempDir;

    fn packs_of(repo: &Repository) -> Vec<PathBuf> {
        let dir = repo.dir().join("packs");
        std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect()
    }

    let remote_dir = TempDir::new().unwrap();
    let remote = Repository::init(remote_dir.path()).unwrap();
    remote.create_technical_system("app").unwrap();
    remote.add_all().unwrap();
    remote.commit_index("init", true).unwrap();
    // The remote is prepared for a server that cannot read the indexed pack.
    assert!(remote.repack_legacy().unwrap() > 0);

    let workspace = TempDir::new().unwrap();
    let repo = clone_from(
        remote_dir.path().to_str().unwrap(),
        workspace.path().join("clone"),
        Some("main"),
    )
    .unwrap();
    // A clone holds the current format itself: a repository's packs are its own format, and
    // reading a repository prepared the other way does not convert the reader either.
    assert!(
        packs_of(&repo)
            .iter()
            .all(|path| arche_core::pack::is_indexed(path).unwrap()),
        "the clone was not written in the current format"
    );

    repo.create_technical_system("main").unwrap();
    repo.add_all().unwrap();
    let head = repo.commit_index("init", true).unwrap();
    push(&repo, false).unwrap();

    assert_eq!(
        remote.ref_hash("refs/heads/main").unwrap(),
        Some(head),
        "the push did not move the remote branch"
    );
    let packs = packs_of(&remote);
    assert!(!packs.is_empty());
    assert!(
        packs
            .iter()
            .all(|path| !arche_core::pack::is_indexed(path).unwrap()),
        "the push carried the workspace's pack format onto a remote prepared for v1"
    );
    let carried = repo.find_by_qname("technical/main").unwrap();
    assert!(
        remote.has_record(PackKind::Object, carried.0).unwrap(),
        "the object the push carried is not served by the remote"
    );
}

/// The tip a push records is another answer about the remote's branch set, so it is
/// written in the same step a transfer applies a listing: a lock held by a transfer
/// from reading the refs to writing them keeps the push waiting, instead of letting
/// the transfer overwrite (or prune) a tip the push has already published.
#[test]
fn recording_a_pushed_tip_waits_for_the_lock_the_refs_are_read_under() {
    use std::sync::mpsc;
    use std::time::Duration;
    use tempfile::TempDir;

    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let head = repo.head_commit().unwrap();

    // A transfer holds the lock from the moment it reads the remote's refs.
    let remotes = repo.lock_remote_refs().unwrap();
    let (done, finished) = mpsc::channel();
    let writer = repo.clone();
    let push = std::thread::spawn(move || {
        let result = record_pushed_branch(&writer, "code/task", head);
        done.send(()).unwrap();
        result
    });
    assert!(
        finished.recv_timeout(Duration::from_millis(200)).is_err(),
        "the pushed tip was recorded while a transfer held the lock it reads refs under"
    );
    drop(remotes);
    finished
        .recv_timeout(Duration::from_secs(30))
        .expect("the pushed tip was never recorded once the lock was released");
    push.join().unwrap().unwrap();
    assert_eq!(
        repo.ref_hash("refs/remotes/origin/code/task").unwrap(),
        Some(head),
        "the tip the push published was not recorded"
    );
}

#[test]
fn push_bundle_only_contains_the_current_branch() {
    use tempfile::TempDir;

    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    repo.create_technical_system("main").unwrap();
    repo.add_all().unwrap();
    let main_commit = repo.commit_index("main", false).unwrap();
    repo.set_ref("refs/remotes/origin/main", main_commit)
        .unwrap();

    repo.branch_create("unrelated").unwrap();
    repo.checkout("unrelated", false).unwrap();
    let (other_qname, _) = repo.create_technical_system("other").unwrap();
    repo.add_all().unwrap();
    let unrelated_commit = repo.commit_index("unrelated", false).unwrap();
    let unrelated_object = repo
        .find_by_qname(&repo.resolve(other_qname).unwrap())
        .unwrap();

    repo.checkout("main", false).unwrap();
    repo.create_technical_system("local").unwrap();
    repo.add_all().unwrap();
    let local_commit = repo.commit_index("local", false).unwrap();

    let bundle = build_push_bundle(&repo, false).unwrap();
    assert_eq!(bundle.refs.len(), 1);
    assert_eq!(bundle.refs[0].branch, "main");
    assert_eq!(bundle.refs[0].new, local_commit);
    assert!(
        bundle
            .records
            .iter()
            .any(|record| record.kind == PackKind::Commit && record.hash == local_commit.0)
    );
    assert!(
        !bundle
            .records
            .iter()
            .any(|record| record.kind == PackKind::Commit && record.hash == unrelated_commit.0)
    );
    assert!(
        !bundle
            .records
            .iter()
            .any(|record| { record.kind == PackKind::Object && record.hash == unrelated_object.0 })
    );
}

/// A push reads the records it sends by name, so a record that lives in a pack - what
/// every record of a repository that has been pushed or fetched is - is carried
/// without the pack: what the bundle holds is the commits and objects the branch
/// reaches and the symbol store, and nothing of the repository's size.
#[test]
fn a_push_bundle_is_read_by_record_name_out_of_the_pack() {
    use tempfile::TempDir;

    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    repo.create_technical_system("packed").unwrap();
    repo.add_all().unwrap();
    let tip = repo.commit_index("packed", false).unwrap();
    // Every record of the commit is in one pack from here on: the loose files the old
    // bundle builder scanned are gone.
    repo.repack().unwrap();
    let (qname, object) = {
        let qname = SymbolHash::of("technical/packed");
        (
            qname,
            repo.find_by_qname(&repo.resolve(qname).unwrap()).unwrap(),
        )
    };

    let bundle = build_push_bundle(&repo, false).unwrap();
    assert_eq!(bundle.refs.len(), 1);
    assert_eq!(bundle.refs[0].new, tip);
    let record = |kind: PackKind, hash: Hash32| {
        bundle
            .records
            .iter()
            .find(|record| record.kind == kind && record.hash == hash)
            .unwrap_or_else(|| panic!("{kind:?} {hash:?} is not in the bundle"))
    };
    assert!(!record(PackKind::Commit, tip.0).payload.is_empty());
    assert!(!record(PackKind::Object, object.0).payload.is_empty());
    assert!(
        bundle
            .records
            .iter()
            .any(|record| record.kind == PackKind::Symbol && record.hash == qname.0),
        "the symbol store is sent whole"
    );
    // An object travels as the payload of its pack record, not as the loose file:
    // the server puts the `DSO2` prefix back on (`bundle_record`).
    assert!(
        !bundle
            .records
            .iter()
            .any(|record| record.payload.starts_with(b"DSO2")),
        "an object payload carried its loose file prefix"
    );
    assert!(
        !bundle
            .records
            .iter()
            .any(|record| record.kind == PackKind::Pack),
        "the pack itself was sent instead of the records it holds"
    );
    // What the bundle encodes is what the remote decodes: the same records arrive
    // under the same names.
    let decoded = arche_core::pack::decode_bundle(&encode_bundle(&bundle)).unwrap();
    assert_eq!(decoded.records.len(), bundle.records.len());
}

use crate::clone::clone_from;
use crate::fetch::FetchStaging;
use crate::fetch::branch_named_by_the_remote;
use crate::fetch::fetch_over;
use crate::fetch::listing_branch_moved;
use crate::push::build_push_bundle;
use crate::push::push;
use crate::push::record_pushed_branch;
use crate::transport::Failure;
use crate::transport::MAX_LISTED_NAME;
use crate::transport::MAX_LISTING_BODY;
use crate::transport::MAX_LISTING_PAGES;
use crate::transport::RecordListing;
use crate::transport::ServerBusy;
use crate::transport::Transport;
use crate::transport::count_listing_page;
use crate::transport::extend_pending;
use crate::transport::listed_tip;
use crate::transport::listing_path;
use crate::transport::next_listing_cursor;
use crate::transport::ssh::read_ssh_file_list;
use crate::transport::ssh::read_ssh_listing;
