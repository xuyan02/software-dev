//! The resource bounds a connection is held to, and what a connection that exceeds them is answered.

mod common;

use common::*;

use std::io::{BufRead, BufReader, Read, Write};

use std::fs;
use std::net::{Shutdown, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use arche_core::Repository;
use arche_server::ServerOptions;
use tempfile::TempDir;

/// The number of connections a server serves at once is the server's, not the peer's:
/// the second connection over the limit is answered with `503` and closed instead of
/// getting a thread of its own. Without the limit, a peer that opens connections and
/// sends nothing holds one thread and one buffer each until the process runs out of fds
/// or threads, and then no request at all is accepted.
#[test]
fn a_connection_over_the_limit_is_refused() {
    let root = TempDir::new().unwrap();
    let address = serve_with(
        ServerOptions::new(root.path())
            .protected(Vec::new())
            .max_connections(1),
    );

    // The first connection says nothing at all: it is counted because it is open.
    let held = TcpStream::connect(address).unwrap();
    // Give the server time to accept it, so the second connect is judged against a
    // connection that is being served.
    thread::sleep(Duration::from_millis(300));

    let second = TcpStream::connect(address).unwrap();
    second
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut answer = String::new();
    BufReader::new(second).read_line(&mut answer).unwrap();
    assert!(
        answer.starts_with("HTTP/1.1 503"),
        "a connection over the limit was not refused: {answer:?}"
    );
    drop(held);
}

/// A peer that stops sending mid-header is given up by the connection's timeout, and the
/// answer says the request never became one. `MAX_REQUEST_HEADERS` bounds how much a
/// connection may send; the timeout bounds how long it may take, which is what keeps one
/// silent connection from holding a thread of the process for ever.
#[test]
fn a_connection_that_stops_sending_is_given_up() {
    let root = TempDir::new().unwrap();
    let address = serve_with(
        ServerOptions::new(root.path())
            .protected(Vec::new())
            .io_timeout(Duration::from_millis(200)),
    );

    let mut stream = TcpStream::connect(address).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    stream
        .write_all(b"GET /repos HTTP/1.1\r\nHost: test\r\n")
        .unwrap();
    let mut answer = String::new();
    BufReader::new(stream).read_line(&mut answer).unwrap();
    assert!(
        answer.starts_with("HTTP/1.1 400"),
        "a stalled request was not answered: {answer:?}"
    );
}

/// The token is judged on the head, before the body it declares is read: a peer without
/// the token must not make the process hold a body it sized - a slow or absent body would
/// otherwise hold a thread and its buffer for the connection timeout, which is how an
/// unauthenticated peer reached the limits that bound the body in the first place.
#[test]
fn a_request_without_the_token_is_refused_before_its_body_is_read() {
    let root = TempDir::new().unwrap();
    Repository::init(root.path().join("project")).unwrap();
    let address = serve_with(
        ServerOptions::new(root.path())
            .protected(Vec::new())
            .token(Some("secret".to_owned())),
    );

    let mut stream = TcpStream::connect(address).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    // A head that declares a body which is never sent: the answer has to be the token
    // check, not a body that never finished arriving.
    stream
        .write_all(b"POST /project/push HTTP/1.1\r\nHost: test\r\nContent-Length: 1000000\r\n\r\n")
        .unwrap();
    let mut answer = String::new();
    BufReader::new(stream).read_line(&mut answer).unwrap();
    assert!(
        answer.starts_with("HTTP/1.1 401"),
        "the token was checked after the body: {answer:?}"
    );
}

/// One request may take one bounded amount of time, and the bound is the request's, not
/// each read's: a peer that sends one byte inside every read window never trips the
/// per-operation timeout, and without a deadline it would hold a thread - and the share of
/// the process's body budget its request counted - for as long as it liked. What it gets
/// instead is the answer that its request never became one.
#[test]
fn a_request_that_trickles_past_the_deadline_is_given_up() {
    let root = TempDir::new().unwrap();
    Repository::init(root.path().join("project")).unwrap();
    let address = serve_with(
        ServerOptions::new(root.path())
            .protected(Vec::new())
            // One read may wait far longer than the whole request may take, so what ends
            // the request is the deadline and not a stalled read.
            .io_timeout(Duration::from_secs(5))
            .request_timeout(Duration::from_millis(500)),
    );

    let mut stream = TcpStream::connect(address).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    stream
        .write_all(b"POST /project/push HTTP/1.1\r\nHost: test\r\nContent-Length: 1000\r\n\r\n")
        .unwrap();
    // One byte every 100 ms: inside every read window, and far past the deadline.
    for _ in 0..8 {
        thread::sleep(Duration::from_millis(100));
        if stream.write_all(b"x").is_err() {
            break;
        }
    }
    let mut answer = String::new();
    let mut body = String::new();
    let mut reader = BufReader::new(stream);
    reader.read_line(&mut answer).unwrap();
    reader.read_to_string(&mut body).unwrap();
    assert!(
        answer.starts_with("HTTP/1.1 400"),
        "a request that never finished was not given up: {answer:?}"
    );
    assert!(
        body.contains("took longer than"),
        "the answer does not say the request ran out of time: {body:?}"
    );
}

/// An answer is part of the request's time, so a peer that reads it slowly cannot hold a
/// connection slot for as long as it likes: `MAX_CONNECTIONS` bounds how many peers are
/// served at once and says nothing about for how long, and a peer that reads a few bytes
/// inside each write window never trips the per-write timeout. What it does hold is the
/// answer for as long as the request had left, and then the slot goes to the next peer -
/// which is the difference between a slow peer and a server that has no room for anybody.
#[test]
fn an_answer_that_is_read_too_slowly_gives_its_connection_back() {
    // One record larger than the socket buffers: past them the answer waits on the peer,
    // which is where a reader that is too slow is seen.
    const RECORD: usize = 32 * 1024 * 1024;

    let root = TempDir::new().unwrap();
    let repo = Repository::init(root.path().join("project")).unwrap();
    fs::create_dir_all(repo.dir().join("packs")).unwrap();
    fs::write(repo.dir().join("packs").join("big.pack"), vec![0u8; RECORD]).unwrap();
    let address = serve_with(
        ServerOptions::new(root.path())
            .protected(Vec::new())
            // One write may wait far longer than the whole request may take, so what ends
            // the answer is its deadline and not a stalled write.
            .io_timeout(Duration::from_secs(30))
            .request_timeout(Duration::from_millis(300))
            .max_connections(1),
    );

    let mut slow = TcpStream::connect(address).unwrap();
    slow.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    slow.write_all(b"GET /project/files/packs/big.pack HTTP/1.1\r\nHost: test\r\n\r\n")
        .unwrap();
    // The peer reads a little of the answer inside each write window, so every write the
    // server makes fits its own timeout and nothing but the answer's time ends it.
    let reading = Arc::new(AtomicBool::new(true));
    let mut reader_stream = slow.try_clone().unwrap();
    let peer_still_reading = Arc::clone(&reading);
    let reader = thread::spawn(move || {
        let mut chunk = [0u8; 64];
        while peer_still_reading.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(50));
            match reader_stream.read(&mut chunk) {
                Ok(0) | Err(_) => return,
                Ok(_) => {}
            }
        }
    });

    // There is one slot, and it is held by that answer, so a second request is served only
    // once the answer has been given up.
    let started = Instant::now();
    let mut served = false;
    while started.elapsed() < Duration::from_secs(5) {
        if request(address, "GET", "/repos", b"") == 200 {
            served = true;
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }

    let _ = slow.shutdown(Shutdown::Both);
    reading.store(false, Ordering::Relaxed);
    reader.join().unwrap();
    assert!(
        served,
        "an answer that was read slowly kept the only connection slot there was"
    );
}

/// What the process holds is the body bytes that arrived, not the body bytes a peer said
/// would arrive: peers that declare the largest body there is and then send nothing must
/// not take the budget of the requests that do carry one. A count taken from the declared
/// length let two of them take the whole budget - every push after them was answered
/// `503`, for as long as they kept their connections open.
#[test]
fn a_declared_body_that_was_not_sent_does_not_take_the_budget() {
    let root = TempDir::new().unwrap();
    Repository::init(root.path().join("project")).unwrap();
    let address = serve_with(
        ServerOptions::new(root.path())
            .protected(Vec::new())
            .io_timeout(Duration::from_secs(10))
            .request_timeout(Duration::from_secs(30)),
    );

    // Three peers that declare a whole bundle each and send none of it.
    let declared = (0..3)
        .map(|_| {
            let mut stream = TcpStream::connect(address).unwrap();
            stream
                .write_all(
                    b"POST /project/push HTTP/1.1\r\nHost: test\r\nContent-Length: 134217728\r\n\r\n",
                )
                .unwrap();
            stream
        })
        .collect::<Vec<_>>();
    // Give the server time to accept them and read their heads.
    thread::sleep(Duration::from_millis(300));

    // A request that does carry a body is served: the budget the peers declared is not
    // held by anyone.
    let mut stream = TcpStream::connect(address).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    stream
        .write_all(b"PUT /project/comments HTTP/1.1\r\nHost: test\r\nContent-Length: 1\r\n\r\nx")
        .unwrap();
    let mut answer = String::new();
    BufReader::new(stream).read_line(&mut answer).unwrap();
    assert!(
        !answer.starts_with("HTTP/1.1 503"),
        "the budget was taken by bodies that were declared and never sent: {answer:?}"
    );
    drop(declared);
}
