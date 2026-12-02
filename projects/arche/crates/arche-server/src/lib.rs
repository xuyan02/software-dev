//! Arche HTTP and stdio server.
//!
//! The server is a library so Foundry can host it in-process. The `arche`
//! binary exposes the same code as `arche serve`.
//!
//! - HTTP: every repository under `root` is reachable at `/<repo>/...`.
//! - Stdio: one repository, used by the SSH transport.

use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use arche_core::pack::{PackKind, PackRecord, decode_bundle};
use arche_core::protocol::{
    BRANCH_NOT_FOUND, LISTING_PAGE_BYTES, decode_query_value, listing_page, valid_record_path,
    validate_branch_name,
};
use arche_core::repo::PUSH_SESSION_PREFIX;
use arche_core::util::FileLock;
use arche_core::{CommitHash, Repository};

/// One ref update of a push, as `REFSET` and `PUT refs` carry it.
type RefUpdate = (String, Option<CommitHash>, CommitHash, bool);

/// Parse one ref line of a push: `branch<TAB>expected<TAB>new[<TAB>force]`.
///
/// The branch becomes `refs/heads/{branch}` under `.arche`, and both the line and
/// the bundle commands it stands next to come from the client. `Path::join` keeps
/// `..`, so a name holding one is refused here, where the line is parsed, rather
/// than when it has already become a path out of the refs tree.
fn ref_update(fields: &[&str]) -> Result<RefUpdate> {
    let branch = fields[0];
    validate_branch_name(branch).with_context(|| format!("invalid branch name {branch}"))?;
    let expected = CommitHash::from_hex(fields[1])?;
    let new = CommitHash::from_hex(fields[2])?;
    let force = fields.get(3).is_some_and(|value| *value == "1");
    Ok((
        format!("refs/heads/{branch}"),
        (!expected.is_zero()).then_some(expected),
        new,
        force,
    ))
}

/// One push session: the staging area a client uploads records into before it
/// sends the refs that make them reachable.
///
/// The area is named here, never after the name the client used, and it is leased
/// for as long as the session lives. Both follow from what the area is: it is the
/// place where the records of one upload wait, so two uploads that happen to use
/// the same client-side name must not read or publish each other's files, and
/// [`Repository::sweep_incoming`] has to be able to tell an area whose owner is
/// gone from one that is still being written.
struct PushSession {
    repo: Repository,
    /// Name of the staging area under `.arche/incoming`.
    area: String,
    /// Held while the session exists; the kernel drops it with the process, which
    /// is what makes the area of a killed server collectable.
    _lease: FileLock,
    /// When the client last addressed the session.
    touched: Instant,
}

impl PushSession {
    /// Open a session with a staging area of its own.
    fn open(repo: &Repository) -> Result<Self> {
        // The area is named and checked free here, not by the caller: the registry
        // below opens sessions while holding its own lock, so a name that another
        // session already holds must be another name rather than a wait on that
        // session's lease.
        let (area, lease) = repo.lease_incoming_session(PUSH_SESSION_PREFIX)?;
        Ok(Self {
            repo: repo.clone(),
            area,
            _lease: lease,
            touched: Instant::now(),
        })
    }

    /// Put one record into the area this session publishes.
    fn stage(&self, relative: &str, bytes: &[u8]) -> Result<()> {
        self.repo.stage_incoming(&self.area, relative, bytes)
    }
}

impl Drop for PushSession {
    fn drop(&mut self) {
        // The session gives its area up itself, lease included. A session the
        // process did not get to drop - a killed server - leaves the area and the
        // lease behind, and that pair is what `sweep_incoming` collects.
        let _ = self.repo.discard_incoming(&self.area);
    }
}

/// How many push sessions one server process keeps open at the same time.
const MAX_PUSH_SESSIONS: usize = 256;

/// How long a push session may stay idle before the server gives it up.
///
/// A client that stops sending without ever publishing leaves its records in the
/// area it opened; without an upper bound one inactive client at a time could hold
/// a copy of them for the life of the process. The session is dropped when it has
/// not been addressed for this long, and the area goes with it, so the sweep sees
/// the same garbage it collects after a kill.
const PUSH_SESSION_IDLE: Duration = Duration::from_secs(600);

/// How often a server looks for sessions past [`PUSH_SESSION_IDLE`].
///
/// The timeout is a promise about time, so it cannot be kept by the next request:
/// a client that stops sending never makes one, and a server that hosts a
/// repository nobody pushes to would keep the abandoned area - and the lease that
/// makes `sweep_incoming` skip it - until it restarts. The registry therefore
/// reaps on a timer of its own, and every request also expires on the way through
/// so a session is never served after its deadline.
const PUSH_SESSION_REAP_INTERVAL: Duration = Duration::from_secs(60);

/// Longest name a client may give a push session.
const MAX_SESSION_NAME: usize = 200;

/// The push sessions of one server process, by the name the client addresses one
/// with.
///
/// An HTTP push spans requests, so the lease that keeps a sweep off an area has to
/// outlive the request that opened it: the session lives here until the refs
/// request publishes it, a later upload with the same name replaces it, or it has
/// been idle for [`PUSH_SESSION_IDLE`]. The last of those is kept by this type on
/// its own: the map is shared with a reaper thread, so an area a client abandoned
/// is given up after its deadline whether or not another request ever arrives.
struct PushSessions {
    sessions: SharedSessions,
    /// How long a session may go unaddressed.
    ///
    /// A field only so a test can observe the reaping; every server holds
    /// [`PUSH_SESSION_IDLE`].
    idle: Duration,
}

/// The session map, shared with the reaper thread that opens it up.
type SharedSessions = Arc<Mutex<HashMap<SessionKey, PushSession>>>;

/// The map itself, with a poisoned lock treated as a usable one.
///
/// The map holds no invariant a panic would leave broken, and a session is only a
/// staging area plus a lease: a request thread that panicked must not take every
/// later push with it.
fn sessions_guard(
    sessions: &Mutex<HashMap<SessionKey, PushSession>>,
) -> MutexGuard<'_, HashMap<SessionKey, PushSession>> {
    sessions.lock().unwrap_or_else(|error| error.into_inner())
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct SessionKey {
    /// The repository of the root the session stages for.
    repo: PathBuf,
    /// The name the client chose for its upload; only a key, never a path.
    name: String,
}

impl SessionKey {
    fn new(repo: &Repository, name: &str) -> Result<Self> {
        if name.is_empty() || name.len() > MAX_SESSION_NAME || name.chars().any(char::is_control) {
            bail!("invalid push session name {name:?}");
        }
        Ok(Self {
            repo: repo.dir().to_path_buf(),
            name: name.to_owned(),
        })
    }
}

impl Default for PushSessions {
    fn default() -> Self {
        Self::with_idle(PUSH_SESSION_IDLE)
    }
}

impl PushSessions {
    /// A registry that gives a session up once it has been idle for `idle`.
    fn with_idle(idle: Duration) -> Self {
        let sessions: SharedSessions = Arc::new(Mutex::new(HashMap::new()));
        Self::spawn_reaper(Arc::downgrade(&sessions), idle);
        Self { sessions, idle }
    }

    /// Give up idle sessions on a timer, not on the next request.
    ///
    /// The reaper holds a [`Weak`] reference and ends with the registry: a server
    /// that is dropped - or a test that made one - leaves nothing running.
    fn spawn_reaper(sessions: Weak<Mutex<HashMap<SessionKey, PushSession>>>, idle: Duration) {
        let interval = (idle / 10).clamp(Duration::from_millis(1), PUSH_SESSION_REAP_INTERVAL);
        thread::spawn(move || {
            loop {
                thread::sleep(interval);
                // Upgrading lasts for one pass: once every owner is gone the map
                // is dropped and this returns `None` on the next turn.
                let Some(sessions) = sessions.upgrade() else {
                    return;
                };
                let mut sessions = sessions_guard(&sessions);
                Self::expire(&mut sessions, idle);
            }
        });
    }

    /// The area of the session `name` stages into, opened when this is its first
    /// request.
    fn area(&self, repo: &Repository, name: &str) -> Result<String> {
        let key = SessionKey::new(repo, name)?;
        let mut sessions = self.lock();
        Self::expire(&mut sessions, self.idle);
        if let Some(session) = sessions.get_mut(&key) {
            session.touched = Instant::now();
            return Ok(session.area.clone());
        }
        if sessions.len() >= MAX_PUSH_SESSIONS {
            bail!("too many push sessions");
        }
        let session = PushSession::open(repo)?;
        let area = session.area.clone();
        sessions.insert(key, session);
        Ok(area)
    }

    /// Take the session `name` out, so the caller can publish what it staged.
    ///
    /// Dropping the session is what gives the area up: a publish has already moved
    /// every record, and a caller that fails before publishing leaves the records
    /// for the sweep instead of making them reachable. Sessions past their deadline
    /// are given up here too, so a request that only carries the refs of an
    /// abandoned upload still collects it instead of publishing it.
    fn take(&self, repo: &Repository, name: &str) -> Result<Option<PushSession>> {
        let key = SessionKey::new(repo, name)?;
        let mut sessions = self.lock();
        Self::expire(&mut sessions, self.idle);
        Ok(sessions.remove(&key))
    }

    fn expire(sessions: &mut HashMap<SessionKey, PushSession>, idle: Duration) {
        sessions.retain(|_, session| session.touched.elapsed() < idle);
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<SessionKey, PushSession>> {
        sessions_guard(&self.sessions)
    }
}

fn write_error(output: &mut dyn Write, error: &anyhow::Error) -> Result<()> {
    let message = format!("{error:#}").replace(['\r', '\n'], " ");
    writeln!(output, "ERR {message}")?;
    output.flush()?;
    Ok(())
}

fn repack_quiet(repo: &Repository, context: &str) {
    if let Err(error) = repo.repack() {
        eprintln!("arche-server: repack after {context} failed: {error:#}");
    }
}

#[derive(Debug, Clone)]
pub struct ServerOptions {
    /// Directory containing Arche repositories.
    pub root: PathBuf,
    /// HTTP listen address.
    pub listen: String,
    /// Optional bearer token for every HTTP request.
    pub token: Option<String>,
    /// Token allowed to move protected branches.
    pub admin_token: Option<String>,
    /// Branch names that only the admin token may update.
    pub protected: Vec<String>,
    /// How many connections the server serves at the same time
    /// ([`MAX_CONNECTIONS`]); a connection offered over this is answered with `503`
    /// and closed.
    pub max_connections: usize,
    /// How long one read or write on a connection may wait before the server gives the
    /// connection up ([`CONNECTION_TIMEOUT`]).
    pub io_timeout: Duration,
}

impl ServerOptions {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            listen: "127.0.0.1:7700".to_string(),
            token: None,
            admin_token: None,
            protected: vec!["main".to_owned()],
            max_connections: MAX_CONNECTIONS,
            io_timeout: CONNECTION_TIMEOUT,
        }
    }

    pub fn listen(mut self, listen: impl Into<String>) -> Self {
        self.listen = listen.into();
        self
    }

    pub fn token(mut self, token: Option<String>) -> Self {
        self.token = token;
        self
    }

    pub fn admin_token(mut self, token: Option<String>) -> Self {
        self.admin_token = token;
        self
    }

    pub fn protected(mut self, branches: Vec<String>) -> Self {
        self.protected = branches;
        self
    }

    /// Set how many connections the server serves at the same time.
    pub fn max_connections(mut self, max: usize) -> Self {
        self.max_connections = max;
        self
    }

    /// Set how long one read or write on a connection may wait.
    pub fn io_timeout(mut self, timeout: Duration) -> Self {
        self.io_timeout = timeout;
        self
    }
}

#[derive(Debug)]
struct Request {
    method: String,
    path: String,
    body: Vec<u8>,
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
    eprintln!("arche listening on {}", listener.local_addr()?);
    // One registry for the whole root: a push session spans requests, and the
    // threads below are only the concurrency of the transport.
    let sessions = Arc::new(PushSessions::default());
    // The connections this server is serving, and the most it may serve at once: the
    // number of threads - and of the buffers they hold - is decided here, not by whoever
    // connects.
    let connections = Arc::new(Connections::new(options.max_connections));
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
            refuse_connection(stream);
            continue;
        };
        // The timeout is per read and per write, not per request: a slow transfer that
        // keeps moving is not cut, and a peer that stops moving gives its thread back.
        if let Err(error) = stream
            .set_read_timeout(Some(options.io_timeout))
            .and_then(|()| stream.set_write_timeout(Some(options.io_timeout)))
        {
            eprintln!("arche-server: cannot set connection timeouts: {error}");
            continue;
        }
        let root = options.root.clone();
        let token = options.token.clone();
        let admin_token = options.admin_token.clone();
        let protected = options.protected.clone();
        let sessions = Arc::clone(&sessions);
        thread::spawn(move || {
            // The guard of the connection is this thread: the count goes back down when
            // the thread ends, whether the request succeeded or not.
            let _connection = connection;
            if let Err(error) = handle(
                stream,
                &root,
                token.as_deref(),
                admin_token.as_deref(),
                &protected,
                &sessions,
            ) {
                eprintln!("{error:#}");
            }
        });
    }
}

/// How many connections one server serves at the same time.
///
/// Every connection is a thread that may wait on the other end, and the number of them is
/// the concurrency - and the memory - handed to whoever connects: without a bound, a peer
/// that opens connections and sends nothing (or half a header) holds one thread and one
/// buffer per connection until it closes them, and a few thousand of those reach the fd
/// limit, after which no request at all is accepted. `MAX_PUSH_SESSIONS` bounds what one
/// client can leave behind in a staging area; this bounds what it can hold of the process
/// itself. The default is what `arche serve` gives one root; an embedder sets its own
/// ([`ServerOptions::max_connections`]).
const MAX_CONNECTIONS: usize = 128;

/// How long one read or write on a connection may wait, by default.
///
/// `MAX_REQUEST_HEADERS` and `MAX_REQUEST_BODY` bound how much a connection may send, not
/// how long it may take: a peer that sends one byte a minute holds a thread and a buffer
/// for ever without exceeding either. The timeout is per operation, so a slow but moving
/// transfer is not cut; a peer that stops moving gives its thread back. The body of a push
/// arrives in one request, so what one read waits for is one chunk of it.
const CONNECTION_TIMEOUT: Duration = Duration::from_secs(60);

/// How long the accept loop waits before trying again after an error.
///
/// A listener whose `accept` fails every time - the fd limit exhausted, and then reached
/// again as soon as a connection closes - would turn the loop into a busy one; the pause
/// makes such a state a slow retry instead.
const ACCEPT_BACKOFF: Duration = Duration::from_secs(1);

/// The connections one server is serving, and the most it may serve at once.
struct Connections {
    live: AtomicUsize,
    max: usize,
}

impl Connections {
    fn new(max: usize) -> Self {
        Self {
            live: AtomicUsize::new(0),
            max,
        }
    }

    /// Count one connection, or answer `None` when the server is already at its limit.
    ///
    /// A limit of zero is read as "serve nothing" rather than as "no limit": a bound that
    /// does not bound is the state this exists to rule out. The count may pass the limit
    /// for an instant - two threads counting at once - and is put back before the
    /// connection is refused.
    fn enter(self: &Arc<Self>) -> Option<ConnectionGuard> {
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
struct ConnectionGuard {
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
/// connection that was dropped for another reason.
fn refuse_connection(mut stream: TcpStream) {
    let _ = write_response(
        &mut stream,
        "503 Service Unavailable",
        b"too many connections",
    );
    let _ = stream.shutdown(Shutdown::Both);
}

/// Serve one repository over stdin/stdout. Blocks until EOF.
pub fn serve_stdio(root: impl AsRef<Path>) -> Result<()> {
    run_stdio(root.as_ref())
}

fn handle(
    mut stream: TcpStream,
    root: &Path,
    token: Option<&str>,
    admin_token: Option<&str>,
    protected: &[String],
    sessions: &PushSessions,
) -> Result<()> {
    // The head comes first, and the token is judged on it: a peer that is not allowed to
    // ask must not make this process hold the body it declared. The body is bounded
    // (`MAX_REQUEST_BODY`), but reading it is still memory and a thread the request that
    // will be refused asked for - and a slow one holds both for as long as it likes.
    let head = match read_request_head(&mut stream) {
        Ok(head) => head,
        Err(error) => {
            // The request never became one - the connection ended, a declared
            // length was over the limit, the headers were malformed, the peer stopped
            // sending - so there is no route to run and the answer can only name the
            // request itself.
            return write_response(
                &mut stream,
                "400 Bad Request",
                format!("{error:#}").as_bytes(),
            );
        }
    };
    let authorization = head.authorization.as_deref();
    let admin = admin_token.is_some_and(|token| authorization == Some(&format!("Bearer {token}")));
    if let Some(token) = token
        && authorization != Some(&format!("Bearer {token}"))
        && !admin
    {
        write_response(&mut stream, "401 Unauthorized", b"unauthorized")?;
        return Ok(());
    }
    let request = match head.body(&mut stream) {
        Ok(request) => request,
        Err(error) => {
            return write_response(
                &mut stream,
                "400 Bad Request",
                format!("{error:#}").as_bytes(),
            );
        }
    };
    let response = route(root, &request, admin, protected, sessions);
    match response {
        Ok((status, body)) => write_response(&mut stream, status, &body),
        Err(error) => write_response(
            &mut stream,
            "500 Internal Server Error",
            format!("{error:#}").as_bytes(),
        ),
    }
}

/// Most a request's header block may occupy.
///
/// The end of the headers is only known once it has been read, so the block
/// itself needs a bound: the process serves every repository under the root.
const MAX_REQUEST_HEADERS: usize = 64 * 1024;

/// Most a request body may declare as its `Content-Length`.
///
/// A body is read into memory before it is routed, and its length is the client's
/// statement: without this cap one request could ask the server - and Foundry,
/// which embeds it - to hold as much as it likes.
const MAX_REQUEST_BODY: usize = 128 * 1024 * 1024;

/// One request as far as the end of its header block.
///
/// The head is separated from the body because they are judged separately: what the
/// request asks for and who it says it is come from the head, and the token is checked on
/// it before the body - which the peer sized - is read ([`RequestHead::body`]). The bytes
/// that followed the header block are kept, because they are already the start of the
/// body.
struct RequestHead {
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
    fn body(mut self, stream: &mut TcpStream) -> Result<Request> {
        let body_end = self.body_start + self.content_length;
        let mut chunk = [0u8; 4096];
        while self.buffer.len() < body_end {
            let read = stream.read(&mut chunk)?;
            if read == 0 {
                // The client declared more than it sent - it was killed, the network
                // went away, a proxy cut the connection. There is no body to route, and
                // the declared length must not be used to index a buffer that short.
                bail!(
                    "request body ended after {} of {} bytes",
                    self.buffer.len() - self.body_start,
                    self.content_length
                );
            }
            self.buffer.extend_from_slice(&chunk[..read]);
        }
        let body = self.buffer[self.body_start..body_end].to_vec();
        Ok(Request {
            method: self.method,
            path: self.path,
            body,
        })
    }
}

/// Read a request up to the end of its header block.
///
/// Every read here is bounded by the connection's timeout: `read` returns an error when
/// the peer stops sending, which ends the request with a `400` instead of holding this
/// thread for as long as the peer keeps the socket open.
fn read_request_head(stream: &mut TcpStream) -> Result<RequestHead> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    let (header_end, headers) = loop {
        let read = stream.read(&mut chunk)?;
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
    if content_length > MAX_REQUEST_BODY {
        bail!("request body of {content_length} bytes exceeds {MAX_REQUEST_BODY}");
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

fn find_header_end(buffer: &[u8]) -> Option<usize> {
    buffer.windows(4).position(|window| window == b"\r\n\r\n")
}

fn route(
    root: &Path,
    request: &Request,
    admin: bool,
    protected: &[String],
    sessions: &PushSessions,
) -> Result<(&'static str, Vec<u8>)> {
    let path = request.path.split('?').next().unwrap_or(&request.path);
    let path = path.trim_start_matches('/');
    let (repo, rest) = path.split_once('/').unwrap_or((path, ""));
    if repo.is_empty() || repo.contains("..") {
        bail!("invalid repository");
    }
    match (request.method.as_str(), repo, rest) {
        ("GET", "repos", "") => {
            let mut names = Vec::new();
            for entry in fs::read_dir(root)? {
                let entry = entry?;
                if entry.file_type()?.is_dir() && entry.path().join(".arche").is_dir() {
                    names.push(entry.file_name().to_string_lossy().to_string());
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
                let value = decode_query_value(value)
                    .with_context(|| format!("query parameter {key} is not correctly encoded"))?;
                match key {
                    "name" => name = Some(value),
                    "source" => source = Some(value),
                    _ => {}
                }
            }
            let name = name.context("missing name")?;
            if name.contains('/') || name.contains("..") {
                bail!("invalid repository name");
            }
            Repository::init_with_source(root.join(&name), source.as_deref())?;
            Ok(("201 Created", Vec::new()))
        }
        (method, _, _) => {
            let repo_path = root.join(repo);
            let repo = Repository::open(&repo_path)?;
            match (method, rest) {
                ("GET", "refs") => {
                    // One read per ref, and a branch another client deletes while
                    // the listing is made is a branch this listing does not have:
                    // see `Repository::branch_refs`.
                    let mut body = String::new();
                    for (branch, hash) in repo.branch_refs()? {
                        body.push_str(&format!("{branch}\t{}\n", hash.to_hex()));
                    }
                    Ok(("200 OK", body.into_bytes()))
                }
                ("GET", "source") => Ok((
                    "200 OK",
                    repo.source_url().unwrap_or_default().as_bytes().to_vec(),
                )),
                ("PUT", "refs") => {
                    // The session is taken out of the registry before anything is
                    // decided about the request, so the area it staged into is
                    // given up whether this request publishes it or refuses it.
                    let session = match push_id(&request.path) {
                        Some(name) => match sessions.take(&repo, &name) {
                            Ok(session) => session,
                            Err(error) => {
                                return Ok(("400 Bad Request", format!("{error:#}").into_bytes()));
                            }
                        },
                        None => None,
                    };
                    let mut updates = Vec::new();
                    for line in String::from_utf8(request.body.clone())?.lines() {
                        let fields = line.split('\t').collect::<Vec<_>>();
                        if fields.len() < 3 {
                            continue;
                        }
                        let update = match ref_update(&fields) {
                            Ok(update) => update,
                            Err(error) => {
                                return Ok(("400 Bad Request", format!("{error:#}").into_bytes()));
                            }
                        };
                        if !admin && protected.iter().any(|name| name == fields[0]) {
                            return Ok((
                                "403 Forbidden",
                                b"protected branch requires admin token".to_vec(),
                            ));
                        }
                        updates.push(update);
                    }
                    // The records a push published become reachable only when the
                    // refs move, so the two steps are one critical section: see
                    // `Repository::write_guard`. A record the bundle is not allowed
                    // to store answer the request the same way a refused ref update
                    // does: the push as a whole did not happen.
                    let result = {
                        let _records = repo.write_guard()?;
                        let published = match &session {
                            Some(session) => repo.publish_incoming(&session.area).map(|_| ()),
                            None => Ok(()),
                        };
                        published.and_then(|()| repo.update_refs_transaction(&updates))
                    };
                    drop(session);
                    if let Err(error) = result {
                        return Ok(("409 Conflict", format!("{error:#}").into_bytes()));
                    }
                    repack_quiet(&repo, "HTTP push");
                    Ok(("200 OK", Vec::new()))
                }
                ("POST", "push") => {
                    let bundle = decode_bundle(&request.body)?;
                    let mut updates = Vec::new();
                    for command in &bundle.refs {
                        if !admin && protected.iter().any(|branch| branch == &command.branch) {
                            return Ok((
                                "403 Forbidden",
                                b"protected branch requires admin token".to_vec(),
                            ));
                        }
                        updates.push((
                            format!("refs/heads/{}", command.branch),
                            (!command.expected.is_zero()).then_some(command.expected),
                            command.new,
                            command.force,
                        ));
                    }
                    // The bundle lands in a session of its own, so a bundle that
                    // fails half-way - and leaves the records it wrote behind -
                    // gives its area up instead of leaving it in `incoming/`.
                    let session = PushSession::open(&repo)?;
                    for record in &bundle.records {
                        let (relative, bytes) = bundle_record(record)?;
                        session.stage(&relative, &bytes)?;
                    }
                    // Publishing the bundle and moving the refs is one critical
                    // section for collection: the refs are satisfied by these very
                    // records only after both steps. A record the bundle is not
                    // allowed to store refuses the whole push.
                    let result = {
                        let _records = repo.write_guard()?;
                        repo.publish_incoming(&session.area)
                            .map(|_| ())
                            .and_then(|()| repo.update_refs_transaction(&updates))
                    };
                    drop(session);
                    if let Err(error) = result {
                        return Ok(("409 Conflict", format!("{error:#}").into_bytes()));
                    }
                    repack_quiet(&repo, "HTTP push");
                    Ok(("200 OK", Vec::new()))
                }
                ("GET", "comments") => Ok(("200 OK", repo.export_comments()?)),
                ("PUT", "comments") => Ok(("200 OK", repo.import_comments(&request.body, false)?)),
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
                    // one listing, so it is answered with the whole listing, as
                    // before.
                    let after = after.map(|after| (!after.is_empty()).then_some(after));
                    let files = match branch {
                        Some(branch) if !branch.is_empty() => {
                            // The branch name becomes `refs/heads/{branch}` on the
                            // way to the ref it names.
                            if let Err(error) = validate_branch_name(&branch) {
                                return Ok(("400 Bad Request", format!("{error:#}").into_bytes()));
                            }
                            // A branch the repository does not have is an answer -
                            // there is nothing of it to list - and not the `500` a
                            // failed request gets. The listing reads the branch
                            // itself and says so, so a branch another client deletes
                            // while the ref listing was made cannot turn into a
                            // failed request here. The body says which "not found"
                            // this is, so a client can tell it apart from a server
                            // that does not know `?branch=` at all.
                            match repo.branch_record_listing(&branch)? {
                                Some(files) => files,
                                None => {
                                    return Ok((
                                        "404 Not Found",
                                        BRANCH_NOT_FOUND.as_bytes().to_vec(),
                                    ));
                                }
                            }
                        }
                        _ => repo.all_record_listing()?,
                    };
                    let body = match after {
                        Some(after) => {
                            listing_page(files.iter(), after.as_deref(), LISTING_PAGE_BYTES).0
                        }
                        None => {
                            let mut body = String::new();
                            for relative in files.iter() {
                                body.push_str(relative);
                                body.push('\n');
                            }
                            body
                        }
                    };
                    Ok(("200 OK", body.into_bytes()))
                }
                (method, relative) if relative.starts_with("files/") => {
                    let relative = relative.trim_start_matches("files/");
                    if relative.contains("..")
                        || !(relative.starts_with("objects/")
                            || relative.starts_with("symbols/")
                            || relative.starts_with("commits/")
                            || relative.starts_with("packs/"))
                    {
                        bail!("invalid record path");
                    }
                    match method {
                        // A listing names the path a record is stored under, and a
                        // repack moves loose records into a pack and removes them -
                        // which is what happens after every push. `record_bytes`
                        // serves a packed record through that same path; reading
                        // the loose file alone answers 500 for every record the
                        // branch listing just named.
                        "GET" => match repo.record_bytes(relative)? {
                            Some(bytes) => Ok(("200 OK", bytes)),
                            None => Ok(("404 Not Found", Vec::new())),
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
                            // The area is the session's, not the client's: a name
                            // two uploads share must not put them in the same
                            // directory, or one would publish what the other is
                            // still writing.
                            let area = match sessions.area(&repo, &name) {
                                Ok(area) => area,
                                Err(error) => {
                                    return Ok((
                                        "400 Bad Request",
                                        format!("{error:#}").into_bytes(),
                                    ));
                                }
                            };
                            if let Err(error) = repo.stage_incoming(&area, relative, &request.body)
                            {
                                return Ok(("400 Bad Request", format!("{error:#}").into_bytes()));
                            }
                            Ok(("200 OK", Vec::new()))
                        }
                        _ => Ok(("405 Method Not Allowed", Vec::new())),
                    }
                }
                _ => Ok(("404 Not Found", Vec::new())),
            }
        }
    }
}

/// The `branch` and `after` a record listing was asked with, decoded.
///
/// A branch name is a path segment and a query value at once: `&`, `=`, `#` and
/// `%` are legal in one (`validate_branch_name` does not refuse them), so the name
/// is percent-encoded by the client and decoded here. A route that used the raw
/// text would answer about another branch - or lose the `after=` behind a `#` -
/// and the answer would be wrong without being an error. A value that is not valid
/// percent-encoding is a malformed request, not a name that happens to differ.
fn listing_query(query: &str) -> Result<(Option<String>, Option<String>)> {
    let mut branch = None;
    let mut after = None;
    for pair in query.split('&') {
        let Some((key, value)) = pair.split_once('=') else {
            continue;
        };
        let value = decode_query_value(value)
            .with_context(|| format!("query parameter {key} is not correctly encoded"))?;
        match key {
            "branch" => branch = Some(value),
            "after" => after = Some(value),
            _ => {}
        }
    }
    Ok((branch, after))
}

/// The `?push=` session name of a request, decoded: it is the client's text and it
/// only names a session, never a path.
fn push_id(path: &str) -> Option<String> {
    let query = path.split_once('?')?.1;
    for pair in query.split('&') {
        if let Some(("push", value)) = pair.split_once('=') {
            return decode_query_value(value);
        }
    }
    None
}

/// Relative record path, and the bytes stored under it, of one bundle record.
///
/// A bundle comes from a client, so both are checked before they become a path
/// under the repository: the hash names the file, and an object payload carries
/// the prefix its loose record is stored with.
fn bundle_record(record: &PackRecord) -> Result<(String, Vec<u8>)> {
    if record.hash.is_zero() {
        bail!("bundle contains a zero hash");
    }
    let hex = record.hash.to_hex();
    let relative = match record.kind {
        PackKind::Object => format!("objects/{}/{}/{}", &hex[..2], &hex[2..4], hex),
        PackKind::Symbol => format!("symbols/{}/{}/{}", &hex[..2], &hex[2..4], hex),
        PackKind::Commit => format!("commits/{}/{}/{}", &hex[..2], &hex[2..4], hex),
        PackKind::Pack => format!("packs/{hex}.pack"),
    };
    let bytes = if record.kind == PackKind::Object {
        if record.payload.len() < 2 {
            bail!("object bundle record is too short");
        }
        let mut bytes = b"DSO2".to_vec();
        bytes.extend_from_slice(&record.payload);
        bytes
    } else {
        record.payload.clone()
    };
    Ok((relative, bytes))
}

fn write_response(stream: &mut TcpStream, status: &str, body: &[u8]) -> Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    stream.write_all(body)?;
    Ok(())
}

/// Most bytes one stdio command line may occupy.
const MAX_COMMAND_LINE: usize = 4096;

/// Most bytes a single ref line inside `REFSET` may occupy.
const MAX_REF_LINE: usize = 4096;

/// Most ref updates one `REFSET` block may carry.
const MAX_REF_UPDATES: usize = 4096;

/// One line of stdio input.
enum StdioLine {
    /// The line, without its terminator.
    Line(String),
    /// A line longer than the limit; it was read to its newline and dropped so the
    /// next command still starts where the client put it.
    TooLong,
    /// The stream ended.
    End,
}

/// Read one line without letting the client decide how much memory the server
/// holds.
///
/// `read_line` grows its buffer until it finds a newline, so a client that never
/// sends one has the process - which serves every repository under the root - to
/// itself. The bytes of a line that is over the limit are read and dropped for the
/// same reason the line has to be read at all: the next command starts after it.
fn read_line_bounded(input: &mut impl BufRead, limit: usize) -> Result<StdioLine> {
    let mut line = Vec::new();
    let mut too_long = false;
    loop {
        let available = input.fill_buf()?;
        if available.is_empty() {
            return Ok(if too_long {
                StdioLine::TooLong
            } else if line.is_empty() {
                StdioLine::End
            } else {
                StdioLine::Line(String::from_utf8_lossy(&line).into_owned())
            });
        }
        let (take, terminated) = match available.iter().position(|byte| *byte == b'\n') {
            Some(index) => (index + 1, true),
            None => (available.len(), false),
        };
        if !too_long {
            if line.len() + take > limit {
                too_long = true;
                line.clear();
            } else {
                line.extend_from_slice(&available[..take]);
            }
        }
        input.consume(take);
        if terminated {
            return Ok(if too_long {
                StdioLine::TooLong
            } else {
                // The terminator is not part of the command.
                if line.last() == Some(&b'\n') {
                    line.pop();
                }
                StdioLine::Line(String::from_utf8_lossy(&line).into_owned())
            });
        }
    }
}

/// Read the bytes a stdio command declared, up to `limit`.
///
/// The length comes from the client, so it is bounded before anything is
/// allocated; the payload then has to arrive in full, because the declared length
/// is what frames every command after it.
fn read_declared(input: &mut impl Read, declared: &str, limit: usize) -> Result<Vec<u8>> {
    let len: usize = declared
        .trim()
        .parse()
        .with_context(|| format!("invalid byte count {declared:?}"))?;
    if len > limit {
        bail!("declared {len} bytes, more than {limit}");
    }
    let mut bytes = vec![0u8; len];
    input.read_exact(&mut bytes)?;
    Ok(bytes)
}

/// Read one `REFSET` block, up to its `END`.
///
/// The block comes from the client and is held in memory until the refs are
/// checked, so its line count and its line length are bounded: a client that keeps
/// sending ref lines without an `END` would otherwise grow the process until it is
/// killed. A refusal does not end the connection by itself - the rest of the block
/// is read and dropped, so the stream stays in step with the client - and is
/// returned once the block ends. `None` means the client closed the session before
/// `END`.
fn read_refset(input: &mut impl BufRead) -> Result<Option<Vec<RefUpdate>>> {
    let mut updates = Vec::new();
    let mut refusal: Option<anyhow::Error> = None;
    loop {
        let line = match read_line_bounded(input, MAX_REF_LINE)? {
            StdioLine::End => return Ok(None),
            StdioLine::TooLong => {
                refusal
                    .get_or_insert_with(|| anyhow!("ref line is longer than {MAX_REF_LINE} bytes"));
                continue;
            }
            StdioLine::Line(line) => line,
        };
        let line = line.trim_end_matches('\r');
        if line == "END" {
            return match refusal {
                Some(error) => Err(error),
                None => Ok(Some(updates)),
            };
        }
        if refusal.is_some() {
            continue;
        }
        let fields = line.split('\t').collect::<Vec<_>>();
        if fields.len() < 3 {
            continue;
        }
        match ref_update(&fields) {
            Ok(update) if updates.len() < MAX_REF_UPDATES => updates.push(update),
            Ok(_) => {
                refusal = Some(anyhow!(
                    "REFSET carries more than {MAX_REF_UPDATES} updates"
                ))
            }
            Err(error) => refusal = Some(error),
        }
    }
}

fn run_stdio(root: &Path) -> Result<()> {
    let repo = Repository::open(root)?;
    let stdin = std::io::stdin();
    let mut input = BufReader::new(stdin.lock());
    let mut output = std::io::stdout();
    // The staging area of the push session this connection has open, if any. It is
    // dropped with the connection, so a session that ends without `REFSET` gives
    // its records up instead of leaving them in `incoming/`.
    let mut session: Option<PushSession> = None;
    loop {
        let line = match read_line_bounded(&mut input, MAX_COMMAND_LINE)? {
            StdioLine::End => return Ok(()),
            StdioLine::TooLong => {
                writeln!(
                    output,
                    "ERR command line is longer than {MAX_COMMAND_LINE} bytes"
                )?;
                output.flush()?;
                continue;
            }
            StdioLine::Line(line) => line,
        };
        let line = line.trim_end_matches('\r');
        if let Some(declared) = line.strip_prefix("BUNDLE ") {
            let bytes = match read_declared(&mut input, declared, MAX_REQUEST_BODY) {
                Ok(bytes) => bytes,
                Err(error) => {
                    // The declared length frames the rest of the stream, so a
                    // session that got it wrong cannot be resynchronised.
                    write_error(&mut output, &error)?;
                    return Ok(());
                }
            };
            let result = (|| -> Result<()> {
                let bundle = decode_bundle(&bytes)?;
                // The bundle lands in a session of its own, so a bundle that fails
                // half-way gives the records it wrote up instead of leaving them
                // in `incoming/`.
                let session = PushSession::open(&repo)?;
                for record in &bundle.records {
                    let (relative, bytes) = bundle_record(record)?;
                    session.stage(&relative, &bytes)?;
                }
                let updates = bundle
                    .refs
                    .iter()
                    .map(|command| {
                        (
                            format!("refs/heads/{}", command.branch),
                            (!command.expected.is_zero()).then_some(command.expected),
                            command.new,
                            command.force,
                        )
                    })
                    .collect::<Vec<_>>();
                // Publishing the bundle and moving the refs is one critical
                // section for collection: see `Repository::write_guard`.
                let _records = repo.write_guard()?;
                repo.publish_incoming(&session.area)?;
                repo.update_refs_transaction(&updates)
            })();
            match result {
                Ok(()) => {
                    repack_quiet(&repo, "SSH bundle push");
                    output.write_all(b"OK\n")?;
                }
                Err(error) => {
                    eprintln!("{error:#}");
                    write_error(&mut output, &error)?;
                }
            }
            output.flush()?;
        } else if line.starts_with("PUSH ") {
            // The name the client gives its session is not a path: the area is
            // named here, so a second client cannot stage into it. A session that
            // is still open is given up, records and all.
            session = Some(PushSession::open(&repo)?);
        } else if line == "COMMENTS" {
            let bytes = repo.export_comments()?;
            writeln!(output, "OK {}", bytes.len())?;
            output.write_all(&bytes)?;
            output.flush()?;
        } else if let Some(declared) = line.strip_prefix("COMMENTS ") {
            let bytes = match read_declared(&mut input, declared, MAX_REQUEST_BODY) {
                Ok(bytes) => bytes,
                Err(error) => {
                    write_error(&mut output, &error)?;
                    return Ok(());
                }
            };
            let merged = repo.import_comments(&bytes, false)?;
            writeln!(output, "OK {}", merged.len())?;
            output.write_all(&merged)?;
            output.flush()?;
        } else if line == "REFS" {
            let mut body = String::new();
            // As over HTTP: one read per ref, tolerant of a branch that is deleted
            // while the listing is made.
            for (branch, hash) in repo.branch_refs()? {
                body.push_str(&format!("{branch}\t{}\n", hash.to_hex()));
            }
            body.push_str("END\n");
            output.write_all(body.as_bytes())?;
            output.flush()?;
        } else if let Some(rest) = line.strip_prefix("PAGELIST\t") {
            // One page of the record listing: the names after a cursor, and
            // whether the listing goes on. A listing names every record this
            // repository holds, so its size belongs to the repository and not to
            // one response: see `LISTING_PAGE_BYTES`.
            let (branch, after) = rest.split_once('\t').unwrap_or((rest, ""));
            let after = (!after.is_empty()).then_some(after);
            let files = if branch.is_empty() {
                match repo.all_record_listing() {
                    Ok(files) => files,
                    Err(error) => {
                        write_error(&mut output, &error)?;
                        output.flush()?;
                        continue;
                    }
                }
            } else {
                if let Err(error) = validate_branch_name(branch) {
                    write_error(&mut output, &error)?;
                    output.flush()?;
                    continue;
                }
                // The listing reads the branch itself: a branch that is gone is
                // this answer and not a failed request, and reading it once means a
                // branch another client deletes in between cannot turn into one.
                match repo.branch_record_listing(branch) {
                    Ok(Some(files)) => files,
                    Ok(None) => {
                        writeln!(output, "ERR {BRANCH_NOT_FOUND}")?;
                        output.flush()?;
                        continue;
                    }
                    Err(error) => {
                        write_error(&mut output, &error)?;
                        output.flush()?;
                        continue;
                    }
                }
            };
            let (body, _) = listing_page(files.iter(), after, LISTING_PAGE_BYTES);
            output.write_all(body.as_bytes())?;
            output.flush()?;
        } else if let Some(branch) = line.strip_prefix("LIST ") {
            let branch = branch.trim();
            if let Err(error) = validate_branch_name(branch) {
                write_error(&mut output, &error)?;
                output.flush()?;
                continue;
            }
            // As `PAGELIST`: the answer HTTP gives as well - no such branch is not
            // a failure, and the client has to be able to tell it from a server
            // that does not know `LIST <branch>`.
            match repo.branch_record_listing(branch) {
                Ok(Some(files)) => {
                    let mut body = String::new();
                    for relative in files.iter() {
                        body.push_str(relative);
                        body.push('\n');
                    }
                    body.push_str("END\n");
                    output.write_all(body.as_bytes())?;
                }
                Ok(None) => writeln!(output, "ERR {BRANCH_NOT_FOUND}")?,
                Err(error) => write_error(&mut output, &error)?,
            }
            output.flush()?;
        } else if line == "LIST" {
            let mut body = String::new();
            for relative in repo.all_record_files()? {
                body.push_str(&relative);
                body.push('\n');
            }
            body.push_str("END\n");
            output.write_all(body.as_bytes())?;
            output.flush()?;
        } else if line == "SOURCE" {
            let url = repo.source_url().unwrap_or_default();
            writeln!(output, "OK {}", url.len())?;
            output.write_all(url.as_bytes())?;
            output.flush()?;
        } else if let Some(relative) = line.strip_prefix("GET ") {
            if !valid_record_path(relative) {
                writeln!(output, "ERR invalid record path")?;
                output.flush()?;
                continue;
            }
            let Some(bytes) = repo.record_bytes(relative)? else {
                writeln!(output, "ERR record not found")?;
                output.flush()?;
                continue;
            };
            writeln!(output, "OK {}", bytes.len())?;
            output.write_all(&bytes)?;
            output.flush()?;
        } else if let Some(rest) = line.strip_prefix("PUT ") {
            let Some((relative, declared)) = rest.rsplit_once(' ') else {
                writeln!(output, "ERR invalid PUT command")?;
                output.flush()?;
                continue;
            };
            // The payload is read before anything else is decided about it, so the
            // stream stays in step with the client whatever the answer is.
            let bytes = match read_declared(&mut input, declared, MAX_REQUEST_BODY) {
                Ok(bytes) => bytes,
                Err(error) => {
                    write_error(&mut output, &error)?;
                    return Ok(());
                }
            };
            // Same as the HTTP write path: a record written outside a push
            // session is made reachable by a later refs command, and no guard
            // covers the window between the two.
            let Some(session) = &session else {
                writeln!(output, "ERR record writes require a push session")?;
                output.flush()?;
                continue;
            };
            match session.stage(relative, &bytes) {
                Ok(()) => output.write_all(b"OK\n")?,
                Err(error) => write_error(&mut output, &error)?,
            }
            output.flush()?;
        } else if line == "REFSET" {
            // The refs are read to `END` before the maintenance lock is taken: how
            // long a client takes to send them is decided by the client, and the
            // lock is what a collection pass queues on, so the wait cannot be part
            // of the critical section. Only publishing the records and moving the
            // refs - the local work that has to stay together - is: see
            // `Repository::write_guard`.
            let updates = match read_refset(&mut input) {
                Ok(Some(updates)) => updates,
                // The client ended the session before `END`, so its records were
                // never published and there is nothing to make reachable.
                Ok(None) => return Ok(()),
                Err(error) => {
                    // The block was read to its end, so the stream is back in step;
                    // the session is not, and its staging area goes with the
                    // records that will never be published.
                    session = None;
                    write_error(&mut output, &error)?;
                    continue;
                }
            };
            let area = session.as_ref().map(|session| session.area.clone());
            let result = {
                let _records = repo.write_guard()?;
                let published = match &area {
                    Some(area) => repo.publish_incoming(area).map(|_| ()),
                    None => Ok(()),
                };
                // One `REFSET` is one ref update, exactly like the `PUT refs` and
                // `BUNDLE` a push uses: all of the block or none of it, with the
                // journal that makes a half-written update recoverable. Applying
                // the refs one at a time would leave a client whose second ref was
                // refused with a remote that moved its first one and no way to
                // learn which.
                published.and_then(|()| repo.update_refs_transaction(&updates))
            };
            // The staging area is done with either way: published on success,
            // dropped on failure.
            session = None;
            match result {
                Ok(()) => {
                    repack_quiet(&repo, "SSH ref push");
                    output.write_all(b"OK\n")?;
                }
                Err(error) => {
                    eprintln!("{error:#}");
                    write_error(&mut output, &error)?;
                }
            }
            output.flush()?;
        } else {
            writeln!(output, "ERR unknown command: {line}")?;
            output.flush()?;
        }
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    /// A session a client stopped addressing has to be given up by the server on
    /// its own: the client that abandoned it never makes another request, so an
    /// expiry that only runs when a request arrives keeps the area - and the lease
    /// that tells a sweep its owner is still there - for the life of the process.
    #[test]
    fn a_session_past_its_deadline_is_given_up_without_another_request() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let sessions = PushSessions::with_idle(Duration::from_millis(50));

        let area = sessions.area(&repo, "abandoned").unwrap();
        repo.stage_incoming(&area, "symbols/aa/bb/cc", b"symbol")
            .unwrap();
        let path = repo.incoming_path(&area).unwrap();
        let lease = path.with_extension("lock");
        assert!(path.is_dir());
        assert!(lease.is_file());

        let deadline = Instant::now() + Duration::from_secs(10);
        while (path.exists() || lease.exists()) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(!path.exists(), "the abandoned area was kept");
        assert!(!lease.exists(), "the abandoned lease was kept");
        assert!(sessions.lock().is_empty(), "the session was kept");
    }

    /// The area a live session stages into is not reaped: the deadline is about
    /// being unaddressed, not about existing.
    #[test]
    fn a_session_that_is_still_addressed_keeps_its_area() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let sessions = PushSessions::with_idle(Duration::from_millis(50));

        let area = sessions.area(&repo, "running").unwrap();
        for _ in 0..10 {
            thread::sleep(Duration::from_millis(20));
            assert_eq!(sessions.area(&repo, "running").unwrap(), area);
        }
        assert_eq!(sessions.lock().len(), 1);
    }
}
