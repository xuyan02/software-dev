//! The server and request helpers every test in this crate needs.
//!
//! They are one module so the tests can be split by the rule they pin (`transport`, `errors`,
//! `limits`, `names`, `paging`) without each file growing its own copy of "start a server, send
//! one request, read the answer": a copy is how the request helper used to drift, with one
//! version reading the status only and another reading header and body separately.

#![allow(dead_code)]

use arche_server::{ServerOptions, serve_with_listener};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;
use tempfile::TempDir;

/// Start a server over `root` and return its address.
pub fn serve(root: &TempDir) -> SocketAddr {
    serve_with(ServerOptions::new(root.path()).protected(Vec::new()))
}

/// A server started with options of the test's own choosing, on a listener it made.
pub fn serve_with(options: ServerOptions) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    thread::spawn(move || {
        let _ = serve_with_listener(&options, listener);
    });
    address
}

/// One request, one connection: the status code the server answered with.
pub fn request(address: SocketAddr, method: &str, path: &str, body: &[u8]) -> u16 {
    request_with(address, method, path, body, None).0
}

/// The same request when the client reads the answer's body too.
pub fn request_with_body(
    address: SocketAddr,
    method: &str,
    path: &str,
    body: &[u8],
) -> (u16, Vec<u8>) {
    request_with(address, method, path, body, None)
}

/// One request, one connection: the status code and the body of the answer, with a bearer
/// token when the client presents one. Every test reads its answer through this, so a test
/// cannot check a status the server sent without also being able to see what came with it.
pub fn request_with(
    address: SocketAddr,
    method: &str,
    path: &str,
    body: &[u8],
    authorization: Option<&str>,
) -> (u16, Vec<u8>) {
    let mut stream = TcpStream::connect(address).unwrap();
    let authorization = match authorization {
        Some(value) => format!("Authorization: {value}\r\n"),
        None => String::new(),
    };
    write!(
        stream,
        "{method} {path} HTTP/1.1\r\nHost: test\r\nContent-Length: {}\r\n{authorization}\r\n",
        body.len()
    )
    .unwrap();
    stream.write_all(body).unwrap();
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let status = line
        .split_whitespace()
        .nth(1)
        .and_then(|status| status.parse().ok())
        .unwrap_or(0);
    let mut length = 0usize;
    loop {
        let mut header = String::new();
        reader.read_line(&mut header).unwrap();
        if header.trim().is_empty() {
            break;
        }
        if let Some(value) = header
            .to_ascii_lowercase()
            .strip_prefix("content-length:")
            .map(str::trim)
            .and_then(|value| value.parse().ok())
        {
            length = value;
        }
    }
    let mut bytes = vec![0u8; length];
    reader.read_exact(&mut bytes).unwrap();
    (status, bytes)
}

/// Open a push session the way a client does: the server names the session, and every later
/// request of that upload carries the name it answered. A client cannot bring the name
/// itself, because two uploads that picked the same one would stage into one area and
/// publish each other's records, so the id comes back here and is used from then on.
pub fn push_session(address: SocketAddr) -> String {
    let (status, body) = request_with_body(address, "POST", "/project/push-session", b"");
    assert_eq!(status, 200, "the server did not open a push session");
    String::from_utf8(body).expect("a session name is text")
}

/// A proxy in front of `upstream` that records the path of every request, so a test
/// can see what a transfer actually carried.
pub fn counting_proxy(upstream: SocketAddr) -> (SocketAddr, Arc<Mutex<Vec<String>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let recorded = Arc::clone(&seen);
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut client) = stream else { break };
            let recorded = Arc::clone(&recorded);
            thread::spawn(move || {
                // The head is read a byte at a time: what follows it is the body,
                // and that goes to the server as it arrives.
                let mut head = Vec::new();
                let mut byte = [0u8; 1];
                while !head.ends_with(b"\r\n\r\n") {
                    match client.read(&mut byte) {
                        Ok(0) | Err(_) => return,
                        Ok(_) => head.push(byte[0]),
                    }
                }
                if let Some(path) = String::from_utf8_lossy(&head).split_whitespace().nth(1) {
                    recorded.lock().unwrap().push(path.to_owned());
                }
                let Ok(mut server) = TcpStream::connect(upstream) else {
                    return;
                };
                if server.write_all(&head).is_err() {
                    return;
                }
                let mut upload = client.try_clone().unwrap();
                let mut download = server.try_clone().unwrap();
                let forward = thread::spawn(move || {
                    let _ = std::io::copy(&mut upload, &mut server);
                    let _ = server.shutdown(Shutdown::Write);
                });
                let _ = std::io::copy(&mut download, &mut client);
                let _ = client.shutdown(Shutdown::Write);
                let _ = forward.join();
            });
        }
    });
    (address, seen)
}
