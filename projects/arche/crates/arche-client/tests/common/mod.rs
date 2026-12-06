//! The stub remotes and the small helpers every transfer test builds on.
//!
//! They are one module so the tests can be split by subject - a case that fails names the
//! file it is about - and so that a stub several of them need is written once.

#![allow(dead_code)]

use arche_core::{CommitHash, Hash32, Repository};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

/// The text of the one record the stub remote serves.
pub const SERVED_TEXT: &str = "staged-record";

/// The one record the stub remote serves.
///
/// A symbol is stored under the hash of its text, so the name in the listing and
/// the bytes the remote answers with have to agree: a fetch checks that before it
/// stores a record, the same way a server does when it takes a push.
pub fn served_record() -> String {
    let hex = arche_core::SymbolHash::of(SERVED_TEXT).to_hex();
    format!("symbols/{}/{}/{}", &hex[..2], &hex[2..4], hex)
}

/// The gate a [`stalling_remote`] holds its `/comments` answer behind: the test sets the
/// flag to `true` and wakes the waiter to let the transfer go on.
pub type RemoteGate = Arc<(Mutex<bool>, Condvar)>;

/// A remote that answers a fetch, except for `/comments`: that response waits
/// until the test releases it, which keeps the transfer in flight.
///
/// [`stalling_remote_signalling_arrival`] is the same remote with a way to know that the
/// transfer has actually reached that answer.
pub fn stalling_remote() -> (SocketAddr, RemoteGate) {
    let (address, gate, _arrived) = stalling_remote_signalling_arrival();
    (address, gate)
}

/// What a transfer's `/comments` read is doing, as [`stalling_remote_signalling_arrival`]
/// reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StalledRead {
    /// The request arrived and the stub is about to wait on the gate: the transfer is
    /// stalled in that read.
    Arrived,
    /// The gate was opened and the answer written: the transfer is not in that read any
    /// more.
    Answered,
}

/// [`stalling_remote`], and a signal that says a transfer has arrived at the answer the
/// remote holds.
///
/// A test that needs the transfer to be stalled *in that read* - the one that checks a
/// collection pass does not wait for a stalled transfer - cannot guess how long a machine
/// takes to get there. A fixed sleep passes on the machine that got there in time and
/// silently tests nothing on one that did not: `gc` runs while the transfer has not asked
/// for the held answer yet, succeeds at once, and every assertion holds although the
/// property was never exercised. A value on the returned channel is that answer: the
/// request arrived and the stub is about to wait on the gate, so the test knows which
/// state the transfer is in instead of assuming one.
pub fn stalling_remote_signalling_arrival() -> (SocketAddr, RemoteGate, mpsc::Receiver<StalledRead>)
{
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let (arrive, arrived) = mpsc::channel();
    let remote_gate = Arc::clone(&gate);
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let gate = Arc::clone(&remote_gate);
            let arrive = arrive.clone();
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
                    // Say that this transfer is here before waiting: a test that starts a
                    // collection pass on a guess instead of on this signal is the one this
                    // exists for.
                    let _ = arrive.send(StalledRead::Arrived);
                    // The transfer sits in this read until the test lets go.
                    let (lock, condvar) = &*gate;
                    let mut released = lock.lock().unwrap();
                    while !*released {
                        released = condvar.wait(released).unwrap();
                    }
                    drop(released);
                    let _ = arrive.send(StalledRead::Answered);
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
    (address, gate, arrived)
}

pub fn open_with_remote(root: &std::path::Path, url: &str) -> Repository {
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
pub trait ListingNames {
    fn branch_names(&self, branch: &str) -> Option<Vec<String>>;
}

impl ListingNames for Repository {
    fn branch_names(&self, branch: &str) -> Option<Vec<String>> {
        self.branch_record_listing(branch)
            .unwrap()
            .map(|listing| listing.iter().map(str::to_owned).collect())
    }
}

/// A remote whose listing names one record and paths outside the record trees.
///
/// Everything but the listing answers with a body, so a name that escapes the
/// record trees is written rather than refused by a missing response.
pub fn traversing_remote() -> SocketAddr {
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

/// A remote that lists a branch name which would leave the refs tree.
///
/// The list is the same one a real server sends (`name<TAB>hash`), so the name
/// is the only untrusted part.
pub fn ref_traversing_remote() -> SocketAddr {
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

/// A remote whose ref listing names two branches, while the records of only one
/// of them are on offer.
pub fn two_branch_remote(carried: &str, elsewhere: &str) -> SocketAddr {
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

/// A remote whose listing names a pack file that a repack has already replaced:
/// the first listing names `stale`, that file is gone, and the listing taken
/// afterwards names `fresh`, which holds the same records and is served.
pub fn repacking_remote(stale: String, fresh: String, pack: Vec<u8>) -> SocketAddr {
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

/// A remote that answers the pack its own listing named with a server error, the
/// way a server whose record store fails under it does.
pub fn failing_remote(carried: String) -> SocketAddr {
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

/// A remote whose record answer declares a body far larger than the client
/// accepts, and then sends nothing.
///
/// The declared length is the other end's number: a peer whose framing is buggy,
/// an older version, a proxy that rewrites the response or a corrupted stream can
/// name an amount unrelated to the bytes that follow. Reading it as the size to
/// allocate either waits for bytes that never come or fails the allocation, which
/// in Rust aborts the process instead of returning the error that discards the
/// staging area.
pub fn oversized_record_remote(declared: u64) -> SocketAddr {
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

/// A remote that answers every push with a failed status and a body of its own.
///
/// The request body is read before the answer is written: a client still writing its
/// bundle to a connection this server closed would see a write error instead of the
/// failed answer the test is about.
pub fn failing_push_remote(answer: Vec<u8>) -> SocketAddr {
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

/// A remote whose listing names `gone` and `kept`: the request for `gone` is
/// answered 404, and the listing taken afterwards either no longer names it - a
/// collection pass removed it - or names it again, which is a listing no transfer
/// can satisfy. `kept` is served with `kept_bytes`.
pub fn collecting_remote(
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
pub fn symbol_record_path(text: &str) -> String {
    let hex = arche_core::SymbolHash::of(text).to_hex();
    format!("symbols/{}/{}/{}", &hex[..2], &hex[2..4], hex)
}

/// The name an object record is stored under, in the shape a listing gives it.
pub fn object_record_path(hash: arche_core::Hash32) -> String {
    let hex = hash.to_hex();
    format!("objects/{}/{}/{}", &hex[..2], &hex[2..4], hex)
}

/// A remote that serves every record of `origin`'s `main`, except one it answers
/// `404` for and stops listing after the first listing: a collection pass removed
/// it between the listing and the request. `dropped` is the record path it takes.
pub fn collecting_a_record_of(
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

/// The copy of every file under `from` at `to`, so a test can hold one repository
/// out as the remote of another and take a record out of the copy alone.
pub fn copy_dir(from: &std::path::Path, to: &std::path::Path) {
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

/// A remote that answers `/refs` with `refs`, the branch-scoped listing with
/// `scoped` (status and body), and the unscoped one with `unscoped`; the flag it
/// returns says whether the unscoped listing was asked for at all.
pub fn listing_remote(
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

/// A remote whose record listing names one record that it does not have, and a different
/// one on every listing: no listing names the name the one before it lost, so a transfer
/// takes it again and again until its relist budget is spent - what a collection pass that
/// keeps running under a transfer looks like, and what a message about a transfer's lost
/// names is about. `refs` is what its ref listing says, so a test can point a branch at it.
///
/// The listings it served are counted: a test says from that how many the budget allowed.
pub fn vanishing_remote(refs: String) -> (SocketAddr, Arc<AtomicUsize>) {
    let listings = Arc::new(AtomicUsize::new(0));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let count = Arc::clone(&listings);
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let count = Arc::clone(&count);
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
                let route = path.split('?').next().unwrap_or_default();
                let (status, body): (&str, Vec<u8>) = if route.ends_with("/refs") {
                    ("200 OK", refs.clone().into_bytes())
                } else if route.ends_with("/files") {
                    // A name nothing answers for, and a new one on every listing.
                    let served = count.fetch_add(1, Ordering::SeqCst);
                    let hex = Hash32::sha256(format!("vanished {served}").as_bytes()).to_hex();
                    let name = format!("symbols/{}/{}/{}", &hex[..2], &hex[2..4], hex);
                    ("200 OK", format!("{name}\n").into_bytes())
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

pub fn open_pulling(root: &std::path::Path, url: &str) -> Repository {
    let repo = Repository::init(root).unwrap();
    repo.set_remote(url).unwrap();
    Repository::open(root).unwrap()
}

/// A remote whose listing names one pack, and that serves that pack.
pub fn single_pack_remote(name: String, pack: Vec<u8>) -> SocketAddr {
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

/// A remote whose record listing is answered one page at a time: `page` is asked for
/// the body of the page that starts after the cursor the request named (`""` for the
/// first page), and `records` maps a name a page lists to the bytes served for it.
///
/// The paging decision a fetch makes - which page it reads next, and whether it ever
/// stops - is the subject of the tests that use this, so the page bodies are theirs
/// while reading a request and writing an answer stay here.
pub fn paged_remote<F>(records: BTreeMap<String, Vec<u8>>, page: F) -> SocketAddr
where
    F: Fn(&str) -> String + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let page = Arc::new(page);
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let records = records.clone();
            let page = Arc::clone(&page);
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
                let query = path.split_once('?').map(|(_, query)| query).unwrap_or("");
                let cursor = query
                    .split('&')
                    .find_map(|pair| pair.strip_prefix("after="))
                    .unwrap_or("");
                let (status, body): (&str, Vec<u8>) = if route.ends_with("/files") {
                    ("200 OK", page(cursor).into_bytes())
                } else if let Some((_, name)) = route.split_once("/files/") {
                    match records.get(name) {
                        Some(served) => ("200 OK", served.clone()),
                        None => ("404 Not Found", Vec::new()),
                    }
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

/// A remote that answers one listing, serves `served` for every record it is asked
/// for, and counts the records it was asked for.
pub fn counting_remote(listing: String, served: Vec<u8>) -> (SocketAddr, Arc<AtomicUsize>) {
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
pub fn rewritten_under_the_transfer(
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
pub fn moving_remote(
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

/// A server older than branch-scoped listing - it answers `?branch=` with `404` and no
/// body, and every listing request with a page of the listing of every record - whose ref
/// listing moves on with every page it serves.
///
/// `states` is what its refs name, in order: the first is what they name before the first
/// page of a walk, and every page served moves them to the next state (the last one
/// stays). The counter names the branch of every first page of the listing of every
/// record the stub was asked for, which for this server is always `None`: the walk it
/// answers is the whole repository's.
pub fn whole_listing_moving_remote(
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
pub fn stepping_remote(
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

/// The remote of a repository whose branches grow while a transfer repairs one of them.
///
/// `main` is one branch, `other` is pushed to while the first transfer of a client reads,
/// and `fresh` is created while the repair taken for `other` reads: a branch the repair
/// scoped to `other` neither points nor reports. `first_pages` names the branch of every
/// walk the stub served, as in [`stepping_remote`].
pub struct GrowingRemote {
    pub address: SocketAddr,
    pub first_pages: Arc<Mutex<Vec<Option<String>>>>,
    pub main: CommitHash,
    pub other_before: CommitHash,
    pub other_after: CommitHash,
    pub fresh: CommitHash,
}

pub fn growing_remote(dir: &std::path::Path) -> GrowingRemote {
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

/// The remote of a repository whose branch set grows under every repair, for more repairs
/// than one branch may cost.
///
/// `main` is one branch, `other` is pushed to while the first transfer of a client reads,
/// and `fresh0` .. `fresh5` are created one per repair: each repair's ref listing names the
/// next one, which the repair itself neither points (it is scoped to its own branch) nor
/// reports. That is the state a shared remote is in while other tasks are prepared - every
/// `arche push` of a new `code/<task-id>` is one of these - and six of them is more than a
/// branch may cost, so it is more than a transfer's budget may be spent on the remote.
pub struct GrowingBranchSet {
    pub address: SocketAddr,
    pub first_pages: Arc<Mutex<Vec<Option<String>>>>,
    pub main: CommitHash,
    pub other_before: CommitHash,
    pub other_after: CommitHash,
    pub fresh: Vec<(String, CommitHash)>,
}

pub fn growing_branch_set(dir: &std::path::Path) -> GrowingBranchSet {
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

/// A remote whose ref listing names one more branch on every answer it gives.
///
/// Every branch names `head`, and `head` is the one commit the stub serves the records of:
/// the first transfer carries them, so each transfer of a completion pass after that
/// completes the branch it was taken for without carrying anything - and the ref listing
/// that pass reads next names one branch more than the one before it. `refs_reads` counts
/// the answers to a ref request, so a test says how long the pass ran.
pub struct NamingRefsRemote {
    pub address: SocketAddr,
    pub refs_reads: Arc<AtomicUsize>,
}

pub fn naming_refs_remote(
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

/// A remote that answers `503 Service Unavailable` to its first `busy` requests and then
/// serves a fetch or takes a push whole.
///
/// `503` is what `arche serve` answers for the three states that are about the server and
/// not about the request - every connection slot in use, the per-process body budget full,
/// the push-session table full - and each of those answers is written before the request is
/// served. A client that treats it as a failed transfer therefore reports a busy server as
/// a broken one, and a caller has no way to tell the two apart; this is the server that
/// says "busy, try again" so a test can see what the client does with it.
///
/// The count is the requests that arrived, which for one client is the requests it sent.
pub fn busy_remote(busy: usize) -> (SocketAddr, Arc<AtomicUsize>) {
    let listing = format!("{}\n", served_record());
    let requests = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&requests);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let listing = listing.clone();
            let served = counter.fetch_add(1, Ordering::SeqCst);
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
                // The body is read whether or not the request is served: a `503` here is an
                // answer to a request the server did not read, and a client that sends the
                // same bytes again is what this stub then takes.
                let mut body = vec![0u8; length];
                if reader.read_exact(&mut body).is_err() {
                    return;
                }
                if served < busy {
                    let answer = b"too many connections";
                    let _ = write!(
                        stream,
                        "HTTP/1.1 503 Service Unavailable\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        answer.len()
                    );
                    let _ = stream.write_all(answer);
                    return;
                }
                let mut words = request_line.split_whitespace();
                let method = words.next().unwrap_or_default();
                let path = words.next().unwrap_or_default();
                let route = path.split('?').next().unwrap_or_default();
                let (status, answer): (&str, Vec<u8>) =
                    if method == "POST" && route.ends_with("/push") {
                        // A bundle is what a push is: an empty one is a request a client that did
                        // not keep its body would send, and this stub refuses it so a test can see
                        // that the push sent again carried its bytes.
                        if body.is_empty() {
                            ("400 Bad Request", b"an empty bundle".to_vec())
                        } else {
                            ("200 OK", Vec::new())
                        }
                    } else if method == "PUT" && route.ends_with("/comments") {
                        // The server's answer is the table after the merge, which for a client
                        // that sent its whole table is that table.
                        ("200 OK", body)
                    } else if route.ends_with("/refs") {
                        ("200 OK", Vec::new())
                    } else if route.ends_with("/files") {
                        ("200 OK", listing.into_bytes())
                    } else if route.contains("/files/") {
                        ("200 OK", SERVED_TEXT.as_bytes().to_vec())
                    } else {
                        ("404 Not Found", Vec::new())
                    };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    answer.len()
                );
                let _ = stream.write_all(&answer);
            });
        }
    });
    (address, requests)
}
