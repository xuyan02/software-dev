//! The HTTP transport: connections, requests, and the encoding of one answer.
//!
//! What a request means is decided by [`crate::routes`] - one rule for every transport - and
//! what this module adds is HTTP's own: the connection loop, the parsing of a request, the
//! token that says who is asking, and the status line an [`Answer`] becomes.

use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use arche_core::protocol::BRANCH_NOT_FOUND;

use crate::SpawnThread;
use crate::body::{
    AnswerBody, Body, HeldBytes, HeldBytesCount, MAX_IN_FLIGHT_ANSWERS, MAX_IN_FLIGHT_BODIES,
    RequestBody,
};
use crate::options::ServerOptions;
use crate::routes::{Answer, Ask, Repositories, answer};
use crate::session::{PUSH_SESSION_IDLE, PushSessions};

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
    serve_with(options, listener, crate::spawn_thread)
}

/// [`serve_with_listener`] with the way a thread is started named, so the answer to "the
/// process has no thread to spare" can be driven by a test.
///
/// Both threads this loop asks for go through `spawn`: the push-session reaper the registry
/// starts, and one per connection. `thread::spawn` panics when it cannot start one, and a
/// panic here would end the loop - and every repository under the root - at the moment the
/// process was out of threads, which is the moment one connection is the only thing that
/// should fail ([`crate::spawn_thread`]).
fn serve_with<S>(options: &ServerOptions, listener: TcpListener, mut spawn: S) -> Result<()>
where
    S: FnMut(Box<dyn FnOnce() + Send>, &str) -> std::io::Result<()> + 'static,
{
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
    let sessions = Arc::new(PushSessions::with_idle_and_spawn(
        PUSH_SESSION_IDLE,
        &mut spawn,
    ));
    // The connections this server is serving, and the most it may serve at once: the
    // number of threads - and of the buffers they hold - is decided here, not by whoever
    // connects.
    let connections = Arc::new(Connections::new(options.max_connections));
    // The bodies being read right now, charged against one budget for the process: how
    // much of the process a peer can take is this, and not the product of the connection
    // limit and the body limits.
    let context = Arc::new(ServeContext {
        repositories: Repositories::new(
            options.root.clone(),
            sessions,
            options.protected.clone().into(),
        ),
        token: options.token.clone(),
        admin_token: options.admin_token.clone(),
        bodies: Arc::new(HeldBytes::new(MAX_IN_FLIGHT_BODIES)),
        answers: Arc::new(HeldBytes::new(MAX_IN_FLIGHT_ANSWERS)),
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
        //
        // A thread that cannot be started is one refused connection, not the end of the
        // loop: ending it would stop serving every repository under the root because the
        // process had no thread left at the moment this peer connected - the same rule the
        // `accept` failure above keeps.
        serve_connection(
            stream,
            connection,
            Arc::clone(&context),
            Deadline::new(options.io_timeout, options.request_timeout),
            &mut spawn,
        );
    }
}

/// Serve `stream` on a thread of its own, or answer the peer "busy" when no thread can be
/// made.
///
/// The refusal is the transport's own ([`refuse_connection`]) and the slot the connection
/// counted is given back with it: what could not be served was this connection, and a client
/// that is told to try again finds the server ready rather than one connection slot short.
fn serve_connection(
    stream: TcpStream,
    connection: ConnectionGuard,
    context: Arc<ServeContext>,
    deadline: Deadline,
    spawn: &mut SpawnThread,
) {
    // The peer has to be told why, and the stream that travels into the thread is not here
    // after the start failed: this handle is the one the refusal is written with. It is a
    // second descriptor on the same socket, so the answer reaches the peer even though the
    // thread's copy went with the work that was never run.
    let refusal = stream.try_clone();
    let work: Box<dyn FnOnce() + Send> = Box::new(move || {
        // The guard of the connection is this thread: the count goes back down when the
        // thread ends, whether the request succeeded or not.
        let _connection = connection;
        if let Err(error) = handle(stream, &context) {
            eprintln!("{error:#}");
        }
    });
    let Err(error) = spawn(work, "arche-connection") else {
        return;
    };
    eprintln!("arche-server: could not start a thread for a connection: {error}");
    match refusal {
        Ok(refusal) => refuse_connection(refusal, deadline),
        // Nothing to write the refusal with: the connection is dropped and its slot goes
        // back when this returns, which is all this path can still do.
        Err(error) => {
            eprintln!("arche-server: the refused connection could not be answered: {error}")
        }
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
/// The repositories and the tokens are the policy; the room for the bodies being read and for
/// the answers being written is the state the connections share. They are one value because
/// they belong to one server: a second copy of any of them - a second session registry
/// ([`Repositories`] holds the one), a second budget - is a second limit that does not limit
/// what the first one does.
pub(crate) struct ServeContext {
    repositories: Repositories,
    token: Option<String>,
    admin_token: Option<String>,
    bodies: Arc<HeldBytes>,
    /// The room the answers being written hold of the process, which is what a route that
    /// answers with a record - or with a listing of them - reads against
    /// ([`crate::answers`]).
    answers: Arc<HeldBytes>,
    /// How long one read or write on a connection may wait, and how long one whole
    /// request - its head, its body and the answer to it - may take; the deadline of each
    /// request is made from both, and it is what sets the wait of every operation.
    io_timeout: Duration,
    request_timeout: Duration,
}

impl ServeContext {
    /// Whether `presented` is `token`'s bearer credential.
    ///
    /// The comparison runs over every byte of the expected answer whatever the presented
    /// value is, and the value's length is judged as part of it: a value of another length is
    /// refused, and the bytes past the expected ones are not walked (there is nothing of the
    /// expected answer there to compare). `==` on strings returns at the first byte that
    /// differs, so the time a refused request takes says how much of the token the peer has
    /// guessed. This is the one place a token is compared - `admin` and
    /// `permitted` both ask it - so the property holds for both credentials.
    ///
    /// The scheme is compared as the bytes `Bearer ` and no other spelling is accepted:
    /// RFC 7235 makes the scheme case-insensitive, but this server states one credential in
    /// one spelling, and a client that sends `bearer <token>` is refused (a case-insensitive
    /// compare is a second rule to keep right, and the token itself is still compared
    /// byte for byte).
    fn bears(presented: Option<&str>, token: &str) -> bool {
        let Some(presented) = presented else {
            return false;
        };
        let expected = b"Bearer ".len() + token.len();
        // The length difference is part of the answer and is not narrowed to a byte: a
        // value 256 bytes too long differs by 0x100, which `as u8` would keep as no
        // difference at all and let the wrong credential in.
        let mut difference = usize::from(presented.len() != expected);
        let mut presented = presented.bytes();
        for expected_byte in b"Bearer ".iter().copied().chain(token.bytes()) {
            difference |= usize::from(expected_byte ^ presented.next().unwrap_or(0));
        }
        difference == 0
    }

    /// Whether the request may move a protected branch.
    pub(crate) fn admin(&self, authorization: Option<&str>) -> bool {
        self.admin_token
            .as_deref()
            .is_some_and(|token| Self::bears(authorization, token))
    }

    /// What a route answers from: the repositories, the sessions and the branch rule.
    pub(crate) fn repositories(&self) -> &Repositories {
        &self.repositories
    }

    /// Whether the request may be served at all.
    pub(crate) fn permitted(&self, authorization: Option<&str>, admin: bool) -> bool {
        match &self.token {
            Some(token) => admin || Self::bears(authorization, token),
            None => true,
        }
    }
}

/// Serve one connection: one request, and the answer to it.
///
/// The order is the rule, and this is the one place it is kept: the head first, then the
/// identity the head carries - `401` before this process holds a body the peer declared, because
/// a peer that may not ask must not make it allocate - then the body, counted against
/// [`MAX_IN_FLIGHT_BODIES`] as it arrives (`503` when the process has no room for it, `400` when
/// it cannot be framed), then the route, then the answer. A request that never became one - an
/// ended connection, a malformed head, a declared body past its kind's limit, a peer that
/// stopped sending - is `400`; a route's error is this server failing to do what the request
/// asked for, which is `500`; a route's answer is the status [`frame`] gives it (`403`, `404`,
/// `409`, `413`, `503`, …). Head, body and answer share one [`Deadline`], counted from the first
/// byte of the request, so no part of one request outlives the turn it was given.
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
    let response = answer(
        context.repositories(),
        &Ask {
            method: &request.method,
            path: &request.path,
            body: request.body.as_bytes(),
            admin,
            answers: &context.answers,
        },
    );
    match response {
        Ok(answer) => {
            let (status, body) = frame(answer);
            write_response(&mut stream, deadline.answer(), status, body.as_bytes())
        }
        // A route's error is this server failing to do what the request asked for, and the
        // answer to it is the same over both transports: one line saying why.
        Err(error) => write_response(
            &mut stream,
            deadline.answer(),
            "500 Internal Server Error",
            format!("{error:#}").as_bytes(),
        ),
    }
}

/// The status line and body one [`Answer`] is over HTTP.
///
/// The status is HTTP's own encoding of what a route decided (see [`Answer`]): a `Busy`
/// answer is `503` so the client retries, a `Conflict` is `409` so it knows the name is
/// taken or the upload has to start again, and `Missing`, `MissingRepository` and
/// `MissingBranch` are all `404` with different bodies, because only the second is a "not
/// found" about a repository and only the third is one a client acts on by re-reading a
/// listing.
///
/// The body is an [`AnswerBody`] and not a `Vec`: an answer counted against the process's room
/// ([`MAX_IN_FLIGHT_ANSWERS`]) holds that room until it has been written, so the count has to
/// travel with the bytes to the line that writes them and be given back when they are done.
fn frame(answer: Answer) -> (&'static str, AnswerBody) {
    match answer {
        Answer::Body(body) => ("200 OK", body),
        Answer::Made => ("201 Created", AnswerBody::bounded(Vec::new())),
        Answer::Refused(text) => ("400 Bad Request", AnswerBody::bounded(text.into_bytes())),
        Answer::Forbidden(text) => ("403 Forbidden", AnswerBody::bounded(text.into_bytes())),
        Answer::Missing => ("404 Not Found", AnswerBody::bounded(Vec::new())),
        Answer::MissingRepository(text) => {
            ("404 Not Found", AnswerBody::bounded(text.into_bytes()))
        }
        Answer::MissingBranch => (
            "404 Not Found",
            AnswerBody::bounded(BRANCH_NOT_FOUND.as_bytes().to_vec()),
        ),
        Answer::NotAllowed => ("405 Method Not Allowed", AnswerBody::bounded(Vec::new())),
        Answer::Conflict(text) => ("409 Conflict", AnswerBody::bounded(text.into_bytes())),
        Answer::TooLarge(text) => (
            "413 Content Too Large",
            AnswerBody::bounded(text.into_bytes()),
        ),
        Answer::Busy(text) => (
            "503 Service Unavailable",
            AnswerBody::bounded(text.into_bytes()),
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
        reservation: &mut HeldBytesCount,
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
    let mut content_length: Option<usize> = None;
    let mut authorization: Option<String> = None;
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                let declared: usize = value
                    .trim()
                    .parse()
                    .with_context(|| format!("invalid Content-Length {:?}", value.trim()))?;
                // Two `Content-Length` fields are two answers to "how long is the body", and
                // everything the session reads after this head is framed by the one this
                // reads. A second value that disagrees with the first makes that boundary
                // ambiguous between this server and whatever sits in front of it - the shape
                // a request is smuggled in - so it is refused like the other bodies this
                // server cannot frame.
                if content_length.is_some_and(|earlier| earlier != declared) {
                    bail!("conflicting Content-Length fields");
                }
                content_length = Some(declared);
            } else if name.eq_ignore_ascii_case("authorization") {
                let presented = value.trim().to_owned();
                // Likewise for identity: which credential a request carries must not be
                // decided by the order of the headers.
                if authorization
                    .as_deref()
                    .is_some_and(|earlier| earlier != presented)
                {
                    bail!("conflicting Authorization fields");
                }
                authorization = Some(presented);
            } else if name.eq_ignore_ascii_case("transfer-encoding") {
                // This server reads a body by its `Content-Length` and implements no other
                // framing. Ignoring the header would make the request one with an empty body
                // and the route would run and answer 200 - a chunked `PUT refs` would report
                // a successful push whose refs were never read. A request body this server
                // cannot frame is the request's own answer, not an empty body.
                bail!(
                    "unsupported Transfer-Encoding {:?}: request bodies are read by their \
                     Content-Length",
                    value.trim()
                );
            }
        }
    }
    // A request that carries no `Content-Length` has no body to read.
    let content_length = content_length.unwrap_or(0);
    // The bound is the one this kind of request carries: the method and the path are
    // known here, so a record cannot declare a bundle's worth of bytes, and the answer
    // names which bound it was.
    let limit = Body::of(&method, &path).limit();
    if content_length > limit {
        bail!("request body of {content_length} bytes exceeds {limit}");
    }
    // Bytes after the header block without a `Content-Length` to account for them are a body
    // this server cannot frame either: reading it as "no body" runs the route on an empty one
    // (a `PUT refs` with a body nobody read answers 200).
    if content_length == 0 && buffer.len() > header_end + 4 && method != "GET" {
        bail!("a request body needs a Content-Length");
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

/// Where the header block of a request ends.
///
/// The end is the first `\r\n\r\n` and nothing else: a bare `\n\n` is a line a client sent
/// and not the end of the head, so a request framed that way is read on (and bounded by
/// [`MAX_REQUEST_HEADERS`]) instead of being routed on a truncated head.
pub(crate) fn find_header_end(buffer: &[u8]) -> Option<usize> {
    buffer.windows(4).position(|window| window == b"\r\n\r\n")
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

/// The tests of the rule this module states: they run the module through the same
/// entry points its callers use, so a change to this rule fails here and nowhere else.
#[cfg(test)]
mod tests {
    use crate::http::{Deadline, ServeContext, serve_with, write_response};
    use crate::options::ServerOptions;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::thread;
    use std::time::{Duration, Instant};
    use tempfile::TempDir;

    /// An answer is bounded by the time of the request it answers, like the request itself:
    /// a peer that reads a byte inside every write window never trips the per-write timeout,
    /// so without that bound a `GET` of one large record would take as long as the peer chose
    /// to take over it - one thread, one connection slot and the bytes the answer is being
    /// written out of, for as long as it liked. What ends such an answer is its own deadline,
    /// and the line the server logs names the answer nobody read instead of leaving the slot
    /// looking like one that leaked.
    #[test]
    fn an_answer_is_given_up_when_the_peer_does_not_read_it() {
        // Larger than the socket buffers, so writing it has to wait on the peer past them.
        const BODY: usize = 32 * 1024 * 1024;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        // One write may wait far longer than the answer may take, so what ends the answer is
        // its deadline and not a stalled write.
        let deadline = Deadline::new(Duration::from_secs(60), Duration::from_millis(300));
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            write_response(&mut stream, deadline, "200 OK", &vec![0u8; BODY])
        });

        // The peer connects and reads nothing at all.
        let peer = TcpStream::connect(address).unwrap();
        let started = Instant::now();
        let written = server.join().unwrap();
        let waited = started.elapsed();

        let error = format!("{:#}", written.unwrap_err());
        assert!(
            error.contains("the answer was not read within"),
            "the answer was given up without saying why: {error}"
        );
        assert!(
            waited < Duration::from_secs(10),
            "the answer waited {waited:?} on a peer that read none of it"
        );
        drop(peer);
    }

    /// A bearer credential is the expected value and nothing else: `bears` compares every
    /// byte of what it expects, so a value that carries those bytes *and more* is not the
    /// credential. The length is part of that judgement, and it is not narrowed to a byte:
    /// a value 256 bytes too long is 0x100 bytes off, which a `u8` would read as no
    /// difference at all - the extra bytes would never be looked at, and the wrong
    /// credential would be let in.
    #[test]
    fn a_bearer_credential_is_the_expected_value_and_nothing_else() {
        const TOKEN: &str = "secret";
        const CREDENTIAL: &str = "Bearer secret";

        assert!(
            ServeContext::bears(Some(CREDENTIAL), TOKEN),
            "the credential the server has was refused"
        );

        // The same bytes, plus a whole number of 256-byte runs: the length difference is
        // what a real difference is, so none of these is the credential.
        for extra in [1, 255, 256, 512] {
            let overlong = format!("{CREDENTIAL}{}", "a".repeat(extra));
            assert!(
                !ServeContext::bears(Some(&overlong), TOKEN),
                "a value {extra} bytes longer than the credential was accepted: {overlong:?}"
            );
        }

        // A prefix of the credential, the credential with one byte more, and a value that
        // differs inside it are all refused as well.
        for presented in [
            "Bearer secre",
            "Bearer secrets",
            "Bearer other",
            "bearer secret",
        ] {
            assert!(
                !ServeContext::bears(Some(presented), TOKEN),
                "a value that is not the credential was accepted: {presented:?}"
            );
        }
        assert!(
            !ServeContext::bears(None, TOKEN),
            "a request with no credential was accepted"
        );
    }

    /// One connection the process has no thread for is one refused connection, not the end
    /// of the server. `thread::spawn` panics when it cannot start a thread, and that panic
    /// happened on the accept loop's own thread - so a peer that connected at the moment the
    /// process was out of threads stopped every repository under the root, exactly when one
    /// connection was the only thing that should have failed. The reaper's thread is asked
    /// for before the loop runs, so it fails first here: a timer that cannot start must not
    /// stop the server either.
    #[test]
    fn a_connection_the_process_cannot_thread_is_refused_and_the_loop_serves_the_next() {
        let root = TempDir::new().unwrap();
        // One connection slot: the refusal has to give its slot back, or the next peer would
        // be refused for a limit this one filled.
        let options = ServerOptions::new(root.path())
            .protected(Vec::new())
            .max_connections(1);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let mut asked = 0;
        thread::spawn(move || {
            let _ = serve_with(&options, listener, move |work, name| {
                // The reaper, then the first connection: a process with no thread to spare.
                asked += 1;
                if asked <= 2 {
                    Err(std::io::Error::other("no thread could be started"))
                } else {
                    crate::spawn_thread(work, name)
                }
            });
        });

        // The peer whose thread could not be made is told the server is busy, and the answer
        // is the transport's own: it never became a request.
        let (status, body) = answer_of(TcpStream::connect(address).unwrap());
        assert!(
            status.starts_with("HTTP/1.1 503"),
            "a connection the process could not thread was not refused: {status:?}"
        );
        assert!(
            body.contains("too many connections"),
            "the refusal does not say the server is busy: {body:?}"
        );

        // The loop is still accepting, and the refused connection's slot is back: the next
        // peer is served.
        let mut served = TcpStream::connect(address).unwrap();
        served
            .write_all(b"GET /repos HTTP/1.1\r\nHost: test\r\n\r\n")
            .unwrap();
        let (status, _) = answer_of(served);
        assert!(
            status.starts_with("HTTP/1.1 200"),
            "one connection the process could not thread stopped the server: {status:?}"
        );
    }

    /// The status line and the body of one answer, read to the end: the server answers a
    /// connection with `Connection: close`, so the end of the stream is the end of the answer.
    fn answer_of(mut stream: TcpStream) -> (String, String) {
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut answer = Vec::new();
        stream.read_to_end(&mut answer).unwrap();
        let text = String::from_utf8_lossy(&answer).into_owned();
        let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
        let status = head.lines().next().unwrap_or_default().to_owned();
        (status, body.to_owned())
    }
}
