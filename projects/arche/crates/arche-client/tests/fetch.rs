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
