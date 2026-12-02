//! A transfer may not hold the maintenance lock while it waits on the remote.

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Condvar, Mutex, mpsc};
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
                // A listing request carries the page cursor in its query, so
                // the route is what is matched and the query what is read.
                let route = path.split('?').next().unwrap_or_default();
                if path.ends_with("/comments") {
                    // The transfer sits in this read until the test lets go.
                    let (lock, condvar) = &*gate;
                    let mut released = lock.lock().unwrap();
                    while !*released {
                        released = condvar.wait(released).unwrap();
                    }
                }
                let listing = format!("{}\n", served_record());
                let (status, body): (&str, &[u8]) = if route.contains("/files/") {
                    ("200 OK", SERVED_TEXT.as_bytes())
                } else if route.ends_with("/files") {
                    ("200 OK", listing.as_bytes())
                } else if route.ends_with("/refs") {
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
/// The names of a listing, as one owned sequence.
///
/// A listing is served page by page from one shared answer
/// ([`arche_core::listing::RecordListing`]), and a test that compares names wants them
/// as values: this is the only place they are copied, so nothing in the code under test
/// can answer a transfer by copying a repository's names.
trait ListingNames {
    fn branch_names(&self, branch: &str) -> Option<Vec<String>>;
}

impl ListingNames for Repository {
    fn branch_names(&self, branch: &str) -> Option<Vec<String>> {
        self.branch_record_listing(branch)
            .unwrap()
            .map(|listing| listing.iter().map(str::to_owned).collect())
    }
}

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
                // A listing request carries the page cursor in its query, so
                // the route is what is matched and the query what is read.
                let route = path.split('?').next().unwrap_or_default();
                let (status, body): (&str, Vec<u8>) = if route.ends_with("/files") {
                    let listing = format!("{}\n../../HEAD\n", served_record());
                    ("200 OK", listing.into_bytes())
                } else if route.ends_with("/refs") {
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
                // A listing request carries the page cursor in its query, so
                // the route is what is matched and the query what is read.
                let route = path.split('?').next().unwrap_or_default();
                let hash = "11".repeat(32);
                let (status, body): (&str, Vec<u8>) = if route.ends_with("/refs") {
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
                // A listing request carries the page cursor in its query, so
                // the route is what is matched and the query what is read.
                let route = path.split('?').next().unwrap_or_default();
                let (status, body): (&str, Vec<u8>) = if route.ends_with("/refs") {
                    ("200 OK", refs.into_bytes())
                } else if route.contains("/files") {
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
                // A listing request carries the page cursor in its query, so
                // the route is what is matched and the query what is read.
                let route = path.split('?').next().unwrap_or_default();
                let (status, body): (&str, Vec<u8>) = if route.ends_with("/files") {
                    let mut count = listings.lock().unwrap();
                    *count += 1;
                    let name = if *count == 1 { &stale } else { &fresh };
                    ("200 OK", format!("packs/{name}.pack\n").into_bytes())
                } else if path.ends_with(&format!("/files/packs/{stale}.pack")) {
                    // The repack replaced it, the way every push does.
                    ("404 Not Found", Vec::new())
                } else if path.ends_with(&format!("/files/packs/{fresh}.pack")) {
                    ("200 OK", pack.clone())
                } else if route.ends_with("/refs") {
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
    let fresh = arche_core::pack::stored_name(&packs[0]).unwrap().to_hex();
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
                // A listing request carries the page cursor in its query, so
                // the route is what is matched and the query what is read.
                let route = path.split('?').next().unwrap_or_default();
                let (status, body): (&str, Vec<u8>) = if route.ends_with("/refs") {
                    ("200 OK", refs.into_bytes())
                } else if route.ends_with("/files") {
                    ("200 OK", listing.clone().into_bytes())
                } else if route.contains("/files/packs/") {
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
                // A listing request carries the page cursor in its query, so
                // the route is what is matched and the query what is read.
                let route = path.split('?').next().unwrap_or_default();
                if path.ends_with(&record) {
                    // The declared body is never sent.
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Length: {declared}\r\nConnection: close\r\n\r\n"
                    );
                } else if route.ends_with("/files") {
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        listing.len()
                    );
                    let _ = stream.write_all(listing.as_bytes());
                } else if route.ends_with("/refs") {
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

/// A remote that answers every push with a failed status and a body of its own.
///
/// The request body is read before the answer is written: a client still writing its
/// bundle to a connection this server closed would see a write error instead of the
/// failed answer the test is about.
fn failing_push_remote(answer: Vec<u8>) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let answer = answer.clone();
            thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request_line = String::new();
                if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
                    return;
                }
                let mut length = 0usize;
                loop {
                    let mut header = String::new();
                    if reader.read_line(&mut header).unwrap_or(0) == 0 {
                        return;
                    }
                    if header.trim().is_empty() {
                        break;
                    }
                    let lower = header.to_ascii_lowercase();
                    if let Some(value) = lower.strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap_or(0);
                    }
                }
                let mut bundle = vec![0u8; length];
                if reader.read_exact(&mut bundle).is_err() {
                    return;
                }
                let _ = write!(
                    stream,
                    "HTTP/1.1 500 Internal Server Error\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    answer.len()
                );
                let _ = stream.write_all(&answer);
            });
        }
    });
    address
}

/// The body of a failed answer is the other end's text, and a push reads it within a
/// bound like every other answer of that boundary: reading it to EOF lets the remote -
/// a taken-over `arche serve`, a proxy's error page, a server that echoes the bundle it
/// was given - decide how much this process holds. An allocation failure there aborts,
/// so the user gets a process that died after the ref update was sent instead of the
/// failure the server answered, and a body of a size the process can hold is held for as
/// long as the message lives.
///
/// The answer here is over the limit the client keeps, so the failure is reported from
/// the status and the body is not read into the message.
#[test]
fn a_push_does_not_hold_a_failed_answer_past_the_limit() {
    let temp = TempDir::new().unwrap();
    let address = failing_push_remote(vec![b'x'; 1024 * 1024]);
    let url = format!("http://{address}/repo");
    let repo = open_with_remote(temp.path(), &url);

    let error = arche_client::push(&repo, false).unwrap_err();
    let message = format!("{error:#}");

    assert!(
        message.contains("push: HTTP 500"),
        "the failed push was not reported: {message}"
    );
    assert!(
        !message.contains("xxxx"),
        "the failed answer's body was read into the message: {message}"
    );
}

/// A remote whose listing names `gone` and `kept`: the request for `gone` is
/// answered 404, and the listing taken afterwards either no longer names it - a
/// collection pass removed it - or names it again, which is a listing no transfer
/// can satisfy. `kept` is served with `kept_bytes`.
fn collecting_remote(
    gone: Vec<String>,
    kept: String,
    kept_bytes: Vec<u8>,
    still_names_it: bool,
) -> (SocketAddr, Arc<Mutex<usize>>) {
    let listings = Arc::new(Mutex::new(0usize));
    let counter = Arc::clone(&listings);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let listings = Arc::clone(&counter);
            let gone = gone.clone();
            let kept = kept.clone();
            let kept_bytes = kept_bytes.clone();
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
                let route = path.split('?').next().unwrap_or_default();
                let (status, body): (&str, Vec<u8>) = if route.ends_with("/refs") {
                    ("200 OK", Vec::new())
                } else if route.ends_with("/files") {
                    let mut count = listings.lock().unwrap();
                    *count += 1;
                    // The first listing still names the records a collection pass
                    // takes; the listing taken after the 404 names what is left,
                    // unless the remote is one that keeps naming them.
                    let mut named = String::new();
                    if *count == 1 || still_names_it {
                        for relative in &gone {
                            named.push_str(relative);
                            named.push('\n');
                        }
                    }
                    named.push_str(&kept);
                    named.push('\n');
                    ("200 OK", named.into_bytes())
                } else if gone.iter().any(|relative| path.ends_with(relative)) {
                    // What the pass took is not answered for: the name was in a
                    // listing and is gone by the time it is asked for.
                    ("404 Not Found", Vec::new())
                } else if path.ends_with(&kept) {
                    ("200 OK", kept_bytes)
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
    (address, listings)
}

/// The name a symbol record is stored under, in the shape a listing gives it.
fn symbol_record_path(text: &str) -> String {
    let hex = arche_core::SymbolHash::of(text).to_hex();
    format!("symbols/{}/{}/{}", &hex[..2], &hex[2..4], hex)
}

/// A collection pass removes the records no ref and no table reaches, and it runs
/// while a transfer is in flight: a name one listing gave can be gone by the time
/// it is asked for, loose or inside a pack. That is not a failed transfer - what a
/// pass collects is by definition not needed to point a ref - so the listing is
/// taken again, and what it no longer names is simply not asked for.
#[test]
fn a_fetch_carries_on_after_a_record_a_collection_pass_removed() {
    let gone = symbol_record_path("collected-between-the-listing-and-the-request");
    let kept_text = "kept-by-the-collection";
    let kept = symbol_record_path(kept_text);
    let (address, _) = collecting_remote(vec![gone], kept, kept_text.as_bytes().to_vec(), false);
    let temp = TempDir::new().unwrap();
    let url = format!("http://{address}/repo");
    let repo = open_with_remote(temp.path(), &url);

    arche_client::fetch(&repo).unwrap();

    assert!(
        repo.has_record(
            arche_core::pack::PackKind::Symbol,
            arche_core::SymbolHash::of(kept_text).0
        )
        .unwrap(),
        "the record the fresh listing still named never arrived"
    );
}

/// A collection pass removes a set of records at once - the commits of a rejected
/// push, the objects of their snapshots, the qnames only they named - and every one
/// of them was in the listing taken before it. One fresh listing answers for all of
/// them, so a pass costs a transfer one re-listing however many records went away: a
/// transfer may not fail because a pass removed more records than the re-listing
/// budget, and it may not take one listing per lost name either.
#[test]
fn one_fresh_listing_answers_for_a_batch_a_collection_pass_removed() {
    let collected: Vec<String> = (0..8)
        .map(|index| symbol_record_path(&format!("collected-in-a-batch-{index}")))
        .collect();
    let kept_text = "kept-through-the-batch";
    let kept = symbol_record_path(kept_text);
    let (address, listings) =
        collecting_remote(collected, kept, kept_text.as_bytes().to_vec(), false);
    let temp = TempDir::new().unwrap();
    let url = format!("http://{address}/repo");
    let repo = open_with_remote(temp.path(), &url);

    arche_client::fetch(&repo).unwrap();

    assert!(
        repo.has_record(
            arche_core::pack::PackKind::Symbol,
            arche_core::SymbolHash::of(kept_text).0
        )
        .unwrap(),
        "the record the fresh listing still named never arrived"
    );
    assert_eq!(
        *listings.lock().unwrap(),
        2,
        "the transfer took one listing per record a pass removed"
    );
}

/// A remote that keeps naming a record it does not have is one this transfer
/// cannot satisfy: nothing a collection pass takes is named by the listing taken
/// after it, so a name that survives that listing is a broken listing. Asking
/// again would never end, and dropping it would end the transfer as if it had
/// carried everything it was given.
#[test]
fn a_fetch_refuses_a_name_its_fresh_listing_still_carries() {
    let gone = symbol_record_path("named-but-never-served");
    let kept_text = "served-alongside-it";
    let kept = symbol_record_path(kept_text);
    let (address, _) = collecting_remote(vec![gone], kept, kept_text.as_bytes().to_vec(), true);
    let temp = TempDir::new().unwrap();
    let url = format!("http://{address}/repo");
    let repo = open_with_remote(temp.path(), &url);

    let error = arche_client::fetch(&repo).expect_err("a listing named a record it did not have");

    assert!(
        format!("{error:#}").contains("fresh listing still names it"),
        "the transfer hid why it could not carry the record: {error:#}"
    );
}

/// The name an object record is stored under, in the shape a listing gives it.
fn object_record_path(hash: arche_core::Hash32) -> String {
    let hex = hash.to_hex();
    format!("objects/{}/{}/{}", &hex[..2], &hex[2..4], hex)
}

/// A remote that serves every record of `origin`'s `main`, except one it answers
/// `404` for and stops listing after the first listing: a collection pass removed
/// it between the listing and the request. `dropped` is the record path it takes.
fn collecting_a_record_of(
    origin: &Repository,
    head: CommitHash,
    dropped: String,
    // Whether the pass took the branch with the record: what no ref reaches any more
    // is what a pass collects, so a record of a branch that is still there is not one
    // it takes.
    branch_deleted: bool,
) -> (SocketAddr, Arc<Mutex<usize>>) {
    // In the order the server lists them, which is the order a transfer fetches
    // them in: the commits of the branch before the objects of their snapshots.
    let entries: Arc<Vec<(String, Vec<u8>)>> = Arc::new(
        origin
            .branch_names("main")
            .unwrap()
            .into_iter()
            .map(|relative| {
                let bytes = origin.record_bytes(&relative).unwrap().unwrap();
                (relative, bytes)
            })
            .collect(),
    );
    let listings = Arc::new(Mutex::new(0usize));
    let counter = Arc::clone(&listings);
    let refs = format!("main\t{}\n", head.0.to_hex());
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let listings = Arc::clone(&counter);
            let entries = Arc::clone(&entries);
            let refs = refs.clone();
            let dropped = dropped.clone();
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
                let route = path.split('?').next().unwrap_or_default();
                let (status, body): (&str, Vec<u8>) = if route.ends_with("/refs") {
                    // The pass takes the records a branch alone reached, so it takes
                    // the branch with them: a branch the remote no longer names is not
                    // listed again, and the transfer that reads the refs after it is the
                    // one that answers for the branch being gone.
                    if !branch_deleted || *listings.lock().unwrap() == 0 {
                        ("200 OK", refs.clone().into_bytes())
                    } else {
                        ("200 OK", Vec::new())
                    }
                } else if route.ends_with("/files") {
                    let mut count = listings.lock().unwrap();
                    *count += 1;
                    let first = *count == 1;
                    let mut listing = String::new();
                    for (relative, _) in entries.iter() {
                        // The listing taken after the pass no longer names what it
                        // took, as `arche serve` answers it.
                        if !first && *relative == dropped {
                            continue;
                        }
                        listing.push_str(relative);
                        listing.push('\n');
                    }
                    ("200 OK", listing.into_bytes())
                } else if let Some(relative) = route.split("/files/").nth(1) {
                    if relative == dropped {
                        ("404 Not Found", Vec::new())
                    } else {
                        match entries.iter().find(|(name, _)| name == relative) {
                            Some((_, bytes)) => ("200 OK", bytes.clone()),
                            None => ("404 Not Found", Vec::new()),
                        }
                    }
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
    (address, listings)
}

/// A pass can remove an object of a branch's snapshot while a transfer is reading
/// it, after the commit record of that branch has already been carried: the commit
/// record is then here without the objects its snapshot names. `has_record(Commit)`
/// cannot tell that apart from a commit this repository can serve, and pointing
/// `refs/remotes/origin/<branch>` at it would name a commit nothing can check out,
/// show or diff. Nothing that is left of the branch says it, either: what a pass takes
/// is what no ref reaches any more, so the branch that lost the record is one the
/// remote has moved away from or deleted, and the ref listing read at the end of the
/// walk is what says so. The ref is therefore not pointed at the half-carried commit -
/// and the branch taken again on its own finds it gone, so what is left is no ref at
/// all.
#[test]
fn a_fetch_does_not_point_a_ref_at_a_commit_a_pass_left_half_carried() {
    let origin_dir = TempDir::new().unwrap();
    let origin = Repository::init(origin_dir.path()).unwrap();
    origin.create_technical_system("main").unwrap();
    origin.add_all().unwrap();
    let head = origin.commit_index("first", false).unwrap();
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    // An object of the snapshot the fetching repository does not have on its own,
    // so the one the pass takes is a record of this branch and not something an
    // initialized repository already holds.
    let dropped = origin
        .read_commit(head)
        .unwrap()
        .objects
        .iter()
        .map(|(_, object)| *object)
        .find(|object| {
            !repo
                .has_record(arche_core::pack::PackKind::Object, object.0)
                .unwrap()
        })
        .expect("the origin's snapshot names an object the fetching repository lacks");
    let (address, _) = collecting_a_record_of(&origin, head, object_record_path(dropped.0), true);
    let url = format!("http://{address}/repo");
    repo.set_remote(&url).unwrap();
    let repo = Repository::open(temp.path()).unwrap();

    arche_client::fetch(&repo).unwrap();

    assert!(
        repo.has_record(arche_core::pack::PackKind::Commit, head.0)
            .unwrap(),
        "the transfer did not carry the commit record of the branch"
    );
    assert_eq!(
        repo.ref_hash("refs/remotes/origin/main").unwrap(),
        None,
        "the remote-tracking ref names a commit whose snapshot was collected"
    );
}

/// The copy of every file under `from` at `to`, so a test can hold one repository
/// out as the remote of another and take a record out of the copy alone.
fn copy_dir(from: &std::path::Path, to: &std::path::Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), &target).unwrap();
        }
    }
}

/// A branch this repository cannot serve is a branch whose listing names a record
/// that is not here, and a pull answers from that listing: it walks the names the
/// remote gives for the branch and asks for the ones it cannot find. A record an
/// ancestor lost is therefore carried again - while a judgement taken before the
/// listing (the tips are equal, or the tip's snapshot alone) answered "nothing to
/// carry" on every later pull, so the gap never healed.
#[test]
fn a_pull_carries_a_record_an_ancestor_of_the_branch_lost() {
    let origin_dir = TempDir::new().unwrap();
    let origin = Repository::init(origin_dir.path()).unwrap();
    origin.create_technical_system("first").unwrap();
    origin.add_all().unwrap();
    origin.commit_index("first", false).unwrap();
    let (qname, dropped) = origin.create_technical_system("dropped").unwrap();
    origin.add_all().unwrap();
    origin
        .commit_index("add the dropped system", false)
        .unwrap();
    // The tip no longer names the object, only the commit before it does: a check
    // that stopped at the tip cannot see what the history lost.
    origin
        .remove_objects(&[origin.resolve(qname).unwrap()], false, false)
        .unwrap();
    origin.add_all().unwrap();
    let head = origin.commit_index("drop the system again", true).unwrap();

    let temp = TempDir::new().unwrap();
    let local = temp.path().join("local");
    // `Repository::dir` is the `.arche` tree itself, and a copy of it is the
    // repository of the directory that holds it.
    let local_arche = local.join(".arche");
    copy_dir(origin.dir(), &local_arche);
    let hex = dropped.0.to_hex();
    let record = object_record_path(dropped.0);
    std::fs::remove_file(local_arche.join(&record)).unwrap();

    // The remote serves every record `origin` lists for the branch, so the one the
    // copy lost is the one the pull has to ask for: `dropped` names a path no
    // listing carries, which leaves the remote with nothing to refuse.
    let (address, _) = collecting_a_record_of(&origin, head, format!("objects/00/00/{hex}"), false);
    let repo = Repository::open(&local).unwrap();
    repo.set_remote(&format!("http://{address}/repo")).unwrap();
    let repo = Repository::open(&local).unwrap();
    assert!(
        !repo
            .has_record(arche_core::pack::PackKind::Object, dropped.0)
            .unwrap(),
        "the record the pull had to carry was never removed from the copy"
    );

    arche_client::pull(&repo, false, false).unwrap();

    assert!(
        repo.has_record(arche_core::pack::PackKind::Object, dropped.0)
            .unwrap(),
        "a pull answered that the branch was complete and never healed the history"
    );
    assert_eq!(
        repo.ref_hash("refs/remotes/origin/main").unwrap(),
        Some(head),
        "the branch the pull carried is not pointed at its tip"
    );
}

/// A remote that answers `/refs` with `refs`, the branch-scoped listing with
/// `scoped` (status and body), and the unscoped one with `unscoped`; the flag it
/// returns says whether the unscoped listing was asked for at all.
fn listing_remote(
    refs: String,
    refs_after: Option<String>,
    scoped: (&'static str, Vec<u8>),
    unscoped: Vec<u8>,
) -> (SocketAddr, Arc<AtomicBool>) {
    let unscoped_asked = Arc::new(AtomicBool::new(false));
    // Whether the remote answered the branch as gone from its record listing: a branch
    // a remote deletes is one its ref listing stops naming, and the transfer that reads
    // the refs next is the one that answers for it.
    let named_absent = Arc::new(AtomicBool::new(false));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let flag = Arc::clone(&unscoped_asked);
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let flag = Arc::clone(&flag);
            let named_absent = Arc::clone(&named_absent);
            let refs = refs.clone();
            let refs_after = refs_after.clone();
            let (scoped_status, scoped_body) = (scoped.0, scoped.1.clone());
            let unscoped = unscoped.clone();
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
                // A listing request carries the page cursor in its query, so
                // the route is what is matched and the query what is read.
                let route = path.split('?').next().unwrap_or_default();
                let (status, body): (&str, Vec<u8>) = if route.ends_with("/refs") {
                    let named = match &refs_after {
                        Some(after) if named_absent.load(Ordering::SeqCst) => after,
                        _ => &refs,
                    };
                    ("200 OK", named.clone().into_bytes())
                } else if path.contains("/files?branch=") {
                    if scoped_status == "404 Not Found" && !scoped_body.is_empty() {
                        named_absent.store(true, Ordering::SeqCst);
                    }
                    (scoped_status, scoped_body)
                } else if route.ends_with("/files") {
                    flag.store(true, Ordering::SeqCst);
                    ("200 OK", unscoped)
                } else if route.contains("/files/") {
                    ("200 OK", SERVED_TEXT.as_bytes().to_vec())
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
    (address, unscoped_asked)
}

fn open_pulling(root: &std::path::Path, url: &str) -> Repository {
    let repo = Repository::init(root).unwrap();
    repo.set_remote(url).unwrap();
    Repository::open(root).unwrap()
}

/// `pull` asks for one branch, and a branch the remote's ref listing does not name
/// at all - one that was created locally and never pushed - has no records to
/// carry. Asking for its listing turned such a pull into a transfer of the whole
/// repository, with every origin ref written under it.
#[test]
fn a_pull_of_a_branch_the_remote_does_not_have_carries_nothing() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let head = repo.head_commit().unwrap();
    let elsewhere = CommitHash(Hash32::sha256(b"a branch this pull does not touch"));
    let (address, unscoped_asked) = listing_remote(
        format!("other\t{}\n", elsewhere.to_hex()),
        None,
        ("404 Not Found", b"branch not found".to_vec()),
        format!("{}\n", served_record()).into_bytes(),
    );
    let url = format!("http://{address}/repo");
    repo.set_remote(&url).unwrap();
    let repo = Repository::open(temp.path()).unwrap();

    assert_eq!(
        arche_client::pull(&repo, false, false).unwrap(),
        arche_client::PullOutcome::Normal
    );

    assert!(
        !unscoped_asked.load(Ordering::SeqCst),
        "a pull of a branch the remote does not have listed every record"
    );
    assert_eq!(
        repo.ref_hash("refs/remotes/origin/main").unwrap(),
        None,
        "a pull of a branch the remote does not have wrote a remote-tracking ref"
    );
    assert_eq!(repo.head_commit().unwrap(), head);
}

/// "This repository has no such branch" is an answer, not a failed request: the
/// client may not read it as "an older server, ask for everything", which would
/// transfer the whole repository and point every origin ref. A remote that deletes a
/// branch answers its ref listing with the branch for a moment after its records are
/// gone, so the transfer that read the records says the branch was left behind and the
/// branch is taken again: the ref listing read then no longer names it, its ref is
/// dropped, and the pull finds the branch the remote does not have.
#[test]
fn a_branch_the_remote_says_it_does_not_have_is_not_a_full_transfer() {
    let temp = TempDir::new().unwrap();
    let remote_tip = CommitHash(Hash32::sha256(b"a tip this repository does not have"));
    let (address, unscoped_asked) = listing_remote(
        format!("main\t{}\n", remote_tip.to_hex()),
        Some(format!("other\t{}\n", remote_tip.to_hex())),
        ("404 Not Found", b"branch not found".to_vec()),
        format!("{}\n", served_record()).into_bytes(),
    );
    let url = format!("http://{address}/repo");
    let repo = open_pulling(temp.path(), &url);

    arche_client::pull(&repo, false, false).unwrap();

    assert!(
        !unscoped_asked.load(Ordering::SeqCst),
        "a branch the server answered as absent fell back to the whole repository"
    );
    assert_eq!(
        repo.ref_hash("refs/remotes/origin/main").unwrap(),
        None,
        "a branch the server answered as absent was pointed at its old tip"
    );
}

/// The one failure that does mean "older server" is an unknown request: a server
/// without branch-scoped listing answers the path as unknown, without the body that
/// says the branch is absent, and the transfer still gets its records from the
/// unscoped listing.
///
/// That listing is read for the whole repository and not for the branch, so what it
/// carried is not what the branch's tip names: here the tip is one whose records this
/// stub never served, and the ref is not pointed at it. The pull says which branch it
/// could not read instead of deciding from a ref that names an earlier tip or no commit
/// at all - the records are published either way, which is what a fallback listing is
/// good for.
#[test]
fn an_older_server_without_a_branch_scoped_listing_still_serves_the_records() {
    let temp = TempDir::new().unwrap();
    let remote_tip = CommitHash(Hash32::sha256(b"a tip this repository does not have"));
    let (address, unscoped_asked) = listing_remote(
        format!("main\t{}\n", remote_tip.to_hex()),
        None,
        ("404 Not Found", Vec::new()),
        format!("{}\n", served_record()).into_bytes(),
    );
    let url = format!("http://{address}/repo");
    let repo = open_pulling(temp.path(), &url);

    let error = arche_client::pull(&repo, false, false)
        .expect_err("a branch whose tip records were never carried was read as a sync");

    assert!(
        format!("{error:#}").contains("did not carry"),
        "the pull did not say why it refused: {error:#}"
    );
    assert!(
        unscoped_asked.load(Ordering::SeqCst),
        "a server without branch-scoped listing was not asked for the records"
    );
    let relative = served_record();
    let hash = Hash32::from_hex(relative.rsplit('/').next().unwrap()).unwrap();
    assert!(
        repo.has_record(arche_core::pack::PackKind::Symbol, hash)
            .unwrap(),
        "the fallback listing's records never arrived"
    );
    assert_eq!(
        repo.ref_hash("refs/remotes/origin/main").unwrap(),
        None,
        "the ref was pointed at a tip whose records the transfer never carried"
    );
}

/// A listing name is the other end's text: one line may not be longer than the
/// client accepts, or a peer that never ends a name decides how much this process
/// holds.
#[test]
fn a_listing_name_longer_than_the_limit_is_refused() {
    let temp = TempDir::new().unwrap();
    let huge = format!("objects/{}", "a".repeat(8 * 1024));
    let (address, _) = listing_remote(
        String::new(),
        None,
        ("404 Not Found", Vec::new()),
        format!("{huge}\n").into_bytes(),
    );
    let url = format!("http://{address}/repo");
    let repo = open_with_remote(temp.path(), &url);

    let error = arche_client::fetch(&repo).expect_err("an unbounded listing line was accepted");

    assert!(
        format!("{error:#}").contains("longer than"),
        "the transfer trusted the length of a listing line: {error:#}"
    );
}

/// A remote whose listing names one pack, and that serves that pack.
fn single_pack_remote(name: String, pack: Vec<u8>) -> SocketAddr {
    let listing = format!("packs/{name}.pack\n");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let name = name.clone();
            let pack = pack.clone();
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
                // A listing request carries the page cursor in its query, so
                // the route is what is matched and the query what is read.
                let route = path.split('?').next().unwrap_or_default();
                let (status, body): (&str, Vec<u8>) =
                    if path.ends_with(&format!("/files/packs/{name}.pack")) {
                        ("200 OK", pack)
                    } else if route.ends_with("/files") {
                        ("200 OK", listing.into_bytes())
                    } else if route.ends_with("/refs") {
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

/// A pack file's name is the name of the record set it holds, so "a file with that
/// name exists" only means "these records are here" if the name describes what is
/// inside. A pack left under a name its records do not earn - what a version that
/// appended without renaming produced - is not evidence: the transfer carries the
/// pack the listing names, and its records become readable.
#[test]
fn a_fetch_does_not_trust_a_pack_name_its_records_do_not_earn() {
    let source = TempDir::new().unwrap();
    let origin = Repository::init(source.path()).unwrap();
    origin.create_technical_system("stale-name").unwrap();
    origin.add_all().unwrap();
    origin.commit_index("main", false).unwrap();
    origin.repack().unwrap();
    let packs = arche_core::util::list_files(&origin.dir().join("packs")).unwrap();
    assert_eq!(packs.len(), 1, "repack left {packs:?}");
    let pack = std::fs::read(&packs[0]).unwrap();
    let name = arche_core::pack::stored_name(&packs[0]).unwrap().to_hex();
    let carried = arche_core::pack::decode(&pack).unwrap();
    assert!(
        carried
            .iter()
            .any(|record| record.kind == arche_core::pack::PackKind::Symbol),
        "the pack carries no symbol to check for"
    );
    let address = single_pack_remote(name.clone(), pack);

    let temp = TempDir::new().unwrap();
    let url = format!("http://{address}/repo");
    let repo = open_with_remote(temp.path(), &url);
    // A pack stored under that name that holds other records: the name says
    // nothing about what is under it, so a file with the listed name is not
    // evidence that the listing's records are here.
    let other = TempDir::new().unwrap();
    let other_repo = Repository::init(other.path()).unwrap();
    other_repo
        .create_technical_system("something-else")
        .unwrap();
    other_repo.add_all().unwrap();
    other_repo.commit_index("main", false).unwrap();
    other_repo.repack().unwrap();
    let other_packs = arche_core::util::list_files(&other_repo.dir().join("packs")).unwrap();
    assert_ne!(
        arche_core::pack::stored_name(&other_packs[0])
            .unwrap()
            .to_hex(),
        name,
        "the test built the same record set twice"
    );
    let local = repo.dir().join("packs").join(format!("{name}.pack"));
    std::fs::create_dir_all(local.parent().unwrap()).unwrap();
    std::fs::copy(&other_packs[0], &local).unwrap();
    assert_eq!(
        arche_core::pack::stored_name(&local).unwrap().to_hex(),
        arche_core::pack::stored_name(&other_packs[0])
            .unwrap()
            .to_hex(),
        "the local pack under the listed name does not hold the other records"
    );

    arche_client::fetch(&repo).unwrap();

    for record in carried
        .iter()
        .filter(|record| record.kind == arche_core::pack::PackKind::Symbol)
    {
        assert!(
            repo.has_packed_record(record.kind, record.hash).unwrap(),
            "the fetch skipped the pack the listing named because a file had its name"
        );
    }
}

/// A remote that answers one listing, serves `served` for every record it is asked
/// for, and counts the records it was asked for.
fn counting_remote(listing: String, served: Vec<u8>) -> (SocketAddr, Arc<AtomicUsize>) {
    let asked = Arc::new(AtomicUsize::new(0));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let counter = Arc::clone(&asked);
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let counter = Arc::clone(&counter);
            let listing = listing.clone();
            let served = served.clone();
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
                // A listing request carries the page cursor in its query, so
                // the route is what is matched and the query what is read.
                let route = path.split('?').next().unwrap_or_default();
                let (status, body): (&str, Vec<u8>) = if route.ends_with("/refs") {
                    ("200 OK", Vec::new())
                } else if route.ends_with("/files") {
                    ("200 OK", listing.into_bytes())
                } else if route.contains("/files/") {
                    counter.fetch_add(1, Ordering::SeqCst);
                    ("200 OK", served)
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
    (address, asked)
}

/// What a transfer has to answer is "do I have these records", and a record's name
/// says that for the record: a second fetch of records that are already here
/// carries nothing at all. A repository that committed anything holds more than the
/// remote does, so a listing that named the pack holding those records - whose name
/// is the whole set it holds - could never answer that question, and every fetch
/// would carry the remote's whole pack again.
#[test]
fn a_second_fetch_of_the_same_records_carries_nothing() {
    let temp = TempDir::new().unwrap();
    let (address, asked) = counting_remote(
        format!("{}\n", served_record()),
        SERVED_TEXT.as_bytes().to_vec(),
    );
    let url = format!("http://{address}/repo");
    let repo = open_with_remote(temp.path(), &url);

    arche_client::fetch(&repo).unwrap();
    let carried = asked.load(Ordering::SeqCst);
    assert_eq!(carried, 1, "the first fetch did not carry the record");
    let hash = Hash32::from_hex(served_record().rsplit('/').next().unwrap()).unwrap();
    assert!(
        repo.has_packed_record(arche_core::pack::PackKind::Symbol, hash)
            .unwrap(),
        "the record the remote served is not here"
    );

    arche_client::fetch(&repo).unwrap();

    assert_eq!(
        asked.load(Ordering::SeqCst),
        carried,
        "a fetch carried records that are already here"
    );
}

/// A listing names every record the remote can serve, so a transfer takes it one
/// page at a time: a page that ends with `MORE <name>` names where the next one
/// starts. A transfer that read the first page and stopped would publish the
/// records it happened to find there and call the rest of the repository absent.
#[test]
fn a_fetch_reads_every_page_of_a_listing() {
    // A symbol record is named after its text, so each page names one text.
    let mut records = [
        "technical/page-one".to_owned(),
        "technical/page-two".to_owned(),
    ]
    .into_iter()
    .map(|text| {
        let hex = arche_core::SymbolHash::of(&text).to_hex();
        (
            format!("symbols/{}/{}/{}", &hex[..2], &hex[2..4], hex),
            text,
        )
    })
    .collect::<Vec<_>>();
    records.sort();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let served = records.clone();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let served = served.clone();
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
                let route = path.split('?').next().unwrap_or_default();
                let query = path.split_once('?').map(|(_, query)| query).unwrap_or("");
                let cursor = query
                    .split('&')
                    .find_map(|pair| pair.strip_prefix("after="))
                    .unwrap_or("");
                let (status, body): (&str, Vec<u8>) = if route.ends_with("/files") {
                    // Two pages: the first names one record and where to go on,
                    // the second names the other and ends the listing.
                    let body = if cursor.is_empty() {
                        format!("{}\nMORE {}\n", served[0].0, served[0].0)
                    } else if cursor == served[0].0 {
                        format!("{}\nEND\n", served[1].0)
                    } else {
                        "END\n".to_owned()
                    };
                    ("200 OK", body.into_bytes())
                } else if let Some((_, text)) = route
                    .split_once("/files/")
                    .and_then(|(_, name)| served.iter().find(|(record, _)| record == name))
                {
                    ("200 OK", text.as_bytes().to_vec())
                } else if route.ends_with("/refs") {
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

    let temp = TempDir::new().unwrap();
    let url = format!("http://{address}/repo");
    let repo = open_with_remote(temp.path(), &url);
    arche_client::fetch(&repo).unwrap();

    for (_, text) in &records {
        assert!(
            repo.has_record(
                arche_core::pack::PackKind::Symbol,
                arche_core::SymbolHash::of(text).0,
            )
            .unwrap(),
            "the record on a later page of the listing was not carried: {text}"
        );
    }
}

/// The remote says where a page ends, but not whether the listing ever does: a page
/// whose cursor does not move would ask for the same page again, and the fetch would
/// never return - no error, no visible progress, only a growing staging area.
#[test]
fn a_listing_whose_cursor_does_not_move_is_a_failed_fetch() {
    let record = served_record();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let served = record.clone();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let record = served.clone();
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
                let route = path.split('?').next().unwrap_or_default();
                let (status, body): (&str, Vec<u8>) = if route.ends_with("/files") {
                    // The same page every time: it names the record it holds and
                    // then says the listing goes on after that very name.
                    ("200 OK", format!("{record}\nMORE {record}\n").into_bytes())
                } else if let Some((_, text)) = route
                    .split_once("/files/")
                    .filter(|(_, name)| *name == record)
                {
                    ("200 OK", text.as_bytes().to_vec())
                } else if route.ends_with("/refs") {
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

    let temp = TempDir::new().unwrap();
    let url = format!("http://{address}/repo");
    let repo = open_with_remote(temp.path(), &url);
    let error = arche_client::fetch(&repo).expect_err("a listing that does not move on");
    assert!(
        format!("{error:#}").contains("not past"),
        "the fetch did not say why it stopped: {error:#}"
    );
}

/// A remote whose record listing is computed from its refs at the moment it is
/// asked, and whose branch another client rewrites (`arche push --force`) between
/// the first page and the next one. The pages of that walk then come from two
/// different histories - the cursor is the remote's place in a listing, and the
/// listing is no longer the one it was read from - so the names the old history had
/// after the page it ended at are in no page at all.
///
/// `dropped` is the history the first page is listed from and `kept` the one the
/// branch is rewritten to; the counters say how many first pages and ref listings the
/// transfer asked for.
fn rewritten_under_the_transfer(
    dropped: &Repository,
    kept: &Repository,
) -> (SocketAddr, Arc<Mutex<usize>>, Arc<Mutex<usize>>) {
    // Both listings name every record of their history, in the order a server sorts
    // them: the commits of the chain before the objects of their snapshots.
    let records = |repo: &Repository| {
        let mut names = repo.branch_names("main").unwrap();
        names.sort();
        names
    };
    let old_names = records(dropped);
    let new_names = records(kept);
    let mut served: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    for relative in old_names.iter().chain(new_names.iter()) {
        // The two histories share what content addressing makes equal (the symbols
        // of a qname, the root), so a record is served by whichever holds it.
        let bytes = match kept.record_bytes(relative).unwrap() {
            Some(bytes) => Some(bytes),
            None => dropped.record_bytes(relative).unwrap(),
        };
        if let Some(bytes) = bytes {
            served.insert(relative.clone(), bytes);
        }
    }
    let head = kept.ref_hash("refs/heads/main").unwrap().unwrap();
    let started_from = dropped.ref_hash("refs/heads/main").unwrap().unwrap();

    let rewritten = Arc::new(AtomicBool::new(false));
    let first_pages = Arc::new(Mutex::new(0usize));
    let refs_asked = Arc::new(Mutex::new(0usize));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let remote_rewritten = Arc::clone(&rewritten);
    let remote_first_pages = Arc::clone(&first_pages);
    let remote_refs_asked = Arc::clone(&refs_asked);
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let rewritten = Arc::clone(&remote_rewritten);
            let first_pages = Arc::clone(&remote_first_pages);
            let refs_asked = Arc::clone(&remote_refs_asked);
            let old_names = old_names.clone();
            let new_names = new_names.clone();
            let served = served.clone();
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
                let route = path.split('?').next().unwrap_or_default();
                let after = path
                    .split_once('?')
                    .map(|(_, query)| query)
                    .unwrap_or_default()
                    .split('&')
                    .find_map(|pair| pair.strip_prefix("after="))
                    .filter(|after| !after.is_empty());
                let (status, body): (&str, Vec<u8>) = if route.ends_with("/refs") {
                    *refs_asked.lock().unwrap() += 1;
                    let tip = if rewritten.load(Ordering::SeqCst) {
                        head
                    } else {
                        started_from
                    };
                    ("200 OK", format!("main\t{}\n", tip.0.to_hex()).into_bytes())
                } else if route.ends_with("/files") {
                    // Every page is computed from the refs the remote has when it is
                    // asked, so the first page is listed from the history before the
                    // rewrite and the pages after it from the history it was rewritten
                    // to.
                    let names = if rewritten.load(Ordering::SeqCst) {
                        &new_names
                    } else {
                        &old_names
                    };
                    if after.is_none() {
                        *first_pages.lock().unwrap() += 1;
                    }
                    let (page, _) = arche_core::protocol::listing_page(
                        names.iter().map(String::as_str),
                        after,
                        512,
                    );
                    rewritten.store(true, Ordering::SeqCst);
                    ("200 OK", page.into_bytes())
                } else if let Some(relative) = route.split("/files/").nth(1) {
                    match served.get(relative) {
                        Some(bytes) => ("200 OK", bytes.clone()),
                        None => ("404 Not Found", Vec::new()),
                    }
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
    (address, first_pages, refs_asked)
}

/// A record listing is answered one page at a time, and each page is computed from
/// the remote's refs as they are then. A branch rewritten by `arche push --force`
/// under the walk is listed from its new history from the next page on, and the names
/// the old history had after the place the page ended at appear in no page: they are
/// never asked for, and no answer says they are missing. `complete` counts only the
/// names the transfer received, so it still says "everything this listing gave is
/// here" - and a walk whose basis moved is no listing of that branch at all. The refs
/// the listing is computed from are therefore read again when the walk ends, and no
/// ref whose tip is not the one the pages were computed under is pointed from it.
///
/// What a fetch promises is the ref listing, though, and a ref left at an earlier
/// transfer's value - or never written - is what its callers read as the remote: the
/// branch is then taken again on its own ([`arche_client::fetch`] does that for every
/// branch a transfer left). The pages of that transfer are computed from the tip the
/// branch has now, so the ref names a commit the transfer read to the end of, and the
/// listing of every record is not walked a second time for it.
#[test]
fn a_fetch_takes_the_branch_again_when_it_moved_under_the_walk() {
    // The history the rewrite drops.
    let dropped_dir = TempDir::new().unwrap();
    let dropped = Repository::init(dropped_dir.path()).unwrap();
    dropped
        .create_technical_system("dropped-by-the-rewrite")
        .unwrap();
    dropped.add_all().unwrap();
    dropped
        .commit_index("dropped by the rewrite", false)
        .unwrap();
    // The history the branch is rewritten to.
    let kept_dir = TempDir::new().unwrap();
    let kept = Repository::init(kept_dir.path()).unwrap();
    kept.create_technical_system("kept-by-the-rewrite").unwrap();
    kept.add_all().unwrap();
    let head = kept.commit_index("kept by the rewrite", false).unwrap();

    let (address, first_pages, _) = rewritten_under_the_transfer(&dropped, &kept);
    let temp = TempDir::new().unwrap();
    let url = format!("http://{address}/repo");
    let repo = open_with_remote(temp.path(), &url);

    arche_client::fetch(&repo).unwrap();

    assert_eq!(
        repo.ref_hash("refs/remotes/origin/main").unwrap(),
        Some(head),
        "the branch moved under the walk and was not taken again from the tip it has now"
    );
    // The tip the ref names is one the transfer read to the end of: every object of
    // its snapshot is here, which is what a walk whose pages came from another history
    // cannot promise.
    for (_, object) in repo.read_commit(head).unwrap().objects {
        assert!(
            repo.has_record(arche_core::pack::PackKind::Object, object.0)
                .unwrap(),
            "the ref names a commit whose snapshot was never carried"
        );
    }
    assert_eq!(
        *first_pages.lock().unwrap(),
        2,
        "the listing of every record was walked again because a branch moved, or the \
         branch that moved was not taken again on its own"
    );
}

/// `pull` reads `refs/remotes/origin/<branch>` as the remote's tip and decides "already
/// in sync", fast-forward, rebase or reset from it. A branch that moved under the
/// transfer is one the transfer does not point (`FetchTransfer::stale`), so the ref
/// still names the commit an earlier transfer carried - and that is exactly the value a
/// local head that is in sync used to hold: the pull said "in sync" while the remote was
/// ahead, and `--rebase` rewrote the local work onto a commit the remote was not at any
/// more. The branch is taken again on its own, and the local branch is fast-forwarded to
/// the tip that transfer read.
#[test]
fn a_pull_fast_forwards_to_the_tip_the_transfer_carried() {
    let origin_dir = TempDir::new().unwrap();
    let origin = Repository::init(origin_dir.path()).unwrap();
    origin.create_technical_system("on-main").unwrap();
    origin.add_all().unwrap();
    let earlier = origin.commit_index("on main", false).unwrap();
    // The workspace of the pulling client, as the remote is before the push.
    let temp = TempDir::new().unwrap();
    copy_dir(origin_dir.path(), temp.path());
    let repo = Repository::open(temp.path()).unwrap();
    // The push that lands while the transfer reads.
    origin.create_technical_system("pushed-later").unwrap();
    origin.add_all().unwrap();
    let moved = origin.commit_index("pushed later", false).unwrap();

    let listing = origin.branch_names("main").unwrap();
    let mut served = BTreeMap::new();
    for relative in &listing {
        if let Some(bytes) = origin.record_bytes(relative).unwrap() {
            served.insert(relative.clone(), bytes);
        }
    }
    let scoped = BTreeMap::from([("main".to_owned(), listing)]);
    let (address, first_pages) = moving_remote(
        vec![("main".to_owned(), earlier)],
        vec![("main".to_owned(), moved)],
        Vec::new(),
        scoped,
        served,
    );
    let url = format!("http://{address}/repo");
    repo.set_remote(&url).unwrap();
    repo.set_ref("refs/remotes/origin/main", earlier).unwrap();
    let repo = Repository::open(temp.path()).unwrap();
    assert_eq!(
        repo.head_commit().unwrap(),
        earlier,
        "the pull did not start from the tip the ref named"
    );

    assert_eq!(
        arche_client::pull(&repo, false, false).unwrap(),
        arche_client::PullOutcome::Normal
    );

    assert_eq!(
        repo.head_commit().unwrap(),
        moved,
        "the pull read a ref the transfer left where it was and reported the branch as \
         in sync"
    );
    assert_eq!(
        repo.ref_hash("refs/remotes/origin/main").unwrap(),
        Some(moved),
        "the branch the pull read is not the one the transfer carried"
    );
    assert_eq!(
        *first_pages.lock().unwrap(),
        vec![Some("main".to_owned()), Some("main".to_owned())],
        "the pull did not take the branch again on its own"
    );
}

/// A remote whose record listing is one page of `listing`, and whose refs change
/// from `before` to `after` as soon as the first page has been asked - what another
/// client's `arche push` looks like to a transfer that is reading. `scoped` is what it
/// lists for a branch-scoped request, by branch name, and `listing` is what it lists
/// for one that asks for every record. `served` is every record the stub answers for,
/// so a test can put the records of the tip a branch moved to on offer and leave the
/// pinning rule as the only thing that decides which ref is pointed.
///
/// The counter names the branch of every first page the stub was asked for, in order,
/// and `None` for a page of the listing of every record: a test says with it which walk
/// was taken and which was not.
fn moving_remote(
    before: Vec<(String, CommitHash)>,
    after: Vec<(String, CommitHash)>,
    listing: Vec<String>,
    scoped: BTreeMap<String, Vec<String>>,
    served: BTreeMap<String, Vec<u8>>,
) -> (SocketAddr, Arc<Mutex<Vec<Option<String>>>>) {
    let moved = Arc::new(AtomicBool::new(false));
    let first_pages: Arc<Mutex<Vec<Option<String>>>> = Arc::new(Mutex::new(Vec::new()));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let remote_moved = Arc::clone(&moved);
    let remote_first_pages = Arc::clone(&first_pages);
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let moved = Arc::clone(&remote_moved);
            let first_pages = Arc::clone(&remote_first_pages);
            let before = before.clone();
            let after = after.clone();
            let listing = listing.clone();
            let scoped = scoped.clone();
            let served = served.clone();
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
                let route = path.split('?').next().unwrap_or_default();
                let query = path
                    .split_once('?')
                    .map(|(_, query)| query)
                    .unwrap_or_default();
                let after_cursor = query
                    .split('&')
                    .find_map(|pair| pair.strip_prefix("after="))
                    .filter(|after| !after.is_empty());
                // Which branch the listing was scoped to, if any: the page this stub
                // answers is the one that branch's history names.
                let asked_branch = query
                    .split('&')
                    .find_map(|pair| pair.strip_prefix("branch="))
                    .filter(|branch| !branch.is_empty())
                    .map(str::to_owned);
                let (status, body): (&str, Vec<u8>) = if route.ends_with("/refs") {
                    let refs = if moved.load(Ordering::SeqCst) {
                        &after
                    } else {
                        &before
                    };
                    let mut body = String::new();
                    for (branch, hash) in refs {
                        body.push_str(&format!("{branch}\t{}\n", hash.0.to_hex()));
                    }
                    ("200 OK", body.into_bytes())
                } else if route.ends_with("/files") {
                    if after_cursor.is_none() {
                        first_pages.lock().unwrap().push(asked_branch.clone());
                    }
                    let names: &[String] = match &asked_branch {
                        Some(branch) => scoped.get(branch).map(Vec::as_slice).unwrap_or(&listing),
                        None => &listing,
                    };
                    let (page, _) = arche_core::protocol::listing_page(
                        names.iter().map(String::as_str),
                        after_cursor,
                        4096,
                    );
                    // The push lands while this page is being read.
                    moved.store(true, Ordering::SeqCst);
                    ("200 OK", page.into_bytes())
                } else if let Some(relative) = route.split("/files/").nth(1) {
                    match served.get(relative) {
                        Some(bytes) => ("200 OK", bytes.clone()),
                        None => ("404 Not Found", Vec::new()),
                    }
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
    (address, first_pages)
}

/// A listing of every record is computed from the record trees and not from the refs,
/// so a branch another client pushes to under the walk takes none of the names the
/// walk was given away: the pages still cover every name the listing had. The
/// transfer used to read such a move as "the listing I am reading is no longer the
/// one I started from" - the listing of the whole repository was taken again, page by
/// page and name by name, and the transfer failed once that had happened `MAX_RELISTS`
/// times. Foundry prepares every task with a `clone` or a `fetch` of a project
/// repository whose tasks push their own branches all the time, so that protection
/// turned the common case into the slow path and into failed tasks.
///
/// A branch that moved is a branch that walk cannot vouch for - the pages that named
/// its records were computed from the tip it no longer has - so no ref is pointed from
/// it. What a fetch promises is the ref listing it read, though: a ref left at the
/// value an earlier transfer wrote tells its caller that the remote is at a commit it
/// is not at, and one that was never written tells it that the remote does not have the
/// branch (`agent-runtime` prepares a Foundry task by testing for that file). The
/// branch is therefore taken again on its own:
///
/// - the listing of every record is read once, although `other` moved;
/// - `main`, whose tip stayed put, is pointed from that walk;
/// - `other` is pointed from a transfer scoped to it, whose pages were computed from
///   the tip it moved to - and not by walking every record name of the remote again.
#[test]
fn a_branch_another_client_moved_under_the_walk_is_taken_again_on_its_own() {
    let origin_dir = TempDir::new().unwrap();
    let origin = Repository::init(origin_dir.path()).unwrap();
    origin.create_technical_system("on-main").unwrap();
    origin.add_all().unwrap();
    let main = origin.commit_index("on main", false).unwrap();
    origin.branch_create("other").unwrap();
    origin.checkout("other", false).unwrap();
    origin.create_technical_system("on-other").unwrap();
    origin.add_all().unwrap();
    let other = origin.commit_index("on other", false).unwrap();
    // The commit `other` is pushed to while the transfer reads.
    origin.create_technical_system("pushed-later").unwrap();
    origin.add_all().unwrap();
    let moved = origin.commit_index("pushed later", false).unwrap();

    let mut listing = origin.branch_names("main").unwrap();
    listing.extend(origin.branch_names("other").unwrap());
    listing.sort();
    listing.dedup();
    let mut served = BTreeMap::new();
    for relative in &listing {
        if let Some(bytes) = origin.record_bytes(relative).unwrap() {
            served.insert(relative.clone(), bytes);
        }
    }
    // What a transfer scoped to `other` is listed after the push: the records of the
    // tip it moved to.
    let scoped = BTreeMap::from([("other".to_owned(), origin.branch_names("other").unwrap())]);

    let (address, first_pages) = moving_remote(
        vec![("main".to_owned(), main), ("other".to_owned(), other)],
        vec![("main".to_owned(), main), ("other".to_owned(), moved)],
        listing,
        scoped,
        served,
    );
    let temp = TempDir::new().unwrap();
    let url = format!("http://{address}/repo");
    let repo = open_with_remote(temp.path(), &url);
    repo.set_ref("refs/remotes/origin/other", other).unwrap();

    arche_client::fetch(&repo).unwrap();

    assert_eq!(
        *first_pages.lock().unwrap(),
        vec![None, Some("other".to_owned())],
        "the listing of every record was taken again because another branch moved, or \
         the branch that moved was not taken again on its own"
    );
    assert_eq!(
        repo.ref_hash("refs/remotes/origin/main").unwrap(),
        Some(main),
        "a branch whose own tip stayed put was not pointed"
    );
    assert_eq!(
        repo.ref_hash("refs/remotes/origin/other").unwrap(),
        Some(moved),
        "a branch that moved under the walk was left at the tip an earlier transfer \
         wrote, or pointed at a commit whose pages were computed from another tip"
    );
}

/// `pull --discard` throws the local branch commit, index and worktree away and moves
/// them to what it reads as the remote's tip, and nothing on disk says whether the
/// last transfer wrote that ref or left it where an earlier one put it. A branch that
/// moved under the transfer is one it does not point, so the ref still names the
/// commit the earlier transfer carried: resetting to it drops the local commits and
/// lands on a commit the remote is not at any more, silently. The transfer is taken
/// again for the branch while that is worth something, and then the command refuses
/// and moves nothing.
///
/// The transfer is also the branch's own: a discard reads one ref and moves one
/// branch, so the pages it reads are the ones that branch's history names, and a
/// collection pass on another branch - which leaves `complete` false for the whole
/// listing of every record - cannot make it refuse a reset it could carry out.
#[test]
fn pull_discard_does_not_reset_to_a_tip_the_transfer_did_not_carry() {
    let origin_dir = TempDir::new().unwrap();
    let origin = Repository::init(origin_dir.path()).unwrap();
    origin.create_technical_system("on-main").unwrap();
    origin.add_all().unwrap();
    let remote_tip = origin.commit_index("on main", false).unwrap();

    // A checkout of the branch as the earlier transfer left it, with work of its own.
    let temp = TempDir::new().unwrap();
    copy_dir(origin_dir.path(), temp.path());
    let repo = Repository::open(temp.path()).unwrap();
    repo.create_technical_system("local-work").unwrap();
    repo.add_all().unwrap();
    let local_head = repo.commit_index("local work", false).unwrap();
    let (address, first_pages) = moving_remote(
        vec![("main".to_owned(), remote_tip)],
        // The remote's branch moves to a commit this transfer is not given.
        vec![(
            "main".to_owned(),
            CommitHash(Hash32::sha256(b"pushed while reading")),
        )],
        // The earlier transfer carried everything the branch had, so nothing is asked
        // for and the only question left is whether the ref may be reset to.
        Vec::new(),
        BTreeMap::new(),
        BTreeMap::new(),
    );
    let url = format!("http://{address}/repo");
    repo.set_remote(&url).unwrap();
    repo.set_ref("refs/remotes/origin/main", remote_tip)
        .unwrap();
    let repo = Repository::open(temp.path()).unwrap();

    let error = arche_client::pull_discard(&repo).expect_err("a tip the transfer did not carry");

    assert!(
        format!("{error:#}").contains("did not carry"),
        "the command did not say why it refused: {error:#}"
    );
    assert_eq!(
        repo.head_commit().unwrap(),
        local_head,
        "the local commit was thrown away for a tip the transfer never carried"
    );
    let pages = first_pages.lock().unwrap().clone();
    assert!(
        pages.iter().all(|page| page.as_deref() == Some("main")),
        "a discard of one branch listed every record of the repository: {pages:?}"
    );
}

/// A server older than branch-scoped listing - it answers `?branch=` with `404` and no
/// body, and every listing request with a page of the listing of every record - whose ref
/// listing moves on with every page it serves.
///
/// `states` is what its refs name, in order: the first is what they name before the first
/// page of a walk, and every page served moves them to the next state (the last one
/// stays). The counter names the branch of every first page of the listing of every
/// record the stub was asked for, which for this server is always `None`: the walk it
/// answers is the whole repository's.
fn whole_listing_moving_remote(
    states: Vec<Vec<(String, CommitHash)>>,
    listing: Vec<String>,
    served: BTreeMap<String, Vec<u8>>,
) -> (SocketAddr, Arc<Mutex<Vec<Option<String>>>>) {
    let state = Arc::new(Mutex::new(0usize));
    let first_pages: Arc<Mutex<Vec<Option<String>>>> = Arc::new(Mutex::new(Vec::new()));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let remote_first_pages = Arc::clone(&first_pages);
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let state = Arc::clone(&state);
            let first_pages = Arc::clone(&remote_first_pages);
            let states = states.clone();
            let listing = listing.clone();
            let served = served.clone();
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
                let route = path.split('?').next().unwrap_or_default();
                let cursor = path
                    .split_once('?')
                    .map(|(_, query)| query)
                    .unwrap_or_default()
                    .split('&')
                    .find_map(|pair| pair.strip_prefix("after="))
                    .filter(|after| !after.is_empty())
                    .map(str::to_owned);
                let (status, body): (&str, Vec<u8>) = if route.ends_with("/refs") {
                    let index = (*state.lock().unwrap()).min(states.len() - 1);
                    let mut body = String::new();
                    for (branch, hash) in &states[index] {
                        body.push_str(&format!("{branch}\t{}\n", hash.0.to_hex()));
                    }
                    ("200 OK", body.into_bytes())
                } else if path.contains("/files?branch=") {
                    // Older than branch-scoped listing: the path is unknown, and the
                    // body is the one a `404` about a branch does not have.
                    ("404 Not Found", Vec::new())
                } else if route.ends_with("/files") {
                    if cursor.is_none() {
                        first_pages.lock().unwrap().push(None);
                        // The push lands while the first page of this walk is being read.
                        let mut index = state.lock().unwrap();
                        *index = (*index + 1).min(states.len() - 1);
                    }
                    let (page, _) = arche_core::protocol::listing_page(
                        listing.iter().map(String::as_str),
                        cursor.as_deref(),
                        4096,
                    );
                    ("200 OK", page.into_bytes())
                } else if let Some(relative) = route.split("/files/").nth(1) {
                    match served.get(relative) {
                        Some(bytes) => ("200 OK", bytes.clone()),
                        None => ("404 Not Found", Vec::new()),
                    }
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
    (address, first_pages)
}

/// A remote whose refs move on with every first page it serves, for a server that answers
/// both kinds of record listing: `scoped` is what it lists for a branch-scoped request, by
/// branch name, and `listing` is what it lists for one that asks for every record.
///
/// `states` is what its refs name, in order: the first is what they name before the first
/// page of a walk, and every page served moves them to the next state (the last one stays).
/// The counter names the branch of every first page of the stub's listings - `None` for a
/// page of the listing of every record - so a test says with it which walk was taken.
fn stepping_remote(
    states: Vec<Vec<(String, CommitHash)>>,
    listing: Vec<String>,
    scoped: BTreeMap<String, Vec<String>>,
    served: BTreeMap<String, Vec<u8>>,
) -> (SocketAddr, Arc<Mutex<Vec<Option<String>>>>) {
    let state = Arc::new(Mutex::new(0usize));
    let first_pages: Arc<Mutex<Vec<Option<String>>>> = Arc::new(Mutex::new(Vec::new()));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let remote_first_pages = Arc::clone(&first_pages);
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let state = Arc::clone(&state);
            let first_pages = Arc::clone(&remote_first_pages);
            let states = states.clone();
            let listing = listing.clone();
            let scoped = scoped.clone();
            let served = served.clone();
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
                let route = path.split('?').next().unwrap_or_default();
                let query = path
                    .split_once('?')
                    .map(|(_, query)| query)
                    .unwrap_or_default();
                let cursor = query
                    .split('&')
                    .find_map(|pair| pair.strip_prefix("after="))
                    .filter(|after| !after.is_empty())
                    .map(str::to_owned);
                // Which branch the listing was scoped to, if any: a page of a listing of
                // every record names `None`.
                let asked_branch = query
                    .split('&')
                    .find_map(|pair| pair.strip_prefix("branch="))
                    .filter(|branch| !branch.is_empty())
                    .map(str::to_owned);
                let (status, body): (&str, Vec<u8>) = if route.ends_with("/refs") {
                    let index = (*state.lock().unwrap()).min(states.len() - 1);
                    let mut body = String::new();
                    for (branch, hash) in &states[index] {
                        body.push_str(&format!("{branch}\t{}\n", hash.0.to_hex()));
                    }
                    ("200 OK", body.into_bytes())
                } else if route.ends_with("/files") {
                    let names: &[String] = match &asked_branch {
                        Some(branch) => match scoped.get(branch) {
                            Some(names) => names,
                            // A branch the stub has no records for is answered with the
                            // listing of every record, like a server that has no
                            // branch-scoped answer.
                            None => &listing,
                        },
                        None => &listing,
                    };
                    if cursor.is_none() {
                        first_pages.lock().unwrap().push(asked_branch.clone());
                        // The push lands while the first page of this walk is read.
                        let mut index = state.lock().unwrap();
                        *index = (*index + 1).min(states.len() - 1);
                    }
                    let (page, _) = arche_core::protocol::listing_page(
                        names.iter().map(String::as_str),
                        cursor.as_deref(),
                        4096,
                    );
                    ("200 OK", page.into_bytes())
                } else if let Some(relative) = route.split("/files/").nth(1) {
                    match served.get(relative) {
                        Some(bytes) => ("200 OK", bytes.clone()),
                        None => ("404 Not Found", Vec::new()),
                    }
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
    (address, first_pages)
}

/// A remote that only answers with the listing of every record - one older than
/// branch-scoped listing - gives no per-branch answer, and the fetch used to stop there:
/// the walk it took for the first branch it left returned `Ok` and the branches behind
/// that one were never taken again at all, so they kept the value an earlier transfer wrote
/// (or had no ref at all). Both are read as the remote by `agent-runtime`, which prepares a
/// Foundry task by testing whether `refs/remotes/origin/<branch>` exists: a ref left behind
/// says the remote is at that commit, and no ref says the remote does not have the branch.
///
/// The listing of every record is still not walked once for each branch: one walk answers
/// for every branch left, so what is taken again is that walk, bounded like the transfer's
/// own re-listings. Here `b` moves under the first walk and `c` under the second, so both
/// are left behind at some point and the walk taken for one of them answers for the other.
#[test]
fn a_fetch_completes_the_refs_from_the_whole_listing_a_server_without_a_branch_scope_has() {
    let origin_dir = TempDir::new().unwrap();
    let origin = Repository::init(origin_dir.path()).unwrap();
    origin.create_technical_system("on-b").unwrap();
    origin.add_all().unwrap();
    let b_before = origin.commit_index("b before", false).unwrap();
    origin.create_technical_system("on-b-again").unwrap();
    origin.add_all().unwrap();
    let b_after = origin.commit_index("b after", false).unwrap();
    origin.branch_create("c").unwrap();
    origin.checkout("c", false).unwrap();
    origin.create_technical_system("on-c").unwrap();
    origin.add_all().unwrap();
    let c_before = origin.commit_index("c before", false).unwrap();
    origin.create_technical_system("on-c-again").unwrap();
    origin.add_all().unwrap();
    let c_after = origin.commit_index("c after", false).unwrap();

    let mut listing = origin.branch_names("main").unwrap();
    listing.extend(origin.branch_names("c").unwrap());
    listing.sort();
    listing.dedup();
    let mut served = BTreeMap::new();
    for relative in &listing {
        if let Some(bytes) = origin.record_bytes(relative).unwrap() {
            served.insert(relative.clone(), bytes);
        }
    }

    let (address, first_pages) = whole_listing_moving_remote(
        vec![
            vec![("b".to_owned(), b_before), ("c".to_owned(), c_before)],
            // `b` is pushed to while the first walk reads.
            vec![("b".to_owned(), b_after), ("c".to_owned(), c_before)],
            // `c` is pushed to while the walk taken for `b` reads.
            vec![("b".to_owned(), b_after), ("c".to_owned(), c_after)],
        ],
        listing,
        served,
    );
    let temp = TempDir::new().unwrap();
    let url = format!("http://{address}/repo");
    let repo = open_with_remote(temp.path(), &url);
    repo.set_ref("refs/remotes/origin/b", b_before).unwrap();
    repo.set_ref("refs/remotes/origin/c", c_before).unwrap();

    arche_client::fetch(&repo).unwrap();

    assert_eq!(
        *first_pages.lock().unwrap(),
        vec![None, None, None],
        "the fetch did not take the listing of every record again for the branches the \
         walks left, or asked for a branch the server cannot answer for"
    );
    assert_eq!(
        repo.ref_hash("refs/remotes/origin/b").unwrap(),
        Some(b_after),
        "a branch that moved under the first walk was left at the value an earlier \
         transfer wrote"
    );
    assert_eq!(
        repo.ref_hash("refs/remotes/origin/c").unwrap(),
        Some(c_after),
        "a branch that moved under the walk taken for another branch was left at the \
         value an earlier transfer wrote"
    );
}

/// The same server, with a branch that moves under every walk of the listing of every
/// record. One walk answers for every branch, so the budget is walks and not branches, and
/// when it is spent the fetch says which branches are still not the remote instead of
/// returning success with refs an earlier transfer wrote. A ref left at the old value is
/// read by `agent-runtime` as "the remote is at this commit", and one never written as
/// "the remote does not have the branch".
#[test]
fn a_fetch_names_the_branches_a_server_without_a_branch_scope_keeps_moving() {
    let states: Vec<Vec<(String, CommitHash)>> = (0..7)
        .map(|index| {
            vec![(
                "other".to_owned(),
                CommitHash(Hash32::sha256(
                    format!("pushed while reading {index}").as_bytes(),
                )),
            )]
        })
        .collect();
    let (address, first_pages) = whole_listing_moving_remote(states, Vec::new(), BTreeMap::new());
    let temp = TempDir::new().unwrap();
    let url = format!("http://{address}/repo");
    let repo = open_with_remote(temp.path(), &url);

    let error = arche_client::fetch(&repo).expect_err("a branch that never stopped moving");

    assert!(
        format!("{error:#}").contains("did not carry origin/other"),
        "the fetch did not name the branch it could not read: {error:#}"
    );
    assert_eq!(
        repo.ref_hash("refs/remotes/origin/other").unwrap(),
        None,
        "a ref was pointed at a tip no transfer carried"
    );
    assert_eq!(
        first_pages.lock().unwrap().len(),
        6,
        "the walk of the listing of every record was not taken again within its budget"
    );
}

/// The same server, for a `pull`: what a fetch completes by walking the listing of every
/// record again was a failure here after one walk, as if the walk had been the branch's
/// own answer and asking again would ask the same question. It is not: the listing is the
/// repository's, and it is taken again for a fresh one - which is exactly what makes the
/// next answer complete. Only one walk was taken, so a branch pushed to while it read was
/// reported as having "moved under every transfer" without a second transfer ever running,
/// while a fetch of the same state succeeded.
///
/// A branch still left after [`MAX_RELISTS`] walks is still an error, and still names the
/// branches (see `a_fetch_names_the_branches_a_server_without_a_branch_scope_keeps_moving`).
#[test]
fn a_pull_completes_the_branch_from_the_whole_listing_a_server_without_a_branch_scope_has() {
    let origin_dir = TempDir::new().unwrap();
    let origin = Repository::init(origin_dir.path()).unwrap();
    origin.create_technical_system("on-main").unwrap();
    origin.add_all().unwrap();
    let before = origin.commit_index("on main", false).unwrap();
    // The workspace of the pulling client, as an earlier transfer left it.
    let temp = TempDir::new().unwrap();
    copy_dir(origin_dir.path(), temp.path());
    // The push that lands while the first walk of the pull reads.
    origin.create_technical_system("pushed-later").unwrap();
    origin.add_all().unwrap();
    let after = origin.commit_index("pushed later", false).unwrap();

    let listing = origin.branch_names("main").unwrap();
    let mut served = BTreeMap::new();
    for relative in &listing {
        if let Some(bytes) = origin.record_bytes(relative).unwrap() {
            served.insert(relative.clone(), bytes);
        }
    }
    let (address, first_pages) = whole_listing_moving_remote(
        vec![
            vec![("main".to_owned(), before)],
            vec![("main".to_owned(), after)],
        ],
        listing,
        served,
    );
    let url = format!("http://{address}/repo");
    let repo = Repository::open(temp.path()).unwrap();
    repo.set_remote(&url).unwrap();
    repo.set_ref("refs/remotes/origin/main", before).unwrap();
    let repo = Repository::open(temp.path()).unwrap();

    assert_eq!(
        arche_client::pull(&repo, false, false).unwrap(),
        arche_client::PullOutcome::Normal
    );

    assert_eq!(
        *first_pages.lock().unwrap(),
        vec![None, None],
        "the pull judged the branch from one walk of the listing of every record, although \
         the server answers every walk with a fresh listing"
    );
    assert_eq!(
        repo.ref_hash("refs/remotes/origin/main").unwrap(),
        Some(after),
        "the ref the pull read is not the tip the second walk carried"
    );
    assert_eq!(
        repo.head_commit().unwrap(),
        after,
        "the pull did not fast-forward to the tip the remote has"
    );
}

/// A clone asks until the branch it is to be built around is here, and the branches the
/// transfer left were dropped at that point: they then had no
/// `refs/remotes/origin/<branch>`, were not in `remote_branches`, and got no local branch,
/// so `arche checkout <branch>` said "branch <branch> does not exist" about a branch the
/// remote has - and a clone, unlike a fetch, is over: nothing corrects it afterwards.
///
/// Every branch the first transfer left is taken again on its own (its listing, not the
/// whole repository's) before the local branches are written, so the repository is built
/// around the remote's refs and not around a subset of them.
#[test]
fn a_clone_carries_every_branch_the_first_transfer_left() {
    let origin_dir = TempDir::new().unwrap();
    let origin = Repository::init(origin_dir.path()).unwrap();
    origin.create_technical_system("on-main").unwrap();
    origin.add_all().unwrap();
    let main = origin.commit_index("on main", false).unwrap();
    origin.branch_create("other").unwrap();
    origin.checkout("other", false).unwrap();
    origin.create_technical_system("on-other").unwrap();
    origin.add_all().unwrap();
    let other = origin.commit_index("on other", false).unwrap();
    // The commit `other` is pushed to while the clone reads.
    origin.create_technical_system("pushed-later").unwrap();
    origin.add_all().unwrap();
    let moved = origin.commit_index("pushed later", false).unwrap();

    let mut listing = origin.branch_names("main").unwrap();
    listing.extend(origin.branch_names("other").unwrap());
    listing.sort();
    listing.dedup();
    let mut served = BTreeMap::new();
    for relative in &listing {
        if let Some(bytes) = origin.record_bytes(relative).unwrap() {
            served.insert(relative.clone(), bytes);
        }
    }
    let scoped = BTreeMap::from([("other".to_owned(), origin.branch_names("other").unwrap())]);
    let (address, first_pages) = moving_remote(
        vec![("main".to_owned(), main), ("other".to_owned(), other)],
        vec![("main".to_owned(), main), ("other".to_owned(), moved)],
        listing,
        scoped,
        served,
    );
    let temp = TempDir::new().unwrap();
    let url = format!("http://{address}/repo");
    let dir = temp.path().join("clone");

    let repo = arche_client::clone_from(&url, &dir, Some("main")).unwrap();

    assert_eq!(
        *first_pages.lock().unwrap(),
        vec![None, Some("other".to_owned())],
        "the branch the transfer left was not taken again on its own"
    );
    assert_eq!(
        repo.ref_hash("refs/remotes/origin/other").unwrap(),
        Some(moved),
        "a branch the first transfer left got no remote-tracking ref"
    );
    assert_eq!(
        repo.ref_hash("refs/heads/other").unwrap(),
        Some(moved),
        "a branch the first transfer left got no local branch"
    );
    assert_eq!(repo.head_commit().unwrap(), main);
}

/// The local-path transport carries every branch the remote repository has, as the others
/// do after a transfer that carried every name: the copy brings every record tree, so a
/// branch the remote has is one this clone can name. A branch left out here is one
/// `arche checkout <branch>` says does not exist (it starts from
/// `refs/remotes/origin/<branch>`), and one an agent's preparation reads as "the remote has
/// no such branch" - and answers by creating it on the current commit, which the remote
/// then refuses as a non-fast-forward.
#[test]
fn a_local_clone_carries_every_branch_the_remote_has() {
    let origin_dir = TempDir::new().unwrap();
    let origin = Repository::init(origin_dir.path()).unwrap();
    origin.create_technical_system("on-main").unwrap();
    origin.add_all().unwrap();
    let main = origin.commit_index("on main", false).unwrap();
    origin.branch_create("other").unwrap();
    origin.checkout("other", false).unwrap();
    origin.create_technical_system("on-other").unwrap();
    origin.add_all().unwrap();
    let other = origin.commit_index("on other", false).unwrap();
    let remote = origin_dir.path().to_str().unwrap().to_owned();
    let temp = TempDir::new().unwrap();
    let dir = temp.path().join("clone");

    let repo = arche_client::clone_from(&remote, &dir, Some("main")).unwrap();

    assert_eq!(
        repo.ref_hash("refs/remotes/origin/other").unwrap(),
        Some(other),
        "a branch of the remote repository got no remote-tracking ref"
    );
    assert_eq!(
        repo.ref_hash("refs/heads/other").unwrap(),
        Some(other),
        "a branch of the remote repository got no local branch"
    );
    assert_eq!(
        repo.ref_hash("refs/remotes/origin/main").unwrap(),
        Some(main)
    );
    assert_eq!(repo.head_commit().unwrap(), main);
    // And it can be checked out, which is the answer the ref is there for.
    repo.checkout("other", false).unwrap();
    assert_eq!(repo.head_commit().unwrap(), other);
}

/// The remote of a repository whose branches grow while a transfer repairs one of them.
///
/// `main` is one branch, `other` is pushed to while the first transfer of a client reads,
/// and `fresh` is created while the repair taken for `other` reads: a branch the repair
/// scoped to `other` neither points nor reports. `first_pages` names the branch of every
/// walk the stub served, as in [`stepping_remote`].
struct GrowingRemote {
    address: SocketAddr,
    first_pages: Arc<Mutex<Vec<Option<String>>>>,
    main: CommitHash,
    other_before: CommitHash,
    other_after: CommitHash,
    fresh: CommitHash,
}

fn growing_remote(dir: &std::path::Path) -> GrowingRemote {
    let origin = Repository::init(dir).unwrap();
    origin.create_technical_system("on-main").unwrap();
    origin.add_all().unwrap();
    let main = origin.commit_index("on main", false).unwrap();
    origin.branch_create("other").unwrap();
    origin.checkout("other", false).unwrap();
    origin.create_technical_system("on-other").unwrap();
    origin.add_all().unwrap();
    let other_before = origin.commit_index("on other", false).unwrap();
    origin.create_technical_system("pushed-later").unwrap();
    origin.add_all().unwrap();
    let other_after = origin.commit_index("pushed later", false).unwrap();
    origin.branch_create("fresh").unwrap();
    origin.checkout("fresh", false).unwrap();
    origin.create_technical_system("on-fresh").unwrap();
    origin.add_all().unwrap();
    let fresh = origin.commit_index("on fresh", false).unwrap();

    // `fresh` is branched off the tip `other` was pushed to, so the records of `main` and
    // `fresh` are every record of the three branches.
    let mut listing = origin.branch_names("main").unwrap();
    listing.extend(origin.branch_names("fresh").unwrap());
    listing.sort();
    listing.dedup();
    let mut served = BTreeMap::new();
    for relative in &listing {
        if let Some(bytes) = origin.record_bytes(relative).unwrap() {
            served.insert(relative.clone(), bytes);
        }
    }
    let scoped = BTreeMap::from([
        ("other".to_owned(), origin.branch_names("other").unwrap()),
        ("fresh".to_owned(), origin.branch_names("fresh").unwrap()),
    ]);
    let (address, first_pages) = stepping_remote(
        vec![
            vec![
                ("main".to_owned(), main),
                ("other".to_owned(), other_before),
            ],
            // `other` is pushed to while the first walk of the first transfer reads.
            vec![("main".to_owned(), main), ("other".to_owned(), other_after)],
            // `fresh` is created while the repair taken for `other` reads.
            vec![
                ("main".to_owned(), main),
                ("other".to_owned(), other_after),
                ("fresh".to_owned(), fresh),
            ],
        ],
        listing,
        scoped,
        served,
    );
    GrowingRemote {
        address,
        first_pages,
        main,
        other_before,
        other_after,
        fresh,
    }
}

/// A branch another client creates while a branch the first transfer left is taken again
/// is in no work list that transfer produces: the repair is scoped to the branch it was
/// taken for, so `publish_and_point_at` skips every other ref - the new branch included -
/// and reports none of them as left. What a caller reads as the remote is the whole ref
/// listing all the same, and `agent-runtime` reads a missing `refs/remotes/origin/<branch>`
/// as "the remote does not have this branch": a fetch that ends `Ok` without that ref
/// sends a prepare after a branch the remote has, or pushes a branch it thinks is new.
///
/// The refs are judged against the listing the last transfer read, so a branch the remote
/// gained under a repair is taken again like the ones the first transfer left.
#[test]
fn a_fetch_points_a_branch_the_remote_created_while_another_was_repaired() {
    let origin_dir = TempDir::new().unwrap();
    let remote = growing_remote(origin_dir.path());
    let temp = TempDir::new().unwrap();
    let url = format!("http://{}/repo", remote.address);
    let repo = open_with_remote(temp.path(), &url);
    repo.set_ref("refs/remotes/origin/main", remote.main)
        .unwrap();
    repo.set_ref("refs/remotes/origin/other", remote.other_before)
        .unwrap();

    arche_client::fetch(&repo).unwrap();

    assert_eq!(
        *remote.first_pages.lock().unwrap(),
        vec![None, Some("other".to_owned()), Some("fresh".to_owned())],
        "the branch the remote gained under the repair was not taken again"
    );
    assert_eq!(
        repo.ref_hash("refs/remotes/origin/main").unwrap(),
        Some(remote.main)
    );
    assert_eq!(
        repo.ref_hash("refs/remotes/origin/other").unwrap(),
        Some(remote.other_after),
        "the branch the first transfer left was not taken again"
    );
    assert_eq!(
        repo.ref_hash("refs/remotes/origin/fresh").unwrap(),
        Some(remote.fresh),
        "a branch the remote created while another was repaired was left without a ref"
    );
}

/// The same window, for a clone: the branches are read once, after the transfers, and a
/// clone is over at that point - there is no later `arche fetch` to correct a branch that
/// was never pointed, so `arche checkout <branch>` says "branch <branch> does not exist"
/// about a branch the remote has.
#[test]
fn a_clone_carries_a_branch_the_remote_created_while_another_was_repaired() {
    let origin_dir = TempDir::new().unwrap();
    let remote = growing_remote(origin_dir.path());
    let temp = TempDir::new().unwrap();
    let url = format!("http://{}/repo", remote.address);
    let dir = temp.path().join("clone");

    let repo = arche_client::clone_from(&url, &dir, Some("main")).unwrap();

    assert_eq!(
        repo.ref_hash("refs/remotes/origin/fresh").unwrap(),
        Some(remote.fresh),
        "a branch the remote created while another was repaired got no remote-tracking ref"
    );
    assert_eq!(
        repo.ref_hash("refs/heads/fresh").unwrap(),
        Some(remote.fresh),
        "a branch the remote created while another was repaired got no local branch"
    );
    assert_eq!(repo.head_commit().unwrap(), remote.main);
}

/// A clone that fails leaves nothing behind: every error it returns asks for the same
/// clone again, in the directory it was given, and `Repository::init` refuses a root that
/// already has `.arche`. A repository left by a failed clone therefore turns every rerun
/// into `.arche already exists`, and one that is opened again looks like a clone that
/// finished - the user has to find and remove the directory.
///
/// The failure used here is the one a `--branch` typo gets, and it comes after the
/// repository has been made: the stub names two branches, the clone asks for a third.
#[test]
fn a_clone_that_fails_leaves_no_repository_a_rerun_cannot_get_past() {
    let origin_dir = TempDir::new().unwrap();
    let origin = Repository::init(origin_dir.path()).unwrap();
    let main = origin.head_commit().unwrap();
    let elsewhere = CommitHash(Hash32::sha256(b"a branch this clone does not ask for"));
    let address = two_branch_remote(&main.to_hex(), &elsewhere.to_hex());
    let url = format!("http://{address}/repo");
    let temp = TempDir::new().unwrap();
    let dir = temp.path().join("clone");

    let error = arche_client::clone_from(&url, &dir, Some("typo")).unwrap_err();
    assert!(
        format!("{error:#}").contains("remote branch typo not found"),
        "the clone failed for another reason: {error:#}"
    );
    assert!(
        !dir.join(".arche").exists(),
        "a failed clone left the repository it made behind"
    );
    // The rerun the error asks for: the same directory, and the same answer.
    let again = arche_client::clone_from(&url, &dir, Some("typo")).unwrap_err();
    assert!(
        format!("{again:#}").contains("remote branch typo not found"),
        "the rerun stopped at what the failed clone left behind: {again:#}"
    );
}

/// A clone holds its own lease on the `.arche` it fills for the whole clone
/// (`CloneLease`), so a rerun reads the directory a killed clone left as that clone's
/// leftover and builds the clone again - not as a repository to be answered
/// `already exists` about.
///
/// The directory here is what a kill in the middle of the transfer leaves: the
/// repository the clone's build published (bootstrap commit, head ref, both tables),
/// no remote-tracking refs at all, and the clone's lease free - an operating-system
/// lock the kernel released with the process. A rerun that read it as a clone that
/// finished would hand back a repository with none of the remote's branches, and the
/// only command that fills it - another `arche clone` - is answered `already exists`.
#[test]
fn a_clone_takes_back_the_leftover_of_a_clone_that_was_killed() {
    let origin_dir = TempDir::new().unwrap();
    let origin = Repository::init(origin_dir.path()).unwrap();
    origin.create_technical_system("on-main").unwrap();
    origin.add_all().unwrap();
    let main = origin.commit_index("on main", false).unwrap();
    let remote = origin_dir.path().to_str().unwrap().to_owned();
    let temp = TempDir::new().unwrap();
    let dir = temp.path().join("clone");

    let killed = Repository::init(&dir).unwrap();
    assert_ne!(
        killed.head_commit().unwrap(),
        main,
        "the test's leftover already holds the remote's branch tip"
    );
    // The lease a killed clone leaves: the file is there, nobody holds the lock.
    std::fs::write(dir.join(".arche/clone.lock"), b"").unwrap();

    let repo = arche_client::clone_from(&remote, &dir, None).unwrap();
    assert_eq!(repo.head_commit().unwrap(), main);
    assert_eq!(
        repo.ref_hash("refs/remotes/origin/main").unwrap(),
        Some(main),
        "the clone that took its leftover back did not point the remote-tracking ref"
    );

    // A clone that finished took its lease down, so a lease file that outlived the clone
    // (a removal that failed) says `finished` - the directory is not a leftover either: the
    // repository stays as the clone left it.
    std::fs::write(dir.join(".arche/clone.lock"), b"finished").unwrap();
    let again = arche_client::clone_from(&remote, &dir, None).unwrap_err();
    assert!(
        format!("{again:#}").contains("already exists"),
        "a finished clone was taken apart by a rerun: {again:#}"
    );
    assert_eq!(Repository::open(&dir).unwrap().head_commit().unwrap(), main);
    // The lease answers for a clone, so opening the repository takes the marker down: a
    // directory a command is working in is not the unfinished work of the clone that made
    // it, and the next clone has to answer `already exists` about it instead of taking it
    // back.
    assert!(
        !dir.join(".arche/clone.lock").exists(),
        "the marker of a finished clone outlived the command that opened the repository"
    );
    let after = arche_client::clone_from(&remote, &dir, None).unwrap_err();
    assert!(
        format!("{after:#}").contains("already exists"),
        "a rerun took the repository apart after the marker was taken down: {after:#}"
    );
    assert_eq!(Repository::open(&dir).unwrap().head_commit().unwrap(), main);
}

/// The same, for a clone from a local repository: the branch is read from the other
/// repository before the directory is made, so a branch it does not have costs nothing
/// to undo.
#[test]
fn a_local_clone_of_a_branch_that_does_not_exist_leaves_nothing_behind() {
    let origin_dir = TempDir::new().unwrap();
    let origin = Repository::init(origin_dir.path()).unwrap();
    origin.create_technical_system("on-main").unwrap();
    origin.add_all().unwrap();
    origin.commit_index("on main", false).unwrap();
    let remote = origin_dir.path().to_str().unwrap().to_owned();
    let temp = TempDir::new().unwrap();
    let dir = temp.path().join("clone");

    let error = arche_client::clone_from(&remote, &dir, Some("typo")).unwrap_err();
    assert!(
        format!("{error:#}").contains("refs/heads/typo"),
        "the clone failed for another reason: {error:#}"
    );
    assert!(
        !dir.join(".arche").exists(),
        "a failed clone left the repository it made behind"
    );
    let again = arche_client::clone_from(&remote, &dir, Some("typo")).unwrap_err();
    assert!(
        format!("{again:#}").contains("refs/heads/typo"),
        "the rerun stopped at what the failed clone left behind: {again:#}"
    );
}

/// Two clones told to make the same directory at the same time: the one that loses the
/// claim on `.arche` says so, and the repository the other one is building is still there
/// when both are done.
///
/// What a clone removes when it fails is the directory its own atomic `create_dir` made
/// (`Repository::init_claiming`), not a `.arche` that was missing when the clone looked:
/// a look is an answer the other clone invalidates by making the repository in between,
/// and a cleanup that acted on it removed a directory another process was writing into -
/// the other clone then finished against a directory that no longer existed, and its
/// error pointed at a directory the first one had just deleted. The barrier puts both
/// clones into that window together, `ROUNDS` times.
#[test]
fn two_clones_of_one_directory_do_not_take_each_others_repository_away() {
    const ROUNDS: usize = 16;
    let origin_dir = TempDir::new().unwrap();
    let origin = Repository::init(origin_dir.path()).unwrap();
    origin.create_technical_system("on-main").unwrap();
    origin.add_all().unwrap();
    let main = origin.commit_index("on main", false).unwrap();
    let remote = origin_dir.path().to_str().unwrap().to_owned();

    for round in 0..ROUNDS {
        let temp = TempDir::new().unwrap();
        let dir = temp.path().join("clone");
        let barrier = Arc::new(Barrier::new(2));
        let handle = |barrier: Arc<Barrier>, dir: &std::path::Path| {
            let remote = remote.clone();
            let dir = dir.to_path_buf();
            thread::spawn(move || {
                barrier.wait();
                arche_client::clone_from(&remote, &dir, None)
            })
        };
        let handles = [handle(Arc::clone(&barrier), &dir), handle(barrier, &dir)];
        let outcomes: Vec<String> = handles
            .into_iter()
            .map(|handle| match handle.join().unwrap() {
                Ok(repo) => format!("cloned into {}", repo.root().display()),
                Err(error) => format!("{error:#}"),
            })
            .collect();
        let clones = outcomes
            .iter()
            .filter(|outcome| outcome.starts_with("cloned"))
            .count();
        assert_eq!(
            clones, 1,
            "round {round}: one of two clones into one directory has to make it: {outcomes:?}"
        );
        let error = outcomes
            .iter()
            .find(|outcome| !outcome.starts_with("cloned"))
            .unwrap();
        assert!(
            error.contains("already exists"),
            "round {round}: the clone that lost the directory failed for another reason: {error}"
        );
        // The winner's repository, with everything a clone promises, including the
        // branch tip - a `.arche` removed and re-created under it would not have this.
        let kept = Repository::open(&dir).unwrap();
        assert_eq!(
            kept.ref_hash("refs/heads/main").unwrap(),
            Some(main),
            "round {round}: the clone that made the directory left it without the remote's \
             branch: {outcomes:?}"
        );
        assert_eq!(kept.head_commit().unwrap(), main, "round {round}");
    }
}

/// The remote of a repository whose branch set grows under every repair, for more repairs
/// than one branch may cost.
///
/// `main` is one branch, `other` is pushed to while the first transfer of a client reads,
/// and `fresh0` .. `fresh5` are created one per repair: each repair's ref listing names the
/// next one, which the repair itself neither points (it is scoped to its own branch) nor
/// reports. That is the state a shared remote is in while other tasks are prepared - every
/// `arche push` of a new `code/<task-id>` is one of these - and six of them is more than a
/// branch may cost, so it is more than a transfer's budget may be spent on the remote.
struct GrowingBranchSet {
    address: SocketAddr,
    first_pages: Arc<Mutex<Vec<Option<String>>>>,
    main: CommitHash,
    other_before: CommitHash,
    other_after: CommitHash,
    fresh: Vec<(String, CommitHash)>,
}

fn growing_branch_set(dir: &std::path::Path) -> GrowingBranchSet {
    let origin = Repository::init(dir).unwrap();
    origin.create_technical_system("on-main").unwrap();
    origin.add_all().unwrap();
    let main = origin.commit_index("on main", false).unwrap();
    origin.branch_create("other").unwrap();
    origin.checkout("other", false).unwrap();
    origin.create_technical_system("on-other").unwrap();
    origin.add_all().unwrap();
    let other_before = origin.commit_index("on other", false).unwrap();
    origin.create_technical_system("pushed-later").unwrap();
    origin.add_all().unwrap();
    let other_after = origin.commit_index("pushed later", false).unwrap();

    // One branch per repair the fetch is expected to take, each on top of the one before
    // it, so the records of the last one reach every commit of the others.
    let mut fresh = Vec::new();
    for index in 0..6 {
        let branch = format!("fresh{index}");
        origin.branch_create(&branch).unwrap();
        origin.checkout(&branch, false).unwrap();
        let message = format!("on-{branch}");
        origin.create_technical_system(&message).unwrap();
        origin.add_all().unwrap();
        let hash = origin.commit_index(&message, false).unwrap();
        fresh.push((branch, hash));
    }

    let mut listing = origin.branch_names("main").unwrap();
    listing.extend(origin.branch_names(&fresh.last().unwrap().0).unwrap());
    listing.sort();
    listing.dedup();
    let mut served = BTreeMap::new();
    for relative in &listing {
        if let Some(bytes) = origin.record_bytes(relative).unwrap() {
            served.insert(relative.clone(), bytes);
        }
    }
    let mut scoped = BTreeMap::new();
    for branch in std::iter::once("other".to_owned()).chain(fresh.iter().map(|f| f.0.clone())) {
        scoped.insert(branch.clone(), origin.branch_names(&branch).unwrap());
    }

    // The refs the remote names, in the order its pages are served: the first transfer
    // reads `other` before it is pushed to, the repair for `other` reads the first of the
    // branches created while it runs, and each repair after that reads one more.
    let mut states = vec![
        vec![
            ("main".to_owned(), main),
            ("other".to_owned(), other_before),
        ],
        vec![("main".to_owned(), main), ("other".to_owned(), other_after)],
    ];
    for index in 1..=fresh.len() {
        let mut state = vec![("main".to_owned(), main), ("other".to_owned(), other_after)];
        state.extend(fresh[..index].iter().cloned());
        states.push(state);
    }
    let (address, first_pages) = stepping_remote(states, listing, scoped, served);
    GrowingBranchSet {
        address,
        first_pages,
        main,
        other_before,
        other_after,
        fresh,
    }
}

/// A branch the remote creates under every repair is one transfer of that branch, not a
/// spent budget: the fetch completed a branch per transfer and failed anyway, because the
/// branch set of the remote grew more times than a branch may be taken again, and it named
/// branches as "not carried" that the next transfer would have carried. The budget is per
/// branch - how many times this client may take one branch again - so a remote that keeps
/// creating branches costs one transfer each, and a fetch that completes every one of them
/// succeeds.
#[test]
fn a_fetch_completes_the_branches_a_shared_remote_creates_under_its_repairs() {
    let origin_dir = TempDir::new().unwrap();
    let remote = growing_branch_set(origin_dir.path());
    let temp = TempDir::new().unwrap();
    let url = format!("http://{}/repo", remote.address);
    let repo = open_with_remote(temp.path(), &url);
    repo.set_ref("refs/remotes/origin/main", remote.main)
        .unwrap();
    repo.set_ref("refs/remotes/origin/other", remote.other_before)
        .unwrap();

    arche_client::fetch(&repo).unwrap();

    let mut expected = vec![None, Some("other".to_owned())];
    expected.extend(remote.fresh.iter().map(|(branch, _)| Some(branch.clone())));
    assert_eq!(
        *remote.first_pages.lock().unwrap(),
        expected,
        "the fetch did not take each branch the remote created under its repairs again"
    );
    assert_eq!(
        repo.ref_hash("refs/remotes/origin/other").unwrap(),
        Some(remote.other_after),
        "the branch the first transfer left was not taken again"
    );
    for (branch, hash) in &remote.fresh {
        assert_eq!(
            repo.ref_hash(&format!("refs/remotes/origin/{branch}"))
                .unwrap(),
            Some(*hash),
            "{branch} was created by the remote while the repairs ran and was left without a ref"
        );
    }
}

/// A remote whose ref listing names one more branch on every answer it gives.
///
/// Every branch names `head`, and `head` is the one commit the stub serves the records of:
/// the first transfer carries them, so each transfer of a completion pass after that
/// completes the branch it was taken for without carrying anything - and the ref listing
/// that pass reads next names one branch more than the one before it. `refs_reads` counts
/// the answers to a ref request, so a test says how long the pass ran.
struct NamingRefsRemote {
    address: SocketAddr,
    refs_reads: Arc<AtomicUsize>,
}

fn naming_refs_remote(
    listing: Vec<String>,
    served: BTreeMap<String, Vec<u8>>,
    head: CommitHash,
) -> NamingRefsRemote {
    let refs_reads = Arc::new(AtomicUsize::new(0));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let remote_reads = Arc::clone(&refs_reads);
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let reads = Arc::clone(&remote_reads);
            let listing = listing.clone();
            let served = served.clone();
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
                let route = path.split('?').next().unwrap_or_default();
                let cursor = path
                    .split_once('?')
                    .map(|(_, query)| query)
                    .unwrap_or_default()
                    .split('&')
                    .find_map(|pair| pair.strip_prefix("after="))
                    .filter(|after| !after.is_empty())
                    .map(str::to_owned);
                let (status, body): (&str, Vec<u8>) = if route.ends_with("/refs") {
                    // The n-th answer names one branch more than the one before it.
                    let seen = reads.fetch_add(1, Ordering::SeqCst) + 1;
                    let mut body = format!("main\t{}\n", head.0.to_hex());
                    for index in 0..seen {
                        body.push_str(&format!("fresh{index}\t{}\n", head.0.to_hex()));
                    }
                    ("200 OK", body.into_bytes())
                } else if route.ends_with("/files") {
                    // Every branch names the same commit, so every branch-scoped listing
                    // names the same records.
                    let (page, _) = arche_core::protocol::listing_page(
                        listing.iter().map(String::as_str),
                        cursor.as_deref(),
                        4096,
                    );
                    ("200 OK", page.into_bytes())
                } else if let Some(relative) = route.split("/files/").nth(1) {
                    match served.get(relative) {
                        Some(bytes) => ("200 OK", bytes.clone()),
                        None => ("404 Not Found", Vec::new()),
                    }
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
    NamingRefsRemote {
        address,
        refs_reads,
    }
}

/// A completion pass whose work list the remote keeps extending is bounded as a whole.
///
/// Every transfer of this pass completes the branch it was taken for - the records are
/// all carried by the first transfer - so the per-branch budget is never spent: what keeps
/// the pass going is that the ref listing it reads next names a branch it has not taken.
/// A remote that does that - a `serve` whose refs are recomputed per request, a
/// third-party implementation, or a shared remote whose other clients keep creating
/// branches - decides how long `fetch` / `clone` runs, and the pass never returns: `fetch`
/// is a step of every Foundry prepare, and a `clone` that never returns also never drops
/// `CloneCleanup`, the only thing that reclaims the directory it made.
///
/// The pass therefore has a budget of its own, and running out of it is an error naming the
/// branches that are still not the remote's - a caller can run it again - rather than a
/// fetch that never ends.
#[test]
fn a_fetch_whose_remote_keeps_naming_branches_runs_out_of_transfers() {
    let origin_dir = TempDir::new().unwrap();
    let origin = Repository::init(origin_dir.path()).unwrap();
    origin.create_technical_system("on-main").unwrap();
    origin.add_all().unwrap();
    let head = origin.commit_index("on main", false).unwrap();
    let listing = origin.branch_names("main").unwrap();
    let mut served = BTreeMap::new();
    for relative in &listing {
        if let Some(bytes) = origin.record_bytes(relative).unwrap() {
            served.insert(relative.clone(), bytes);
        }
    }
    let remote = naming_refs_remote(listing, served, head);
    let temp = TempDir::new().unwrap();
    let url = format!("http://{}/repo", remote.address);
    let repo = open_with_remote(temp.path(), &url);

    let error = arche_client::fetch(&repo).expect_err("a remote that never stops naming branches");

    let message = format!("{error:#}");
    assert!(
        message.contains("did not carry origin/"),
        "the fetch did not name the branches it could not read: {message}"
    );
    assert!(
        message.contains("still naming branches"),
        "the fetch did not say why the pass ran out: {message}"
    );
    assert_eq!(
        message.matches("origin/").count(),
        4,
        "the error named every branch the remote had left, not a few: {message}"
    );
    // The pass did not end because one branch kept moving: ten branches were completed one
    // transfer each, and the remote was still naming new ones.
    assert_eq!(
        repo.ref_hash("refs/remotes/origin/fresh9").unwrap(),
        Some(head),
        "a transfer of the pass did not complete the branch it was taken for"
    );
    let reads = remote.refs_reads.load(Ordering::SeqCst);
    assert!(
        reads > 20,
        "the pass read the refs {reads} times: it ended before its own budget rather than \
         running it out"
    );
}

/// A local remote is copied tree by tree, so the refs it names are pointed from the branch
/// set it read - but only at a branch whose commit record is here. A copy that was killed
/// between two trees leaves a branch whose commit record is missing, and pointing
/// `refs/remotes/origin/<branch>` at it made this transport the one that recorded a tip
/// nothing can read: `fetch` succeeded, and `pull` (which rebases onto that ref) or
/// `checkout` (which creates a local branch from it) failed on the commit. Over HTTP and
/// SSH the same branch is judged by `FetchStaging::publish_and_point_at` - complete
/// listing, anchored tip, commit record here - and left stale; the local transport now
/// applies the same rule (`point_at_listing`), so the branch is named instead of recorded.
#[test]
fn a_local_fetch_does_not_point_a_ref_at_a_commit_it_cannot_read() {
    let origin_dir = TempDir::new().unwrap();
    let origin = Repository::init(origin_dir.path()).unwrap();
    origin.create_technical_system("on-main").unwrap();
    origin.add_all().unwrap();
    let main = origin.commit_index("on main", false).unwrap();
    origin.branch_create("broken").unwrap();
    origin.checkout("broken", false).unwrap();
    origin.create_technical_system("on-broken").unwrap();
    origin.add_all().unwrap();
    let broken = origin.commit_index("on broken", false).unwrap();
    origin.checkout("main", false).unwrap();
    // What a `copy_tree` killed between the commits and the objects leaves behind: the
    // branch is still named, and the commit record it names is not there.
    fs::remove_file(
        origin
            .dir()
            .join(arche_core::listing::relative_record("commits", broken.0)),
    )
    .unwrap();

    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    repo.set_remote(origin_dir.path().to_str().unwrap())
        .unwrap();
    let repo = Repository::open(temp.path()).unwrap();

    let error = arche_client::fetch(&repo).unwrap_err();
    assert!(
        format!("{error:#}").contains("origin/broken"),
        "the fetch failed for another reason: {error:#}"
    );
    assert_eq!(
        repo.ref_hash("refs/remotes/origin/broken").unwrap(),
        None,
        "a ref was pointed at a commit this repository cannot read"
    );
    // The branch the remote does carry is pointed: the rule is per branch.
    assert_eq!(
        repo.ref_hash("refs/remotes/origin/main").unwrap(),
        Some(main)
    );
}
