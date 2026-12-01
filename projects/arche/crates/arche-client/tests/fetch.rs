//! A transfer may not hold the maintenance lock while it waits on the remote.

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use arche_core::{CommitHash, Hash32, Repository};
use tempfile::TempDir;

/// The text of the one record the stub remote serves.
const SERVED_TEXT: &str = "staged-record";

/// The one record the stub remote serves.
///
/// A symbol is stored under the hash of its text, so the name in the listing and
/// the bytes the remote answers with have to agree: a fetch checks that before it
/// stores a record, the same way a server does when it takes a push.
fn served_record() -> String {
    let hex = arche_core::SymbolHash::of(SERVED_TEXT).to_hex();
    format!("symbols/{}/{}/{}", &hex[..2], &hex[2..4], hex)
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
                    ("200 OK", SERVED_TEXT.as_bytes())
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
                } else if path.ends_with(&served_record()) {
                    // The record the listing named, whose name is the hash of its
                    // text - a fetch checks that before it stores the record.
                    ("200 OK", SERVED_TEXT.as_bytes().to_vec())
                } else {
                    // The answer to a name that left the trees.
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

/// A remote whose ref listing names two branches, while the records of only one
/// of them are on offer.
fn two_branch_remote(carried: &str, elsewhere: &str) -> SocketAddr {
    let refs = format!("main\t{carried}\nother\t{elsewhere}\n");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let refs = refs.clone();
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
                let (status, body): (&str, Vec<u8>) = if path.ends_with("/refs") {
                    ("200 OK", refs.into_bytes())
                } else if path.contains("/files") {
                    // The branch this fetch carries is already here, so its
                    // scoped listing has nothing to add.
                    ("200 OK", Vec::new())
                } else {
                    ("404 Not Found", Vec::new())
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

/// `pull` fetches one branch, while the ref listing it uses names every branch of
/// the remote. Pointing all of them leaves `refs/remotes/origin/<branch>` at a
/// commit this repository never received: `arche checkout <branch>` creates the
/// local branch from that ref and only then fails to read it, and the branch stays
/// unusable because nothing repairs a ref whose commit is not here.
#[test]
fn a_branch_scoped_fetch_points_only_the_branch_it_carried() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let head = repo.head_commit().unwrap();
    let elsewhere = CommitHash(Hash32::sha256(b"a branch this fetch does not carry"));
    let address = two_branch_remote(&head.to_hex(), &elsewhere.to_hex());
    let url = format!("http://{address}/repo");
    repo.set_remote(&url).unwrap();
    let repo = Repository::open(temp.path()).unwrap();

    arche_client::pull(&repo, false, false).unwrap();

    assert_eq!(
        repo.ref_hash("refs/remotes/origin/main").unwrap(),
        Some(head),
        "the branch this fetch carried was not pointed"
    );
    assert_eq!(
        repo.ref_hash("refs/remotes/origin/other").unwrap(),
        None,
        "a branch whose records were not carried was pointed at its remote tip"
    );
    assert!(
        !repo
            .has_record(arche_core::pack::PackKind::Commit, elsewhere.0)
            .unwrap(),
        "the test served a commit it meant to leave out"
    );
}

/// A remote whose listing names a pack file that a repack has already replaced:
/// the first listing names `stale`, that file is gone, and the listing taken
/// afterwards names `fresh`, which holds the same records and is served.
fn repacking_remote(stale: String, fresh: String, pack: Vec<u8>) -> SocketAddr {
    let listings = Arc::new(Mutex::new(0usize));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let listings = Arc::clone(&listings);
            let stale = stale.clone();
            let fresh = fresh.clone();
            let pack = pack.clone();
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
                    let mut count = listings.lock().unwrap();
                    *count += 1;
                    let name = if *count == 1 { &stale } else { &fresh };
                    ("200 OK", format!("packs/{name}.pack\n").into_bytes())
                } else if path.ends_with(&format!("/files/packs/{stale}.pack")) {
                    // The repack replaced it, the way every push does.
                    ("404 Not Found", Vec::new())
                } else if path.ends_with(&format!("/files/packs/{fresh}.pack")) {
                    ("200 OK", pack.clone())
                } else if path.ends_with("/refs") {
                    ("200 OK", Vec::new())
                } else {
                    ("404 Not Found", Vec::new())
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

/// A pack name in a listing is where records were stored when the listing was
/// made, not a record of its own: `arche-server` repacks after every push, which
/// writes a new pack file and removes the old one. A transfer that treats such a
/// name as a record stops at the 404 and fails as a whole, so `arche clone` or
/// `arche fetch` fails at random on a server with push traffic. Asking for the
/// listing again names the pack that holds those records now.
#[test]
fn a_fetch_follows_a_pack_that_a_repack_replaced() {
    // A pack with one symbol in it, as the remote would have written it.
    let source = TempDir::new().unwrap();
    let origin = Repository::init(source.path()).unwrap();
    let qname = origin.intern("technical/repacked").unwrap();
    origin.repack().unwrap();
    let packs = arche_core::util::list_files(&origin.dir().join("packs")).unwrap();
    assert_eq!(packs.len(), 1, "repack left {packs:?}");
    let pack = std::fs::read(&packs[0]).unwrap();
    let fresh = Hash32::sha256(&pack).to_hex();
    let stale = Hash32::sha256(b"the pack the listing named before the repack").to_hex();

    let address = repacking_remote(stale, fresh, pack);
    let temp = TempDir::new().unwrap();
    let url = format!("http://{address}/repo");
    let repo = open_with_remote(temp.path(), &url);

    arche_client::fetch(&repo).unwrap();

    assert!(
        repo.has_packed_record(arche_core::pack::PackKind::Symbol, qname.0)
            .unwrap(),
        "the record in the pack the repack replaced never arrived"
    );
}

/// A remote that answers the pack its own listing named with a server error, the
/// way a server whose record store fails under it does.
fn failing_remote(carried: String) -> SocketAddr {
    let refs = format!("main\t{carried}\n");
    let listing = format!(
        "packs/{}.pack\n",
        Hash32::sha256(b"a pack this server cannot read").to_hex()
    );
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let refs = refs.clone();
            let listing = listing.clone();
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
                let (status, body): (&str, Vec<u8>) = if path.ends_with("/refs") {
                    ("200 OK", refs.into_bytes())
                } else if path.ends_with("/files") {
                    ("200 OK", listing.clone().into_bytes())
                } else if path.contains("/files/packs/") {
                    // The pack the listing just named, which this server fails to
                    // read back.
                    ("500 Internal Server Error", Vec::new())
                } else {
                    ("404 Not Found", Vec::new())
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

/// Only a 404 says the name itself is gone. A 500, a 403 or a 400 is the server
/// saying the request failed, and following it as a stale pack name would drop the
/// records that pack holds and let the transfer finish as if it had succeeded:
/// `arche pull` would report success with `refs/remotes/origin/<branch>` still at
/// its old commit, and `arche clone` would report "remote has no branches" instead
/// of the error the server actually answered.
#[test]
fn a_fetch_does_not_read_a_server_error_as_a_repacked_pack() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let head = repo.head_commit().unwrap();
    let address = failing_remote(head.to_hex());
    let url = format!("http://{address}/repo");
    repo.set_remote(&url).unwrap();
    let repo = Repository::open(temp.path()).unwrap();

    let error = arche_client::fetch(&repo).expect_err("a failed record read was taken as success");

    assert!(
        format!("{error:#}").contains("HTTP 500"),
        "the transfer hid the server's answer: {error:#}"
    );
}

/// A remote whose record answer declares a body far larger than the client
/// accepts, and then sends nothing.
///
/// The declared length is the other end's number: a peer whose framing is buggy,
/// an older version, a proxy that rewrites the response or a corrupted stream can
/// name an amount unrelated to the bytes that follow. Reading it as the size to
/// allocate either waits for bytes that never come or fails the allocation, which
/// in Rust aborts the process instead of returning the error that discards the
/// staging area.
fn oversized_record_remote(declared: u64) -> SocketAddr {
    let record = served_record();
    let listing = format!("{record}\n");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let record = record.clone();
            let listing = listing.clone();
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
                if path.ends_with(&record) {
                    // The declared body is never sent.
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Length: {declared}\r\nConnection: close\r\n\r\n"
                    );
                } else if path.ends_with("/files") {
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        listing.len()
                    );
                    let _ = stream.write_all(listing.as_bytes());
                } else if path.ends_with("/refs") {
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    );
                } else {
                    let _ = write!(
                        stream,
                        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    );
                }
            });
        }
    });
    address
}

/// A body the remote declares is bounded before it becomes an allocation, the
/// same way the server bounds what a client declares: the fetch fails with the
/// limit instead of waiting for a size the remote chose, and the staging area is
/// reclaimed because the failure is an error, not an aborted process.
#[test]
fn a_declared_body_beyond_the_limit_is_refused_before_it_is_allocated() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let address = oversized_record_remote(64 * 1024 * 1024 * 1024);
    let url = format!("http://{address}/repo");
    repo.set_remote(&url).unwrap();
    let repo = Repository::open(temp.path()).unwrap();

    let error = arche_client::fetch(&repo).expect_err("an unbounded body was accepted");

    assert!(
        format!("{error:#}").contains("more than"),
        "the transfer trusted the declared length: {error:#}"
    );
    let staged = std::fs::read_dir(repo.dir().join("incoming"))
        .map(|entries| entries.count())
        .unwrap_or(0);
    assert_eq!(staged, 0, "the refused transfer left a staging area");
}
