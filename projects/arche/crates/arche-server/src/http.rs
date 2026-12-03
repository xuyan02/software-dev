//! The HTTP transport: connections, requests, routes, and the answers they carry.

use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use arche_core::pack::decode_bundle;
use arche_core::protocol::{
    BRANCH_NOT_FOUND, decode_query_value, valid_record_path, validate_repository_name,
};
use arche_core::{AlreadyExists, Repository, is_unfinished_initialisation};

use crate::answers::{
    ListingAnswer, ListingRequest, listing_answer, listing_query, listing_too_large_body,
    record_answer, ref_listing,
};
use crate::body::{Body, BodyBudget, BodyReservation, MAX_IN_FLIGHT_BODIES, RequestBody};
use crate::options::ServerOptions;
use crate::push::{Push, PushPolicy, RefUpdates, push_answer, push_updates, stage_bundle};
use crate::session::{PushSession, PushSessions, SessionFull, SessionGivenUp, TooManySessions};

/// Most a request's header block may occupy.
///
/// The end of the headers is only known once it has been read, so the block
/// itself needs a bound: the process serves every repository under the root.
pub(crate) const MAX_REQUEST_HEADERS: usize = 64 * 1024;

/// One request: the line it carried, and the body that followed its head.
pub(crate) struct Request {
    method: String,
    path: String,
    body: RequestBody,
}

/// Serve every repository under `options.root` over HTTP. Blocks forever.
pub fn serve(options: &ServerOptions) -> Result<()> {
    fs::create_dir_all(&options.root)?;
    let listener =
        TcpListener::bind(&options.listen).with_context(|| format!("bind {}", options.listen))?;
    serve_with_listener(options, listener)
}

/// Serve on an already-bound listener, so tests and embedders can choose the
/// address before starting the loop.
pub fn serve_with_listener(options: &ServerOptions, listener: TcpListener) -> Result<()> {
    fs::create_dir_all(&options.root)?;
    options.validate()?;
    // The branch rule is served here, so it is said here: a set that took effect only by
    // default (or a `--protect` that replaced `main` instead of adding to it) is not
    // something the operator has to guess or re-read the flag definitions for.
    eprintln!(
        "arche listening on {} (protected branches: {})",
        listener.local_addr()?,
        options.protected_line()
    );
    // One registry for the whole root: a push session spans requests, and the
    // threads below are only the concurrency of the transport.
    let sessions = Arc::new(PushSessions::default());
    // The connections this server is serving, and the most it may serve at once: the
    // number of threads - and of the buffers they hold - is decided here, not by whoever
    // connects.
    let connections = Arc::new(Connections::new(options.max_connections));
    // The bodies being read right now, charged against one budget for the process: how
    // much of the process a peer can take is this, and not the product of the connection
    // limit and the body limits.
    let context = Arc::new(ServeContext {
        root: options.root.clone(),
        token: options.token.clone(),
        admin_token: options.admin_token.clone(),
        protected: options.protected.clone().into(),
        sessions,
        bodies: Arc::new(BodyBudget::new()),
        io_timeout: options.io_timeout,
        request_timeout: options.request_timeout,
    });
    loop {
        // An error from `accept` is about one attempt - a connection reset before it
        // became one, the fd limit of the process - and not about the listener: ending
        // the loop would stop serving every repository under the root because one
        // connect failed. The pause keeps a listener that fails every time from spinning.
        let stream = match listener.accept() {
            Ok((stream, _)) => stream,
            Err(error) => {
                eprintln!("arche-server: accept failed: {error}");
                thread::sleep(ACCEPT_BACKOFF);
                continue;
            }
        };
        // Counted before anything is read from it: what the limit bounds is what a peer
        // has opened, not what it has sent.
        let Some(connection) = connections.enter() else {
            refuse_connection(
                stream,
                Deadline::new(options.io_timeout, options.request_timeout),
            );
            continue;
        };
        // No wait is set on the connection here: every read and every write of it is made
        // under the deadline of the request it belongs to ([`Deadline`]), which is the one
        // place that decides how long an operation may wait - a connection-wide default
        // would be a second bound, and the one that says nothing about the request.
        let context = Arc::clone(&context);
        thread::spawn(move || {
            // The guard of the connection is this thread: the count goes back down when
            // the thread ends, whether the request succeeded or not.
            let _connection = connection;
            if let Err(error) = handle(stream, &context) {
                eprintln!("{error:#}");
            }
        });
    }
}

/// How long the accept loop waits before trying again after an error.
///
/// A listener whose `accept` fails every time - the fd limit exhausted, and then reached
/// again as soon as a connection closes - would turn the loop into a busy one; the pause
/// makes such a state a slow retry instead.
pub(crate) const ACCEPT_BACKOFF: Duration = Duration::from_secs(1);

/// The connections one server is serving, and the most it may serve at once.
pub(crate) struct Connections {
    live: AtomicUsize,
    max: usize,
}

impl Connections {
    pub(crate) fn new(max: usize) -> Self {
        Self {
            live: AtomicUsize::new(0),
            max,
        }
    }

    /// Count one connection, or answer `None` when the server is already at its limit.
    ///
    /// The limit is at least one, which the server checks before it starts
    /// ([`ServerOptions::validate`]): a bound of zero would serve nothing while looking
    /// like a busy server, so it is refused as a configuration rather than accepted as a
    /// policy. The count may pass the limit for an instant - two threads counting at once -
    /// and is put back before the connection is refused.
    pub(crate) fn enter(self: &Arc<Self>) -> Option<ConnectionGuard> {
        let live = self.live.fetch_add(1, Ordering::AcqRel) + 1;
        if live > self.max {
            self.live.fetch_sub(1, Ordering::AcqRel);
            return None;
        }
        Some(ConnectionGuard {
            connections: Arc::clone(self),
        })
    }
}

/// One connection that is being served; dropping it hands the slot to the next peer.
pub(crate) struct ConnectionGuard {
    connections: Arc<Connections>,
}

impl Drop for ConnectionGuard {
    fn drop(&mut self) {
        self.connections.live.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Answer a peer the server has no slot for, and close.
///
/// The answer is the transport's own (nothing was read from it, so it is not an HTTP
/// request that failed); saying so is what lets a client tell "busy, try again" from a
/// connection that was dropped for another reason. It is written under a deadline of its
/// own ([`Deadline::new`] from the server's timeouts) because a refused peer reads it,
/// and a peer that does not read the refusal must not keep the answer - and the thread
/// writing it - alive any longer than one request may take.
pub(crate) fn refuse_connection(mut stream: TcpStream, deadline: Deadline) {
    let _ = write_response(
        &mut stream,
        deadline,
        "503 Service Unavailable",
        b"too many connections",
    );
    let _ = stream.shutdown(Shutdown::Both);
}

/// What every connection of one server is served with.
///
/// The root and the tokens are the policy; the session registry and the body budget are
/// the state the connections share. They are one value because they belong to one
/// server: a second copy of any of them - a second session registry, a second budget - is
/// a second limit that does not limit what the first one does.
pub(crate) struct ServeContext {
    root: PathBuf,
    token: Option<String>,
    admin_token: Option<String>,
    protected: Arc<[String]>,
    sessions: Arc<PushSessions>,
    bodies: Arc<BodyBudget>,
    /// How long one read or write on a connection may wait, and how long one whole
    /// request - its head, its body and the answer to it - may take; the deadline of each
    /// request is made from both, and it is what sets the wait of every operation.
    io_timeout: Duration,
    request_timeout: Duration,
}

impl ServeContext {
    /// Whether the request may move a protected branch.
    pub(crate) fn admin(&self, authorization: Option<&str>) -> bool {
        self.admin_token
            .as_deref()
            .is_some_and(|token| authorization == Some(&format!("Bearer {token}")))
    }

    /// The branch rule a push served for this identity is judged by.
    ///
    /// The identity is the request's own - the bearer token it carried - and the rule is
    /// the same value a stdio session builds from the process that started it
    /// ([`PushPolicy`]), so the two transports cannot judge the same refs differently.
    pub(crate) fn policy(&self, admin: bool) -> PushPolicy {
        PushPolicy::new(Arc::clone(&self.protected), admin)
    }

    /// Whether the request may be served at all.
    pub(crate) fn permitted(&self, authorization: Option<&str>, admin: bool) -> bool {
        match &self.token {
            Some(token) => authorization == Some(&format!("Bearer {token}")) || admin,
            None => true,
        }
    }
}

pub(crate) fn handle(mut stream: TcpStream, context: &ServeContext) -> Result<()> {
    // The head, the body and the answer to one request are one piece of work, and the
    // time it may take is counted from here: the timeouts on the connection bound one
    // read or write, and a peer that moves one byte inside each window would otherwise
    // hold this thread - and the share of the body budget its request counts, and its
    // share of the connection limit - for as long as it liked, sending or reading.
    let deadline = Deadline::new(context.io_timeout, context.request_timeout);
    // The head comes first, and the token is judged on it: a peer that is not allowed to
    // ask must not make this process hold the body it declared. The body is bounded per
    // kind (see [`Body`]), but reading it is still memory and a thread the request that
    // will be refused asked for.
    let head = match read_request_head(&mut stream, deadline) {
        Ok(head) => head,
        Err(error) => {
            // The request never became one - the connection ended, a declared
            // length was over the limit, the headers were malformed, the peer stopped
            // sending, the request ran out of time - so there is no route to run and the
            // answer can only name the request itself.
            return write_response(
                &mut stream,
                deadline.answer(),
                "400 Bad Request",
                format!("{error:#}").as_bytes(),
            );
        }
    };
    let authorization = head.authorization.as_deref();
    let admin = context.admin(authorization);
    if !context.permitted(authorization, admin) {
        write_response(
            &mut stream,
            deadline.answer(),
            "401 Unauthorized",
            b"unauthorized",
        )?;
        return Ok(());
    }
    // The body is counted against the process's budget as it arrives, so what a request
    // holds is what it actually sent: a server that has to abort on an allocation failure
    // would lose everything it serves, and a count taken from the declared length would
    // let a peer hold a share of the process without sending a byte of it.
    let mut reservation = context.bodies.watch();
    let request = match head.body(&mut stream, deadline, &mut reservation) {
        Ok(request) => request,
        Err(BodyError::Busy) => {
            write_response(
                &mut stream,
                deadline.answer(),
                "503 Service Unavailable",
                format!("more than {MAX_IN_FLIGHT_BODIES} bytes of request body in flight")
                    .as_bytes(),
            )?;
            return Ok(());
        }
        Err(BodyError::Failed(error)) => {
            return write_response(
                &mut stream,
                deadline.answer(),
                "400 Bad Request",
                format!("{error:#}").as_bytes(),
            );
        }
    };
    let response = route(context, &request, admin);
    match response {
        Ok((status, body)) => write_response(&mut stream, deadline.answer(), status, &body),
        Err(error) => write_response(
            &mut stream,
            deadline.answer(),
            "500 Internal Server Error",
            format!("{error:#}").as_bytes(),
        ),
    }
}

/// How long one request has left, and what one read or write of it may wait.
///
/// Every read and write on a connection is bounded by [`ServeContext::io_timeout`],
/// which is per operation: a peer that moves one byte inside each window keeps a thread -
/// and the share of the process's body budget its request has counted, and one of the
/// connection slots - for as long as it likes, without ever exceeding a body limit or the
/// connection limit. The whole of one request is therefore bounded as well, by
/// [`ServeContext::request_timeout`] counted from its first byte, and what is left of
/// that is what caps each read and each write of it: the answer is part of the request's
/// work, not something whose length the peer's reading speed decides.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Deadline {
    /// How long the whole request may take.
    timeout: Duration,
    /// The connection's own per-operation wait, which no read or write may exceed.
    io_timeout: Duration,
    /// When the request runs out of time.
    at: Instant,
}

impl Deadline {
    /// The furthest a deadline is put: a request configured with more time than this is
    /// bounded by the wait on each of its reads or writes, which is a bound all the same,
    /// and the clock cannot be asked for a moment it does not hold.
    const FAR: Duration = Duration::from_secs(365 * 24 * 60 * 60);

    /// The time one request that starts now has.
    pub(crate) fn new(io_timeout: Duration, timeout: Duration) -> Self {
        Self {
            timeout,
            io_timeout,
            at: Instant::now() + timeout.min(Self::FAR),
        }
    }

    /// What is left of the request, or `None` when it has run out.
    fn left(&self) -> Option<Duration> {
        self.at
            .checked_duration_since(Instant::now())
            .filter(|left| !left.is_zero())
    }

    /// Read one chunk, waiting at most what the request has left.
    ///
    /// A request with no time left is refused here rather than read with what is left
    /// of a zero wait: a zero timeout is not "give up now" at the socket, and reading
    /// without one is exactly the unbounded wait this exists to rule out.
    fn read(&self, stream: &mut TcpStream, chunk: &mut [u8]) -> Result<usize> {
        loop {
            let left = self.left().with_context(|| {
                format!(
                    "the request took longer than the {:?} one request may take",
                    self.timeout
                )
            })?;
            stream.set_read_timeout(Some(left.min(self.io_timeout)))?;
            match stream.read(chunk) {
                Ok(count) => return Ok(count),
                // A wait interrupted by a signal is neither the peer's answer nor the
                // deadline: the read did not happen, the request is still readable, and
                // `read_to_end` would have retried it. Foundry runs this server inside
                // its control plane, which takes signals for its children, so not
                // retrying would drop a sound request on an unrelated timer.
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(error) => return Err(error.into()),
            }
        }
    }

    /// Write one chunk of the answer, waiting at most what the answer has left.
    ///
    /// Writing is bounded the way reading is, and for the same reason in the other
    /// direction: a peer that reads a byte inside each window never trips the per-write
    /// timeout, so without this a `GET` of a large record would take as long as the peer
    /// chooses to take over it - holding the thread, the connection slot and the memory
    /// the answer is being written from. A wait that ends the write says so: the one line
    /// the server logs about a request it gave up has to name the answer that was not read,
    /// or the slot it was holding looks like one that leaked.
    fn write(&self, stream: &mut TcpStream, chunk: &[u8]) -> Result<usize> {
        loop {
            let left = self.left().with_context(|| self.unread())?;
            stream.set_write_timeout(Some(left.min(self.io_timeout)))?;
            match stream.write(chunk) {
                Ok(count) => return Ok(count),
                // The same rule as the read side: a signal that interrupts the wait did
                // not write anything and did not use up the answer's time, so the piece
                // is offered again instead of ending the answer half-written - the peer
                // would otherwise see fewer bytes than the head promised.
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(error)
                    if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) =>
                {
                    bail!("{}: {error}", self.unread())
                }
                Err(error) => return Err(error.into()),
            }
        }
    }

    /// What the server says about an answer it gave up: the line the log of a dropped
    /// request carries, and the reason the slot it held came back instead of leaking.
    fn unread(&self) -> String {
        format!(
            "the answer was not read within the {:?} it had",
            self.timeout
        )
    }

    /// The deadline the answer to this request is written under.
    ///
    /// An answer is the last part of the request's work, so what is left of the request
    /// is what the answer has - a peer cannot make it longer than the request it is an
    /// answer to. A request that has used its time up still gets one connection-wide
    /// window instead of nothing, because the answer that says "this request ran out of
    /// time" is the only way a peer learns why it is being dropped; the window is the
    /// connection's own bound, and not the peer's reading speed either.
    fn answer(&self) -> Self {
        let timeout = match self.left() {
            Some(left) => left,
            None => self.io_timeout,
        };
        Self {
            timeout,
            io_timeout: self.io_timeout,
            at: Instant::now() + timeout.min(Self::FAR),
        }
    }
}

/// Why the body of one request could not be read.
///
/// The two answers are the transport's, not the request's: the process having no room is
/// a `503` the peer can retry, while a body that ended early or ran out of time is a
/// `400` about that request.
pub(crate) enum BodyError {
    /// The process is holding as much request body as it may take.
    Busy,
    /// The request itself is broken, or took too long.
    Failed(anyhow::Error),
}

/// One request as far as the end of its header block.
///
/// The head is separated from the body because they are judged separately: what the
/// request asks for and who it says it is come from the head, and the token is checked on
/// it before the body - which the peer sized - is read ([`RequestHead::body`]). The bytes
/// that followed the header block are kept, because they are already the start of the
/// body.
pub(crate) struct RequestHead {
    method: String,
    path: String,
    authorization: Option<String>,
    content_length: usize,
    /// What was read past the end of the header block, which is the start of the body.
    buffer: Vec<u8>,
    /// Where the body starts in `buffer`.
    body_start: usize,
}

impl RequestHead {
    /// Read the body this head declares, and the request it completes.
    ///
    /// The bytes are counted against the process's budget as they arrive: what a request
    /// holds is what it sent. A peer that finds the process full is answered `503` and
    /// can try again, and the bytes it did send are given back when the request is
    /// dropped.
    pub(crate) fn body(
        mut self,
        stream: &mut TcpStream,
        deadline: Deadline,
        reservation: &mut BodyReservation,
    ) -> std::result::Result<Request, BodyError> {
        let body_end = self.body_start + self.content_length;
        let mut chunk = [0u8; 4096];
        while self.buffer.len() < body_end {
            let read = deadline
                .read(stream, &mut chunk)
                .map_err(BodyError::Failed)?;
            if read == 0 {
                // The client declared more than it sent - it was killed, the network
                // went away, a proxy cut the connection. There is no body to route, and
                // the declared length must not be used to index a buffer that short.
                return Err(BodyError::Failed(anyhow::anyhow!(
                    "request body ended after {} of {} bytes",
                    self.buffer.len() - self.body_start,
                    self.content_length
                )));
            }
            if !reservation.count(read) {
                return Err(BodyError::Busy);
            }
            self.buffer.extend_from_slice(&chunk[..read]);
        }
        // The body starts where the head ended, and the head is read once and used
        // once: dropping it in place leaves the body as the buffer, so the request
        // holds one allocation of its own size instead of two. Nothing below this
        // keeps the head, so there is nothing the move would break.
        self.buffer.truncate(body_end);
        self.buffer.drain(..self.body_start);
        Ok(Request {
            method: self.method,
            path: self.path,
            body: RequestBody { bytes: self.buffer },
        })
    }
}

/// Read a request up to the end of its header block.
///
/// Every read here is bounded by the connection's timeout and by what the request has
/// left ([`Deadline`]): `read` returns an error when the peer stops sending, which ends
/// the request with a `400` instead of holding this thread for as long as the peer keeps
/// the socket open.
pub(crate) fn read_request_head(stream: &mut TcpStream, deadline: Deadline) -> Result<RequestHead> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    let (header_end, headers) = loop {
        let read = deadline.read(stream, &mut chunk)?;
        if read == 0 {
            bail!("connection closed");
        }
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(end) = find_header_end(&buffer) {
            break (end, String::from_utf8_lossy(&buffer[..end]).to_string());
        }
        if buffer.len() > MAX_REQUEST_HEADERS {
            bail!("request headers exceed {MAX_REQUEST_HEADERS} bytes");
        }
    };
    let mut lines = headers.lines();
    let first = lines.next().context("missing request line")?;
    let mut first_parts = first.split_whitespace();
    let method = first_parts.next().context("missing method")?.to_owned();
    let path = first_parts.next().context("missing path")?.to_owned();
    let mut content_length = 0usize;
    let mut authorization = None;
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                content_length = value
                    .trim()
                    .parse()
                    .with_context(|| format!("invalid Content-Length {:?}", value.trim()))?;
            } else if name.eq_ignore_ascii_case("authorization") {
                authorization = Some(value.trim().to_owned());
            }
        }
    }
    // The bound is the one this kind of request carries: the method and the path are
    // known here, so a record cannot declare a bundle's worth of bytes, and the answer
    // names which bound it was.
    let limit = Body::of(&method, &path).limit();
    if content_length > limit {
        bail!("request body of {content_length} bytes exceeds {limit}");
    }
    Ok(RequestHead {
        method,
        path,
        authorization,
        content_length,
        buffer,
        body_start: header_end + 4,
    })
}

pub(crate) fn find_header_end(buffer: &[u8]) -> Option<usize> {
    buffer.windows(4).position(|window| window == b"\r\n\r\n")
}

pub(crate) fn route(
    context: &ServeContext,
    request: &Request,
    admin: bool,
) -> Result<(&'static str, Vec<u8>)> {
    let path = request.path.split('?').next().unwrap_or(&request.path);
    let path = path.trim_start_matches('/');
    let (segment, rest) = path.split_once('/').unwrap_or((path, ""));
    // The first segment names the repository directory under the root. It is decoded here,
    // by the same rule the `?name=` of `POST /repos` is read with, so that a name is
    // addressed as the name it is: a space, a `?`, a `#` or a character outside ASCII is
    // `%20`, `%3F`, `%23` or its UTF-8 bytes in a path, and a segment read as it stands
    // would name a repository whose name is that text - or, for a `?`, only the part of it
    // before the query. A segment that is not valid percent-encoding names no repository
    // this server has, and reading it as some other name would open the wrong one.
    let Some(repo) = decode_query_value(segment) else {
        return Ok((
            "400 Bad Request",
            format!("repository name {segment:?} in the request path is not correctly encoded")
                .into_bytes(),
        ));
    };
    let repo = repo.as_str();
    // A name this server would not create is not one it addresses either, and a request
    // that tries is refused before it becomes a path. The refusal is the request's, not
    // this server's: `POST /repos` answers the same name with `400`, and a client reads a
    // `500` as "the server is broken" rather than as "this name is not one a repository
    // can have" - a remote configured with such a name would look like a failing server.
    if let Err(error) = validate_repository_name(repo) {
        return Ok(("400 Bad Request", format!("{error:#}").into_bytes()));
    }
    match (request.method.as_str(), repo, rest) {
        ("GET", "repos", "") => {
            let mut names = Vec::new();
            for entry in fs::read_dir(&context.root)? {
                let entry = entry?;
                if !entry.file_type()?.is_dir() || !entry.path().join(".arche").is_dir() {
                    continue;
                }
                // The answer is one name per line, so a directory name that is not one
                // name - a line break in it is two repositories, a name that is not a path
                // segment is none - is left out instead of breaking the list for every
                // other name in it. Creation refuses such a name; what an older version
                // left behind is what this covers.
                //
                // What the listing offers has to be what a request for it can read. A
                // directory holding an initialisation that never finished is one every
                // request for it answers with the error `Repository::open` gives - the
                // lease says a killed `arche init` or `arche clone` left it - so it is
                // not a repository a client may clone from or push to, and naming it here
                // would offer a repository that cannot be used. The next `arche init`
                // there fills it, and it is listed from then on.
                //
                // The name has to be one a request can spell as well: the first segment
                // of a request path is decoded to UTF-8 (`decode_query_value`), so a
                // directory whose name is not UTF-8 is one no request addresses, and
                // replacing its bytes with U+FFFD (`to_string_lossy`) would list a name
                // that opens nothing - the request for it reaches `Repository::open` with
                // a directory that is not there and answers `500`. Such a name is left
                // out, like a name that is not one path segment.
                let file_name = entry.file_name();
                let Some(name) = file_name.to_str() else {
                    continue;
                };
                let name = name.to_owned();
                if validate_repository_name(&name).is_ok()
                    && !is_unfinished_initialisation(&entry.path())
                {
                    names.push(name);
                }
            }
            names.sort();
            Ok(("200 OK", names.join("\n").into_bytes()))
        }
        ("POST", "repos", "") => {
            let query = request.path.split_once('?').map(|(_, q)| q).unwrap_or("");
            let mut name = None;
            let mut source = None;
            for pair in query.split('&') {
                let Some((key, value)) = pair.split_once('=') else {
                    continue;
                };
                // Both are the client's text, and a source URL holds `://` and
                // often `?` and `&`: the value is decoded here, so the repository
                // is created with what the client meant and not with what a URL
                // escaping layer turned it into.
                let Some(value) = decode_query_value(value) else {
                    return Ok((
                        "400 Bad Request",
                        format!("query parameter {key} is not correctly encoded").into_bytes(),
                    ));
                };
                match key {
                    "name" => name = Some(value),
                    "source" => source = Some(value),
                    _ => {}
                }
            }
            let Some(name) = name else {
                return Ok(("400 Bad Request", b"missing name".to_vec()));
            };
            // The name is a directory under the root and a line of the listing
            // [`Self::route`] answers for `GET /repos`, and it comes from a query
            // parameter: empty or `.` names the serve root itself, `/` or `..` leaves it,
            // and a line break is two repositories in a list that holds one per line. It
            // is refused here, where it would become a path.
            if let Err(error) = validate_repository_name(&name) {
                return Ok(("400 Bad Request", format!("{error:#}").into_bytes()));
            }
            // A name that is already taken - by a repository, by a claim another
            // initialisation is filling right now, or by a `.arche` that is not a directory
            // - is the request's own answer, not this server's failure; [`repos_answer`]
            // says which of the two a failure is by its type, not by its text.
            match Repository::init_with_source(context.root.join(&name), source.as_deref()) {
                Ok(_) => Ok(("201 Created", Vec::new())),
                Err(error) => Ok(repos_answer(&error)),
            }
        }
        (method, _, _) => {
            let repo = Repository::open(context.root.join(repo))?;
            match (method, rest) {
                // The three read paths below are one implementation each, and the
                // same ones the stdio commands run: what a transport adds is the
                // encoding of the answer, never the rule that produced it.
                ("GET", "refs") => Ok(("200 OK", ref_listing(&repo)?.into_bytes())),
                ("GET", "source") => Ok((
                    "200 OK",
                    repo.source_url().unwrap_or_default().as_bytes().to_vec(),
                )),
                ("PUT", "refs") => {
                    // The session is taken out of the registry before anything is
                    // decided about the request, so the area it staged into is
                    // given up whether this request publishes it or refuses it. A
                    // refusal below drops the session with the same effect - and a
                    // name this server did not open is refused here, before any of
                    // the refs are judged: the records it staged are not in an area
                    // this server holds, so there would be nothing to publish.
                    let session = match push_id(&request.path) {
                        Some(name) => match context.sessions.take(&repo, &name) {
                            Ok(session) => Some(session),
                            Err(error) => {
                                return Ok(("400 Bad Request", format!("{error:#}").into_bytes()));
                            }
                        },
                        None => None,
                    };
                    // The same line-by-line judgement the stdio block gets, from the
                    // same code ([`RefUpdates`]): one push, whatever carries its refs.
                    let body = match request.body.as_str() {
                        Ok(body) => body,
                        Err(error) => {
                            return Ok(("400 Bad Request", format!("{error:#}").into_bytes()));
                        }
                    };
                    let mut refs = RefUpdates::default();
                    for line in body.lines() {
                        refs.line(line);
                    }
                    let updates = match refs.finish() {
                        Ok(updates) => updates,
                        Err(error) => {
                            return Ok(("400 Bad Request", format!("{error:#}").into_bytes()));
                        }
                    };
                    // Committing the push - judging the branch rule, publishing what the
                    // session staged and moving the refs - is one implementation, shared
                    // with `POST /push` and with both stdio commands that carry a push.
                    Ok(push_answer(
                        Push::new(session, updates, "HTTP ref push", context.policy(admin))
                            .commit(&repo),
                    ))
                }
                ("POST", "push-session") => {
                    // The records of a push that arrives one at a time wait in a staging
                    // area until the refs request publishes them, and that area belongs to
                    // one upload: two clients that stage into one area publish each other's
                    // records, and one of them loses the records it is still sending. A name
                    // a client picks cannot keep them apart, because nothing tells two
                    // clients that picked the same name from one client sending twice - so
                    // the session is opened here, its area is named and leased by the
                    // server, and this answer carries the name every later request of that
                    // upload is addressed by.
                    // The name is the server's, so nothing this can fail on is the
                    // request's: the answer says which of the two it was
                    // ([`session_answer`]), which is what lets a client tell "busy" from
                    // "this server cannot stage anything right now".
                    match context.sessions.open(&repo) {
                        Ok(name) => Ok(("200 OK", name.into_bytes())),
                        Err(error) => Ok(session_answer(&error)),
                    }
                }
                ("POST", "push") => {
                    let bundle = match decode_bundle(request.body.as_bytes()) {
                        Ok(bundle) => bundle,
                        Err(error) => {
                            return Ok(("400 Bad Request", format!("{error:#}").into_bytes()));
                        }
                    };
                    let updates = match push_updates(&bundle) {
                        Ok(updates) => updates,
                        Err(error) => {
                            return Ok(("400 Bad Request", format!("{error:#}").into_bytes()));
                        }
                    };
                    // The bundle lands in a session of its own, so a bundle that
                    // fails half-way - and leaves the records it wrote behind -
                    // gives its area up instead of leaving it in `incoming/`.
                    // That session is this request's own - it is staged into,
                    // published and given up before the answer goes out - so it
                    // never enters the registry whose size the table bounds
                    // ([`PushSessions`]): a full table is not a state this route
                    // can be refused with, and the answer that says "busy, try
                    // again" belongs to `POST /push-session` alone. What can fail
                    // here is making the area or its lease, which is this server's
                    // failure and is answered `500` by `handle`'s `Err` branch -
                    // the answer `session_answer` gives that same failure.
                    let session = PushSession::open(&repo)?;
                    if let Err(error) = stage_bundle(&session, &bundle) {
                        return Ok(("400 Bad Request", format!("{error:#}").into_bytes()));
                    }
                    Ok(push_answer(
                        Push::new(Some(session), updates, "HTTP push", context.policy(admin))
                            .commit(&repo),
                    ))
                }
                ("GET", "comments") => Ok(("200 OK", repo.export_comments()?)),
                ("PUT", "comments") => Ok((
                    "200 OK",
                    repo.import_comments(request.body.as_bytes(), false)?,
                )),
                ("GET", "files") => {
                    let query = request
                        .path
                        .split_once('?')
                        .map(|(_, query)| query)
                        .unwrap_or("");
                    // Both values are the client's text: a branch name holds `&`,
                    // `=` and `#` as well as `feat/x` does, so it is decoded before
                    // it is compared against the branches this repository holds.
                    let (branch, after) = match listing_query(query) {
                        Ok(query) => query,
                        Err(error) => {
                            return Ok(("400 Bad Request", format!("{error:#}").into_bytes()));
                        }
                    };
                    // `after=` is what a client that pages asks with, and an empty
                    // cursor is the first page: the answer then says whether the
                    // listing goes on. A request without it is a client that reads
                    // one listing, so it is answered with the whole listing - under
                    // the same bound a page has, and refused when it does not fit
                    // one ([`listing_answer`]).
                    let request = match after.as_deref() {
                        Some(after) => ListingRequest::Page {
                            after: (!after.is_empty()).then_some(after),
                        },
                        None => ListingRequest::Whole,
                    };
                    match listing_answer(&repo, branch.as_deref(), request)? {
                        // Over HTTP a page and a whole listing are the same bytes: the
                        // page carries its marker line, and a client that does not page
                        // reads the names it got.
                        ListingAnswer::Page(body) | ListingAnswer::Whole(body) => {
                            Ok(("200 OK", body.into_bytes()))
                        }
                        // A branch the repository does not have is an answer -
                        // there is nothing of it to list - and not the `500` a
                        // failed request gets. The body says which "not found"
                        // this is, so a client can tell it apart from a server
                        // that does not know `?branch=` at all.
                        ListingAnswer::MissingBranch => {
                            Ok(("404 Not Found", BRANCH_NOT_FOUND.as_bytes().to_vec()))
                        }
                        ListingAnswer::InvalidBranch(error) => {
                            Ok(("400 Bad Request", error.into_bytes()))
                        }
                        ListingAnswer::TooLarge => {
                            Ok(("413 Content Too Large", listing_too_large_body()))
                        }
                    }
                }
                (method, relative) if relative.starts_with("files/") => {
                    let relative = relative.trim_start_matches("files/");
                    match method {
                        // A listing names the path a record is stored under, and a
                        // repack moves loose records into a pack and removes them -
                        // which is what happens after every push. `record_bytes`
                        // serves a packed record through that same path; reading
                        // the loose file alone answers 500 for every record the
                        // branch listing just named.
                        "GET" => match record_answer(&repo, relative) {
                            Ok(Some(bytes)) => Ok(("200 OK", bytes)),
                            Ok(None) => Ok(("404 Not Found", Vec::new())),
                            Err(error) => {
                                Ok(("400 Bad Request", format!("{error:#}").into_bytes()))
                            }
                        },
                        "PUT" => {
                            // A record written on its own is made reachable by a
                            // later, separate refs request, so no guard can cover
                            // the window between the two and a collection pass
                            // would delete the record inside it. Records therefore
                            // only arrive in a push session, which publishes them
                            // and moves the refs under one guard.
                            let Some(name) = push_id(&request.path) else {
                                return Ok((
                                    "400 Bad Request",
                                    b"record writes require a push session (?push=)".to_vec(),
                                ));
                            };
                            if !valid_record_path(relative) {
                                return Ok(("400 Bad Request", b"invalid record path".to_vec()));
                            }
                            // The area is the session's, not the client's: the request names a
                            // session the server opened (`POST /<repo>/push-session`) and
                            // answers no other, so two uploads cannot be put in one directory
                            // - which would publish what one of them is still writing. The
                            // record and that answer are one step, so a write cannot land in
                            // an area the upload has already published or given up
                            // ([`PushSessions::stage`]).
                            match context.sessions.stage(
                                &repo,
                                &name,
                                relative,
                                request.body.as_bytes(),
                            ) {
                                Ok(()) => Ok(("200 OK", Vec::new())),
                                Err(error) => Ok(staging_answer(&error)),
                            }
                        }
                        _ => Ok(("405 Method Not Allowed", Vec::new())),
                    }
                }
                _ => Ok(("404 Not Found", Vec::new())),
            }
        }
    }
}

/// The `?push=` session name of a request, decoded.
///
/// It is the name the server answered when it opened the session ([`PushSessions::open`]),
/// carried back by the client, so reading it here is only ever comparing it with the names
/// the registry holds - it is never a path.
pub(crate) fn push_id(path: &str) -> Option<String> {
    let query = path.split_once('?')?.1;
    for pair in query.split('&') {
        if let Some(("push", value)) = pair.split_once('=') {
            return decode_query_value(value);
        }
    }
    None
}

/// The answer to a request that asked for a push session.
///
/// Nothing an open can fail on belongs to the request: the client brings no name and no
/// content - the server names the session and leases the area ([`PushSessions::open`]) - so
/// `400`, which says "your request was wrong", is never the right answer here, and the two
/// failures are told apart by the error and not by its text.
///
/// A full table ([`TooManySessions`]) is a state of this process that ends by itself when an
/// upload is published or goes idle, so it is `503 Service Unavailable` - the same "busy,
/// try again" a peer with no connection slot gets (see [`refuse_connection`]) - and a client
/// that retries a moment later gets its session. Only the registry answers it, so it is only
/// `POST /push-session` that can be answered it: `POST /push` stages a bundle in a session of
/// its own, which is published and given up within that request and never enters the table.
/// Everything else is the server failing to make the area (the staging directory or its lease
/// cannot be written, [`PushSession::open`]), which is `500 Internal Server Error`, and that
/// is the half `POST /push` shares: making the area of its bundle session fails the same way
/// there and reaches `handle`'s `Err` branch.
pub(crate) fn session_answer(error: &anyhow::Error) -> (&'static str, Vec<u8>) {
    let status = if error.downcast_ref::<TooManySessions>().is_some() {
        "503 Service Unavailable"
    } else {
        "500 Internal Server Error"
    };
    (status, format!("{error:#}").into_bytes())
}

/// The answer to a request that asked for a repository to be created.
///
/// `POST /repos` creates a directory under the root, and what it can fail on is two kinds
/// of thing. A name that is already taken is the request's own answer: a repository, a
/// claim another initialisation is filling right now, and a `.arche` that is not a directory
/// are one `AlreadyExists` ([`Repository::init_with_source`]), and `409 Conflict` says
/// exactly that - the client can tell "this name is taken, so the repository I meant is
/// there" from "the server is broken", which is what a `500` says. A creation retried
/// after a lost answer, a preparation step run twice, and two peers creating the same name
/// at once all land on this answer instead of on a `500` that leaves them no way to tell
/// the two apart.
///
/// Everything else is this server's failure and stays `500 Internal Server Error`: the
/// root or the directory cannot be created, the skeleton or the bootstrap commit cannot be
/// written, and the claim cannot be asked about at all. Which of the two it is decided by
/// the error type, not by its text, like [`session_answer`] and [`staging_answer`].
pub(crate) fn repos_answer(error: &anyhow::Error) -> (&'static str, Vec<u8>) {
    let status = if error.downcast_ref::<AlreadyExists>().is_some() {
        "409 Conflict"
    } else {
        "500 Internal Server Error"
    };
    (status, format!("{error:#}").into_bytes())
}

/// The answer to a record a push session did not take.
///
/// The refusals are told apart by the error the session's own answer carries, not by its
/// text: an upload that would take more than one session may stage is `413 Content Too
/// Large`, one whose session has been given up - published, past its deadline, or past what
/// it may stage - is `409 Conflict`, because the client can only start the upload again, and
/// everything else, a name this server never answered included, is the request's own
/// mistake.
fn staging_answer(error: &anyhow::Error) -> (&'static str, Vec<u8>) {
    let status = if error.downcast_ref::<SessionFull>().is_some() {
        "413 Content Too Large"
    } else if error.downcast_ref::<SessionGivenUp>().is_some() {
        "409 Conflict"
    } else {
        "400 Bad Request"
    };
    (status, format!("{error:#}").into_bytes())
}

/// Write one answer, under the time the answer has.
///
/// The answer goes out in pieces and each piece waits at most what the deadline has left
/// ([`Deadline::write`]): a peer that reads a few bytes inside each window cannot make
/// writing the answer take longer than the answer's time, which is what keeps one
/// connection from holding its thread, its slot and the bytes it is answering with for as
/// long as the peer likes. A peer that stops reading mid-answer ends the connection
/// instead of being waited on.
pub(crate) fn write_response(
    stream: &mut TcpStream,
    deadline: Deadline,
    status: &str,
    body: &[u8],
) -> Result<()> {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    write_under(stream, &deadline, head.as_bytes())?;
    write_under(stream, &deadline, body)
}

/// Write `bytes` in full, waiting on the peer under `deadline`.
///
/// `write_all` is not used here because it retries the remainder with whatever timeout
/// the socket happens to carry: the wait has to be the deadline's on every piece, so the
/// time the whole answer may take stays the answer's and not the peer's.
fn write_under(stream: &mut TcpStream, deadline: &Deadline, bytes: &[u8]) -> Result<()> {
    let mut written = 0;
    while written < bytes.len() {
        let count = deadline.write(stream, &bytes[written..])?;
        if count == 0 {
            bail!("the peer stopped reading the answer");
        }
        written += count;
    }
    Ok(())
}
