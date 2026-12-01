//! A transfer may not hold the maintenance lock while it waits on the remote.

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use arche_core::Repository;
use tempfile::TempDir;

/// The one record the stub remote serves.
fn served_record() -> String {
    format!("symbols/ab/cd/{}", "ab".repeat(32))
}

/// A remote that answers a fetch, except for `/comments`: that response waits
/// until the test releases it, which keeps the transfer in flight.
fn stalling_remote() -> (SocketAddr, Arc<(Mutex<bool>, Condvar)>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let remote_gate = Arc::clone(&gate);
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let gate = Arc::clone(&remote_gate);
            thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request_line = String::new();
                if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
                    return;
                }
                loop {
                    let mut header = String::new();
                    if reader.read_line(&mut header).unwrap_or(0) == 0 {
                        return;
                    }
                    if header.trim().is_empty() {
                        break;
                    }
                }
                let path = request_line.split_whitespace().nth(1).unwrap_or_default();
                if path.ends_with("/comments") {
                    // The transfer sits in this read until the test lets go.
                    let (lock, condvar) = &*gate;
                    let mut released = lock.lock().unwrap();
                    while !*released {
                        released = condvar.wait(released).unwrap();
                    }
                }
                let listing = format!("{}\n", served_record());
                let (status, body): (&str, &[u8]) = if path.contains("/files/") {
                    ("200 OK", b"staged-record")
                } else if path.ends_with("/files") {
                    ("200 OK", listing.as_bytes())
                } else if path.ends_with("/refs") {
                    ("200 OK", b"")
                } else {
                    ("404 Not Found", b"")
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(body);
            });
        }
    });
    (address, gate)
}

fn open_with_remote(root: &std::path::Path, url: &str) -> Repository {
    let repo = Repository::init(root).unwrap();
    repo.set_remote(url).unwrap();
    Repository::open(root).unwrap()
}

/// The maintenance lock is what a collection pass queues on, so it may only
/// cover the local work that has to stay together - never a transfer whose
/// duration the remote decides. A fetch stalled in a read must not stop `gc`.
#[test]
fn a_stalled_fetch_does_not_hold_a_collection_pass_off() {
    let (address, gate) = stalling_remote();
    let temp = TempDir::new().unwrap();
    let url = format!("http://{address}/repo");
    open_with_remote(temp.path(), &url);

    let fetcher = {
        let root = temp.path().to_path_buf();
        thread::spawn(move || {
            let repo = Repository::open(&root).unwrap();
            arche_client::fetch(&repo)
        })
    };
    // Let the transfer reach the response the remote is holding.
    thread::sleep(Duration::from_millis(300));

    let (done, collected) = mpsc::channel();
    let collector = {
        let root = temp.path().to_path_buf();
        thread::spawn(move || {
            let repo = Repository::open(&root).unwrap();
            done.send(repo.gc().unwrap()).unwrap();
        })
    };
    let collected = collected.recv_timeout(Duration::from_secs(2));
    // Release the transfer either way, so a failure does not leave it stuck.
    let (lock, condvar) = &*gate;
    *lock.lock().unwrap() = true;
    condvar.notify_all();
    assert!(
        collected.is_ok(),
        "gc waited for a transfer that was still in a network read"
    );
    fetcher.join().unwrap().unwrap();
    collector.join().unwrap();
}

/// The downloaded records are staged outside the record trees and published
/// under the maintenance lock, so a finished transfer leaves them in the tree
/// and nothing behind in `incoming/`.
#[test]
fn a_fetch_publishes_what_it_staged() {
    let (address, gate) = stalling_remote();
    *gate.0.lock().unwrap() = true;
    let temp = TempDir::new().unwrap();
    let url = format!("http://{address}/repo");
    let repo = open_with_remote(temp.path(), &url);

    arche_client::fetch(&repo).unwrap();

    let relative = served_record();
    let hash = arche_core::Hash32::from_hex(relative.rsplit('/').next().unwrap()).unwrap();
    assert!(
        repo.has_record(arche_core::pack::PackKind::Symbol, hash)
            .unwrap(),
        "the fetched record never reached the record tree"
    );
    let staged = std::fs::read_dir(repo.dir().join("incoming"))
        .map(|entries| entries.count())
        .unwrap_or(0);
    assert_eq!(staged, 0, "the finished transfer left a staging area");
}

/// A remote whose listing names one record and paths outside the record trees.
///
/// Everything but the listing answers with a body, so a name that escapes the
/// record trees is written rather than refused by a missing response.
fn traversing_remote() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request_line = String::new();
                if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
                    return;
                }
                loop {
                    let mut header = String::new();
                    if reader.read_line(&mut header).unwrap_or(0) == 0 {
                        return;
                    }
                    if header.trim().is_empty() {
                        break;
                    }
                }
                let path = request_line.split_whitespace().nth(1).unwrap_or_default();
                let (status, body): (&str, Vec<u8>) = if path.ends_with("/files") {
                    let listing = format!("{}\n../../HEAD\n", served_record());
                    ("200 OK", listing.into_bytes())
                } else if path.ends_with("/refs") {
                    ("200 OK", Vec::new())
                } else if path.ends_with("/comments") || path.ends_with("/source") {
                    ("404 Not Found", Vec::new())
                } else {
                    // The record, and the answer to a name that left the trees.
                    ("200 OK", b"overwritten".to_vec())
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(&body);
            });
        }
    });
    address
}

/// The names in a listing come from the remote, so one that leaves the record
/// trees is not written: the staging area is inside `.arche`, and `..` would let
/// the other end overwrite a ref, a table or `config` instead of a record. The
/// records the listing does name still arrive.
#[test]
fn a_listing_name_outside_the_record_trees_is_not_written() {
    let address = traversing_remote();
    let temp = TempDir::new().unwrap();
    let url = format!("http://{address}/repo");
    let repo = open_with_remote(temp.path(), &url);
    let head = repo.head_commit().unwrap();

    arche_client::fetch(&repo).unwrap();

    assert_eq!(
        repo.head_commit().unwrap(),
        head,
        "a listing name reached HEAD outside the record trees"
    );
    let relative = served_record();
    let hash = arche_core::Hash32::from_hex(relative.rsplit('/').next().unwrap()).unwrap();
    assert!(
        repo.has_record(arche_core::pack::PackKind::Symbol, hash)
            .unwrap(),
        "the record the listing named was dropped with the name that did not"
    );
}

/// A transfer that is killed cannot discard its own staging area, and nothing
/// else looks inside `incoming/`: the next transfer reclaims it, because its
/// lease has no holder left.
#[test]
fn a_fetch_reclaims_the_staging_area_of_a_killed_transfer() {
    let (address, gate) = stalling_remote();
    *gate.0.lock().unwrap() = true;
    let temp = TempDir::new().unwrap();
    let url = format!("http://{address}/repo");
    let repo = open_with_remote(temp.path(), &url);

    let incoming = repo.dir().join("incoming");
    let abandoned = incoming.join("fetch-1-1");
    std::fs::create_dir_all(abandoned.join("objects/ab/cd")).unwrap();
    std::fs::write(
        abandoned.join("objects/ab/cd").join("ab".repeat(32)),
        b"DSO2x",
    )
    .unwrap();
    std::fs::write(incoming.join("fetch-1-1.lock"), b"").unwrap();

    arche_client::fetch(&repo).unwrap();

    assert!(
        !abandoned.exists(),
        "the transfer left the area of a killed transfer in place"
    );
    assert!(
        !incoming.join("fetch-1-1.lock").exists(),
        "the transfer left the lease of a killed transfer in place"
    );
}

/// Reclaiming off an area that is still being written would lose the records its
/// transfer has already downloaded: the lease of a running transfer keeps them.
#[test]
fn a_fetch_leaves_a_staging_area_that_still_has_an_owner() {
    let (address, gate) = stalling_remote();
    *gate.0.lock().unwrap() = true;
    let temp = TempDir::new().unwrap();
    let url = format!("http://{address}/repo");
    let repo = open_with_remote(temp.path(), &url);

    let incoming = repo.dir().join("incoming");
    let running = incoming.join("fetch-2-2");
    std::fs::create_dir_all(running.join("symbols/ab/cd")).unwrap();
    let staged = running.join("symbols/ab/cd").join("ab".repeat(32));
    std::fs::write(&staged, b"staged").unwrap();
    let lease = arche_core::util::lock_file(&incoming.join("fetch-2-2.lock")).unwrap();

    arche_client::fetch(&repo).unwrap();

    assert!(
        staged.exists(),
        "the transfer removed the staging area of a transfer that is still running"
    );
    drop(lease);
}

/// A remote that lists a branch name which would leave the refs tree.
///
/// The list is the same one a real server sends (`name<TAB>hash`), so the name
/// is the only untrusted part.
fn ref_traversing_remote() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request_line = String::new();
                if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
                    return;
                }
                loop {
                    let mut header = String::new();
                    if reader.read_line(&mut header).unwrap_or(0) == 0 {
                        return;
                    }
                    if header.trim().is_empty() {
                        break;
                    }
                }
                let path = request_line.split_whitespace().nth(1).unwrap_or_default();
                let hash = "11".repeat(32);
                let (status, body): (&str, Vec<u8>) = if path.ends_with("/refs") {
                    ("200 OK", format!("../../../HEAD\t{hash}\n").into_bytes())
                } else if path.ends_with("/comments") {
                    ("404 Not Found", Vec::new())
                } else {
                    ("200 OK", b"body".to_vec())
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(&body);
            });
        }
    });
    address
}

/// A branch name in a listing becomes `refs/remotes/origin/{name}`, a path under
/// `.arche`: one holding `..` would overwrite `HEAD` instead of a remote-tracking
/// ref. The transfer refuses it before anything is written.
#[test]
fn a_listed_branch_name_outside_the_refs_tree_is_refused() {
    let address = ref_traversing_remote();
    let temp = TempDir::new().unwrap();
    let url = format!("http://{address}/repo");
    let repo = open_with_remote(temp.path(), &url);
    let head = repo.head_commit().unwrap();

    let error = arche_client::fetch(&repo).expect_err("a branch name that leaves the refs tree");

    assert!(
        format!("{error:#}").contains("invalid branch name"),
        "{error:#}"
    );
    assert_eq!(
        repo.head_commit().unwrap(),
        head,
        "a listed branch name wrote HEAD"
    );
    assert!(
        !repo.dir().join("refs/remotes/origin/HEAD").exists(),
        "a listed branch name wrote outside refs/remotes/origin"
    );
}

/// The lease of a killed transfer can outlive its area - the area is removed
/// before the lease goes - so a sweep that only looked at areas would leave the
/// lease in place for the life of the repository.
#[test]
fn a_fetch_reclaims_a_lease_whose_area_is_already_gone() {
    let (address, gate) = stalling_remote();
    *gate.0.lock().unwrap() = true;
    let temp = TempDir::new().unwrap();
    let url = format!("http://{address}/repo");
    let repo = open_with_remote(temp.path(), &url);

    let incoming = repo.dir().join("incoming");
    let orphan = incoming.join("fetch-3-3.lock");
    std::fs::create_dir_all(&incoming).unwrap();
    std::fs::write(&orphan, b"").unwrap();

    arche_client::fetch(&repo).unwrap();

    assert!(
        !orphan.exists(),
        "the transfer left the lease of a killed transfer in place"
    );
}
