//! Test support for the tools that talk HTTP.
//!
//! Every tool goes through `FoundryClient`, so proving "the call the skill
//! writes reaches the right route" needs a server. This module answers exactly
//! one request and hands the raw request back, so a tool test can assert both
//! what the server answered and which method/path the tool used.

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// One request: read it, answer `status`/`body`, and hand the raw request back.
pub(crate) async fn one_request_stub(
    status: &'static str,
    body: &'static str,
) -> (String, tokio::task::JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind the stub listener");
    let address = listener.local_addr().expect("stub address");
    let handle = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.expect("accept the request");
        let request = read_request(&mut socket).await;
        let response = format!(
            "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        socket
            .write_all(response.as_bytes())
            .await
            .expect("write the stub response");
        let _ = socket.shutdown().await;
        request
    });
    (format!("http://{address}"), handle)
}

/// Reads one HTTP request: the headers, then as many body bytes as
/// `content-length` announces.
pub(crate) async fn read_request(socket: &mut TcpStream) -> String {
    let mut data = Vec::new();
    let mut buffer = [0u8; 4096];
    loop {
        let read = socket.read(&mut buffer).await.expect("read the request");
        if read == 0 {
            break;
        }
        data.extend_from_slice(&buffer[..read]);
        let text = String::from_utf8_lossy(&data).to_string();
        let Some(headers_end) = text.find("\r\n\r\n") else {
            continue;
        };
        let content_length = text[..headers_end]
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse::<usize>().ok())?
            })
            .unwrap_or(0);
        if data.len() >= headers_end + 4 + content_length {
            break;
        }
    }
    String::from_utf8_lossy(&data).to_string()
}
