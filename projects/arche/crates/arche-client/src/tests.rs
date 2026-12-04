//! The cases that need two units at once.
//!
//! Everything else lives in the `#[cfg(test)] mod tests` of the unit it pins, so a rule
//! and its regression nail move together. What is left here is about how two units meet:
//! the refs of a transfer read under the lock that writes them, and a busy ref read waited
//! out without holding that lock.

use std::path::PathBuf;

use anyhow::{Result, bail};
use arche_core::{CommitHash, Repository};

use crate::fetch::fetch_over;
use crate::transport::{Failure, RecordListing, ServerBusy, Transport};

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
