//! Arche HTTP and stdio server.
//!
//! The server is a library so Foundry can host it in-process. The `arche`
//! binary exposes the same code as `arche serve`.
//!
//! - HTTP: every repository under `root` is reachable at `/<repo>/...`.
//! - Stdio: one repository, used by the SSH transport.

use std::borrow::Cow;
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use arche_core::pack::{PackKind, PackRecord, PushBundle, decode_bundle};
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

/// Write one listing answer, as the stdio transport frames it: the names, then the
/// `END` line every stdio answer ends with.
///
/// The three stdio commands that read a listing (`PAGELIST`, `LIST`, `LIST <branch>`)
/// share this, so the way a listing ends is written once instead of once per command;
/// `PAGELIST` carries the page marker line already ([`listing_page`]).
fn write_listing(output: &mut dyn Write, answer: ListingAnswer) -> Result<()> {
    match answer {
        // A page ends with its own marker line ([`listing_page`]), so it is written as
        // it is; a whole listing is ended here, because that is the frame this
        // transport gives every answer.
        ListingAnswer::Page(body) => output.write_all(body.as_bytes())?,
        ListingAnswer::Whole(body) => {
            output.write_all(body.as_bytes())?;
            output.write_all(b"END\n")?;
        }
        ListingAnswer::MissingBranch => writeln!(output, "ERR {BRANCH_NOT_FOUND}")?,
        ListingAnswer::InvalidBranch(error) => write_error(output, &anyhow!(error))?,
        ListingAnswer::TooLarge => write_error(
            output,
            &anyhow!(
                "the record listing is larger than {LISTING_PAGE_BYTES} bytes; read it a page at a time"
            ),
        )?,
    }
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

    /// Refuse a policy that cannot be applied as written.
    ///
    /// The branch rule compares branch names, so a protected value that is not a branch
    /// name can never match one: it would protect nothing while looking like it did. That
    /// is the same rule the tokens follow here (`--token` with `--stdio`, `--admin` with
    /// HTTP): an option whose value cannot take effect is refused rather than dropped.
    /// An empty set is a policy of its own - nothing is protected - and it is left to
    /// [`ServerOptions::protected_line`] to say so out loud.
    pub fn validate(&self) -> Result<()> {
        for branch in &self.protected {
            validate_branch_name(branch)
                .with_context(|| format!("invalid protected branch name {branch:?}"))?;
        }
        Ok(())
    }

    /// The protected branches as one line, for the startup output.
    ///
    /// The set that took effect is a fact about the running server, not something its
    /// operator should have to infer from which flags were passed: `--protect` replaces
    /// the default (`main`) instead of adding to it, so the only way to know what is
    /// protected is to have the server say it.
    pub fn protected_line(&self) -> String {
        if self.protected.is_empty() {
            "none".to_string()
        } else {
            self.protected.join(", ")
        }
    }
}

/// One request: the line it carried, and the body that followed its head.
struct Request {
    method: String,
    path: String,
    body: RequestBody,
}

/// The body of one request, as the bytes that came after the head.
///
/// The head and the body arrive together, so the body is already in the buffer the head
/// was read into: it is that buffer, not a copy of its tail. Copying it out - which is
/// what this used to do - gave every request a second allocation of its own size, and a
/// push has no use for one: the bytes are read where they are (decoded as a bundle, or
/// staged record by record) and nothing takes them over as an owned value.
struct RequestBody {
    bytes: Vec<u8>,
}

impl RequestBody {
    fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// The body as text, for the requests that carry lines rather than records.
    fn as_str(&self) -> Result<&str> {
        std::str::from_utf8(&self.bytes).context("request body is not UTF-8")
    }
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
/// `MAX_REQUEST_HEADERS` and the [`Body`] limits bound how much a connection may send,
/// not how long it may take: a peer that sends one byte a minute holds a thread and a
/// buffer for ever without exceeding either. The timeout is per operation, so a slow but
/// moving transfer is not cut; a peer that stops moving gives its thread back. The body of
/// a push arrives in one request, so what one read waits for is one chunk of it.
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

/// Who a stdio session is, as far as the push rules are concerned.
///
/// The HTTP server learns the identity of each request from the bearer token it carries. A
/// stdio session has no request header to carry one: its identity is decided before it
/// starts, by whoever started the process - in the deployed SSH access that is the `sshd`
/// forced command, which is per authorized key (docs/design.md §14.4) - and never by a
/// command the client sends. A client that could name itself the admin would have no
/// protection at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StdioIdentity {
    /// An ordinary client: a protected branch is theirs to read, not to move.
    Client,
    /// The admin: the same pushes the HTTP admin token allows.
    Admin,
}

impl StdioIdentity {
    /// How this session's identity is named in the line it starts with.
    fn name(self) -> &'static str {
        match self {
            StdioIdentity::Client => "client",
            StdioIdentity::Admin => "admin",
        }
    }
}

/// Serve one repository over stdin/stdout, as `arche serve --stdio` does. Blocks until EOF.
///
/// The options are the same policy an HTTP server is started with - the root, and the
/// branches only the admin may move - and `identity` says who this session is
/// ([`StdioIdentity`]): the two transports are configured with one value and judged by one
/// rule ([`PushPolicy::check`]).
pub fn serve_stdio(options: &ServerOptions, identity: StdioIdentity) -> Result<()> {
    let stdin = std::io::stdin();
    let mut input = BufReader::new(stdin.lock());
    let mut output = std::io::stdout();
    run_stdio(options, identity, &mut input, &mut output)
}

/// What every connection of one server is served with.
///
/// The root and the tokens are the policy; the session registry and the body budget are
/// the state the connections share. They are one value because they belong to one
/// server: a second copy of any of them - a second session registry, a second budget - is
/// a second limit that does not limit what the first one does.
struct ServeContext {
    root: PathBuf,
    token: Option<String>,
    admin_token: Option<String>,
    protected: Arc<[String]>,
    sessions: Arc<PushSessions>,
    bodies: Arc<BodyBudget>,
}

impl ServeContext {
    /// Whether the request may move a protected branch.
    fn admin(&self, authorization: Option<&str>) -> bool {
        self.admin_token
            .as_deref()
            .is_some_and(|token| authorization == Some(&format!("Bearer {token}")))
    }

    /// The branch rule a push served for this identity is judged by.
    ///
    /// The identity is the request's own - the bearer token it carried - and the rule is
    /// the same value a stdio session builds from the process that started it
    /// ([`PushPolicy`]), so the two transports cannot judge the same refs differently.
    fn policy(&self, admin: bool) -> PushPolicy {
        PushPolicy::new(Arc::clone(&self.protected), admin)
    }

    /// Whether the request may be served at all.
    fn permitted(&self, authorization: Option<&str>, admin: bool) -> bool {
        match &self.token {
            Some(token) => authorization == Some(&format!("Bearer {token}")) || admin,
            None => true,
        }
    }
}

fn handle(mut stream: TcpStream, context: &ServeContext) -> Result<()> {
    // The head comes first, and the token is judged on it: a peer that is not allowed to
    // ask must not make this process hold the body it declared. The body is bounded per
    // kind (see [`Body`]), but reading it is still memory and a thread the request that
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
    let admin = context.admin(authorization);
    if !context.permitted(authorization, admin) {
        write_response(&mut stream, "401 Unauthorized", b"unauthorized")?;
        return Ok(());
    }
    // The body is charged against the process's budget before a byte of it is read: a
    // server that has to abort on an allocation failure would lose everything it serves,
    // so the answer to "no room right now" is `503` and a closed connection.
    let Some(_reservation) = context.bodies.reserve(head.content_length) else {
        write_response(
            &mut stream,
            "503 Service Unavailable",
            format!("more than {MAX_IN_FLIGHT_BODIES} bytes of request body in flight").as_bytes(),
        )?;
        return Ok(());
    };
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
    let response = route(context, &request, admin);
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

/// What one request body carries, which decides how much it may declare.
///
/// A body is read into memory before it is routed, and its length is the client's
/// statement: without a cap one request could ask the server - and Foundry, which
/// embeds it - to hold as much as it likes. The cap is per kind, because the kinds
/// differ by orders of magnitude and one number for all of them lets the smallest
/// thing a client sends claim what the largest is allowed: a push carries a
/// repository's worth of records in one body, a record write carries one record, and a
/// ref update carries a few hundred bytes per branch.
///
/// These bound one request. What the process holds at once is bounded as well, and not
/// by their product with [`MAX_CONNECTIONS`] - that would be `128 × 128 MiB ≈ 16 GiB`
/// for bundles alone: see [`MAX_IN_FLIGHT_BODIES`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Body {
    /// One push: a whole bundle of records, or the ref lines of a push whose records
    /// arrived one at a time.
    Bundle,
    /// One record, staged for a push that is completed by a later request.
    Record,
    /// One comment store, exported or imported whole.
    Comments,
}

impl Body {
    /// The most this kind of body may declare.
    fn limit(self) -> usize {
        match self {
            Self::Bundle => MAX_BUNDLE_BODY,
            Self::Record => MAX_RECORD_BODY,
            Self::Comments => MAX_COMMENTS_BODY,
        }
    }

    /// What the request line says this body is.
    ///
    /// The limit is chosen by what the request asks to do, never by what the peer
    /// declares: a request that carries a record cannot borrow a bundle's budget by
    /// sending more bytes. Anything the server does not route to a write is read under
    /// the smallest bound and answered like any unknown path.
    fn of(method: &str, path: &str) -> Self {
        let path = path.split('?').next().unwrap_or(path);
        let relative = path
            .trim_start_matches('/')
            .split_once('/')
            .map(|(_, rest)| rest)
            .unwrap_or("");
        match (method, relative) {
            ("POST", "push") | ("PUT", "refs") => Self::Bundle,
            ("PUT", "comments") => Self::Comments,
            _ => Self::Record,
        }
    }
}

/// Most a whole push may declare: the records of one bundle, or the ref lines that
/// publish records uploaded one at a time.
const MAX_BUNDLE_BODY: usize = 128 * 1024 * 1024;

/// Most one record may declare. A record is one object, symbol, commit or pack: it is
/// read, checked against the hash it is named by, and moved, so it is one file's worth
/// of bytes and not a repository's.
const MAX_RECORD_BODY: usize = 32 * 1024 * 1024;

/// Most one comment store may declare. The store is a table that travels whole, so its
/// bound is a table's worth - larger than a record, smaller than a push.
const MAX_COMMENTS_BODY: usize = 64 * 1024 * 1024;

/// How much request body this process holds at once.
///
/// [`MAX_CONNECTIONS`] bounds how many peers are served at the same time, and the
/// [`Body`] limits bound what one request may declare - but their product is what the
/// process would hold if both bounds were reached: 128 connections each sending a
/// maximum bundle is about 16 GiB, and allocation failure in Rust aborts the process,
/// which for Foundry is the process running everything else. This is the bound that is
/// actually kept: a body is read only after its declared length has been counted here,
/// and the count goes back down when the request is answered. A peer that finds the
/// process full is answered `503` and can try again; nothing is truncated and nothing
/// is queued.
const MAX_IN_FLIGHT_BODIES: usize = 2 * MAX_BUNDLE_BODY;

/// How much body the requests being read right now are charged against
/// [`MAX_IN_FLIGHT_BODIES`].
struct BodyBudget {
    charged: AtomicUsize,
}

impl BodyBudget {
    fn new() -> Self {
        Self {
            charged: AtomicUsize::new(0),
        }
    }

    /// Count `bytes` of body against the budget, or answer `None` when the process is
    /// already holding its share.
    ///
    /// The count may pass the limit for an instant - two requests counting at once -
    /// and is put back before the request is refused, exactly like [`Connections`].
    fn reserve(self: &Arc<Self>, bytes: usize) -> Option<BodyReservation> {
        let charged = self.charged.fetch_add(bytes, Ordering::AcqRel) + bytes;
        if charged > MAX_IN_FLIGHT_BODIES {
            self.charged.fetch_sub(bytes, Ordering::AcqRel);
            return None;
        }
        Some(BodyReservation {
            budget: Arc::clone(self),
            bytes,
        })
    }
}

/// One body the process has room for; dropping it gives the room back.
struct BodyReservation {
    budget: Arc<BodyBudget>,
    bytes: usize,
}

impl Drop for BodyReservation {
    fn drop(&mut self) {
        self.budget.charged.fetch_sub(self.bytes, Ordering::AcqRel);
    }
}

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

fn find_header_end(buffer: &[u8]) -> Option<usize> {
    buffer.windows(4).position(|window| window == b"\r\n\r\n")
}

fn route(
    context: &ServeContext,
    request: &Request,
    admin: bool,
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
            for entry in fs::read_dir(&context.root)? {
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
            Repository::init_with_source(context.root.join(&name), source.as_deref())?;
            Ok(("201 Created", Vec::new()))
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
                    // refusal below drops the session with the same effect.
                    let session = match push_id(&request.path) {
                        Some(name) => match context.sessions.take(&repo, &name) {
                            Ok(session) => session,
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
                            // The area is the session's, not the client's: a name
                            // two uploads share must not put them in the same
                            // directory, or one would publish what the other is
                            // still writing.
                            let area = match context.sessions.area(&repo, &name) {
                                Ok(area) => area,
                                Err(error) => {
                                    return Ok((
                                        "400 Bad Request",
                                        format!("{error:#}").into_bytes(),
                                    ));
                                }
                            };
                            if !valid_record_path(relative) {
                                return Ok(("400 Bad Request", b"invalid record path".to_vec()));
                            }
                            if let Err(error) =
                                repo.stage_incoming(&area, relative, request.body.as_bytes())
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

/// The message a client gets for a listing it asked for whole and does not fit.
///
/// The same body over both transports, because the answer is the same: a listing whose
/// size is the repository's size is what paging exists to avoid, and the client that
/// asked for it has to ask page by page instead.
fn listing_too_large_body() -> Vec<u8> {
    format!(
        "the record listing is larger than {LISTING_PAGE_BYTES} bytes; read it a page at a time"
    )
    .into_bytes()
}

/// One push, from the records a client uploaded to the refs it asks to move.
///
/// This is the one implementation of "commit a push", and the four commands that carry
/// one use it: HTTP `PUT refs` (records uploaded one at a time) and `POST /push` (one
/// bundle), stdio `REFSET` and `BUNDLE`. A transport decodes what the client sent into
/// this value and encodes the answer; how a push is committed - what is published, when
/// the refs move, what is repacked - is not a transport's business, because every copy of
/// it was a place where a rule could differ (a transaction on one transport and one ref
/// at a time on another, a `409` on one and a plain error on the other).
struct Push {
    /// The area this push staged its records in; `None` for a push whose records
    /// arrived in separate record writes.
    session: Option<PushSession>,
    /// One ref update per ref the client asked to move.
    updates: Vec<RefUpdate>,
    /// What the repack this push leaves behind is logged as having followed.
    what: &'static str,
    /// The branch rule this push is judged by ([`PushPolicy`]).
    policy: PushPolicy,
}

impl Push {
    fn new(
        session: Option<PushSession>,
        updates: Vec<RefUpdate>,
        what: &'static str,
        policy: PushPolicy,
    ) -> Self {
        Self {
            session,
            updates,
            what,
            policy,
        }
    }

    /// Judge the branch rule, publish what the session staged, move the refs, and repack.
    ///
    /// The records a push published become reachable only when the refs move, so the two
    /// steps are one critical section: see [`Repository::write_guard`]. A record the
    /// bundle is not allowed to store refuses the push the same way a refused ref update
    /// does - the push as a whole did not happen - and the session is given up either
    /// way: published on success, dropped on failure.
    ///
    /// The branch rule is judged first, and here: a push that may not move a branch must
    /// not make the records it carried reachable either, and which transport decoded the
    /// refs is not part of the rule ([`PushPolicy::check`]).
    fn commit(self, repo: &Repository) -> Result<()> {
        self.policy.check(&self.updates)?;
        let result = {
            let _records = repo.write_guard()?;
            let published = match &self.session {
                Some(session) => repo.publish_incoming(&session.area).map(|_| ()),
                None => Ok(()),
            };
            published.and_then(|()| repo.update_refs_transaction(&self.updates))
        };
        drop(self.session);
        result?;
        repack_quiet(repo, self.what);
        Ok(())
    }
}

/// The branch-protection rule one push is judged by.
///
/// A push carries its policy with it, so the rule is evaluated where the push is committed
/// ([`Push::commit`]) and not by whichever transport decoded it: the same ref updates are
/// refused or allowed for the same reason whether they arrived over HTTP or over a stdio
/// session, and there is no second place for the two to drift apart. What the transports
/// supply differently is *who is pushing* - HTTP reads that from the bearer token of the
/// request, a stdio session from the process that started it ([`StdioIdentity`]) - and
/// that identity is the only thing the rule is given besides the refs.
#[derive(Debug, Clone)]
struct PushPolicy {
    /// The branches only the admin may move; one value shared by every push of a server.
    protected: Arc<[String]>,
    /// Whether the client that sent this push is the admin.
    admin: bool,
}

impl PushPolicy {
    fn new(protected: impl Into<Arc<[String]>>, admin: bool) -> Self {
        Self {
            protected: protected.into(),
            admin,
        }
    }

    /// Refuse a push that moves a branch only the admin may move.
    ///
    /// The ref updates are the client's, so only a branch of `refs/heads/` can be a
    /// protected name; a ref outside that tree is not a branch and is judged by the ref
    /// checks of the transaction alone.
    fn check(&self, updates: &[RefUpdate]) -> Result<()> {
        if self.admin {
            return Ok(());
        }
        for (name, ..) in updates {
            let Some(branch) = name.strip_prefix("refs/heads/") else {
                continue;
            };
            if self.protected.iter().any(|protected| protected == branch) {
                return Err(ProtectedBranch(branch.to_owned()).into());
            }
        }
        Ok(())
    }
}

/// The push a protected branch refused.
///
/// A type of its own because the answer is decided by it and not by the error's text: HTTP
/// answers a refused branch `403` - the client may push, just not there - and every other
/// refusal `409` ([`push_answer`]), while stdio writes the same sentence in its one `ERR`
/// frame. Both transports read the same value, so they cannot disagree about which
/// refusal this was.
#[derive(Debug)]
struct ProtectedBranch(String);

impl std::fmt::Display for ProtectedBranch {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "protected branch {} may only be moved by the admin",
            self.0
        )
    }
}

impl std::error::Error for ProtectedBranch {}

/// The answer to one push over HTTP.
///
/// A refused protected branch is `403` and every other refusal is `409`: the two are told
/// apart by the error the shared commit returned, not by the command that carried it.
fn push_answer(result: Result<()>) -> (&'static str, Vec<u8>) {
    match result {
        Ok(()) => ("200 OK", Vec::new()),
        Err(error) if error.downcast_ref::<ProtectedBranch>().is_some() => {
            ("403 Forbidden", format!("{error:#}").into_bytes())
        }
        Err(error) => ("409 Conflict", format!("{error:#}").into_bytes()),
    }
}

/// The ref commands of a bundle, as the updates the push carries.
///
/// A bundle's branch name becomes a ref path under `.arche`, exactly like a ref line's,
/// so it is checked here - where a push is built - for every command that carries one.
fn push_updates(bundle: &PushBundle) -> Result<Vec<RefUpdate>> {
    bundle
        .refs
        .iter()
        .map(|command| {
            validate_branch_name(&command.branch)
                .with_context(|| format!("invalid branch name {}", command.branch))?;
            Ok((
                format!("refs/heads/{}", command.branch),
                (!command.expected.is_zero()).then_some(command.expected),
                command.new,
                command.force,
            ))
        })
        .collect()
}

/// Stage the records of `bundle` in `session`, under the paths a record is stored
/// under.
///
/// One implementation for the two transports that carry a bundle: what a bundle record
/// is stored as is a property of the record format, not of the wire it arrived over.
fn stage_bundle(session: &PushSession, bundle: &PushBundle) -> Result<()> {
    for record in &bundle.records {
        let (relative, bytes) = bundle_record(record)?;
        session.stage(&relative, &bytes)?;
    }
    Ok(())
}

/// The refs this repository names, one line per branch: `<branch>\t<hash>`.
///
/// The one implementation of the ref listing: HTTP answers it as the body, stdio adds
/// its `END` line to it.
fn ref_listing(repo: &Repository) -> Result<String> {
    // One read per ref, and a branch another client deletes while the listing is made
    // is a branch this listing does not have: see `Repository::branch_refs`.
    let mut body = String::new();
    for (branch, hash) in repo.branch_refs()? {
        body.push_str(&format!("{branch}\t{}\n", hash.to_hex()));
    }
    Ok(body)
}

/// What one record-listing request asks for.
#[derive(Debug, Clone, Copy)]
enum ListingRequest<'a> {
    /// One page of the listing: the names after the cursor (`None` for the first page),
    /// and the marker that says whether the listing goes on.
    Page { after: Option<&'a str> },
    /// The whole listing, as a client that does not page reads it.
    Whole,
}

/// The answer to one record-listing request.
enum ListingAnswer {
    /// One page: the names of it, then the marker line that says whether the listing
    /// goes on ([`listing_page`]). The page is the whole answer, marker included, so
    /// nothing after it belongs to it.
    Page(String),
    /// The whole listing: every name, and nothing after them. The transport frames it
    /// (stdio ends it with `END`), because a client that reads a whole listing expects
    /// to see the end of it.
    Whole(String),
    /// This repository has no such branch: there is nothing of it to list.
    MissingBranch,
    /// The branch name of the request is not one a repository can have.
    InvalidBranch(String),
    /// The request asked for the whole listing and it does not fit one answer.
    TooLarge,
}

/// The one implementation of a record listing.
///
/// Both transports and all four commands that read a listing go through this: HTTP
/// `GET /files` (a page when the client names a cursor, the whole listing when it does
/// not) and stdio `PAGELIST` and `LIST`.
///
/// A listing names every record a repository can serve, so its size is the repository's
/// and not the answer's: every answer here is bounded by [`LISTING_PAGE_BYTES`]. A page
/// is cut from the shared listing ([`crate::listing`]), and a whole listing is answered
/// only while it fits the same budget - the form exists for a client that does not page,
/// and a listing that does not fit it is refused instead of being held and sent, so that
/// no answer (on either transport) is bounded by the repository.
fn listing_answer(
    repo: &Repository,
    branch: Option<&str>,
    request: ListingRequest<'_>,
) -> Result<ListingAnswer> {
    listing_with(repo, branch, request, LISTING_PAGE_BYTES)
}

/// [`listing_answer`] under a budget the caller chooses, so a test can fill one.
fn listing_with(
    repo: &Repository,
    branch: Option<&str>,
    request: ListingRequest<'_>,
    budget: usize,
) -> Result<ListingAnswer> {
    // A branch name is a path segment of a ref and a value that crossed the wire, so it
    // is checked once here, for every transport that asks about one.
    let branch = match branch.filter(|branch| !branch.is_empty()) {
        Some(branch) => match validate_branch_name(branch) {
            Ok(()) => Some(branch),
            Err(error) => return Ok(ListingAnswer::InvalidBranch(format!("{error:#}"))),
        },
        None => None,
    };
    // The listing reads the branch itself and says so, so a branch another client
    // deletes while the ref listing was made cannot turn into a failed request here.
    let listing = match branch {
        Some(branch) => match repo.branch_record_listing(branch)? {
            Some(listing) => listing,
            None => return Ok(ListingAnswer::MissingBranch),
        },
        None => repo.all_record_listing()?,
    };
    match request {
        ListingRequest::Page { after } => Ok(ListingAnswer::Page(
            listing_page(listing.iter(), after, budget).0,
        )),
        ListingRequest::Whole => {
            let mut body = String::new();
            for name in listing.iter() {
                if body.len() + name.len() + 1 > budget {
                    return Ok(ListingAnswer::TooLarge);
                }
                body.push_str(name);
                body.push('\n');
            }
            Ok(ListingAnswer::Whole(body))
        }
    }
}

/// One record's bytes, or `None` when this repository does not have that name.
///
/// The name comes from the other end, and it is the last place before it becomes a path
/// under `.arche`: checked here, once, for both transports.
fn record_answer(repo: &Repository, relative: &str) -> Result<Option<Vec<u8>>> {
    if !valid_record_path(relative) {
        bail!("invalid record path");
    }
    repo.record_bytes(relative)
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
///
/// The bytes are borrowed from the record unless the record's own form has to be
/// prefixed (an object payload), so staging a bundle does not copy every record a
/// second time: the bundle it was decoded from already owns them.
fn bundle_record<'a>(record: &'a PackRecord) -> Result<(String, Cow<'a, [u8]>)> {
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
        Cow::Owned(bytes)
    } else {
        Cow::Borrowed(record.payload.as_slice())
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
    let mut refs = RefUpdates::default();
    loop {
        let line = match read_line_bounded(input, MAX_REF_LINE)? {
            StdioLine::End => return Ok(None),
            StdioLine::TooLong => {
                refs.too_long();
                continue;
            }
            StdioLine::Line(line) => line,
        };
        let line = line.trim_end_matches('\r');
        if line == "END" {
            return refs.finish().map(Some);
        }
        refs.line(line);
    }
}

/// The ref updates one push asks for, as the lines of it make them.
///
/// Both transports read ref lines - HTTP `PUT refs` out of its body, stdio `REFSET` out
/// of its block - and both have to judge every line the same way: skip what is not a ref
/// line at all, refuse what is not a valid one, and bound how long a line and how many
/// updates one push may carry. That judgement is here, once, so the two transports cannot
/// disagree about which pushes they accept.
#[derive(Default)]
struct RefUpdates {
    updates: Vec<RefUpdate>,
    refusal: Option<anyhow::Error>,
}

impl RefUpdates {
    /// Take one line of a push.
    fn line(&mut self, line: &str) {
        if self.refusal.is_some() {
            return;
        }
        // A line is as bounded as a command line is: the block of one push is held in
        // memory until the refs are checked, so one line may not choose the allocation.
        if line.len() > MAX_REF_LINE {
            return self.too_long();
        }
        let fields = line.split('\t').collect::<Vec<_>>();
        if fields.len() < 3 {
            return;
        }
        match ref_update(&fields) {
            Ok(update) if self.updates.len() < MAX_REF_UPDATES => self.updates.push(update),
            Ok(_) => {
                self.refusal = Some(anyhow!(
                    "a push carries more than {MAX_REF_UPDATES} ref updates"
                ))
            }
            Err(error) => self.refusal = Some(error),
        }
    }

    /// Note a line the transport refused to read at all.
    fn too_long(&mut self) {
        self.refusal
            .get_or_insert_with(|| anyhow!("ref line is longer than {MAX_REF_LINE} bytes"));
    }

    /// The refs of this push, or the reason it is refused.
    fn finish(self) -> Result<Vec<RefUpdate>> {
        match self.refusal {
            Some(error) => Err(error),
            None => Ok(self.updates),
        }
    }
}

/// The commands of one stdio session, over a pair of streams.
///
/// Split from [`serve_stdio`] only so a session can be driven without owning the process's
/// stdin and stdout (a test does); the commands, their answers and the rules behind them
/// are the same either way.
fn run_stdio(
    options: &ServerOptions,
    identity: StdioIdentity,
    input: &mut impl BufRead,
    output: &mut dyn Write,
) -> Result<()> {
    options.validate()?;
    // A stdio session has no listening line to carry the policy, and its identity is the
    // half of the rule an HTTP client states per request: both are said once, on stderr
    // (stdout is the protocol), so "which branches are protected" and "who this session
    // is" are readable from the session itself instead of inferred from the forced
    // command that started it.
    eprintln!(
        "arche-server: stdio session as {} (protected branches: {})",
        identity.name(),
        options.protected_line()
    );
    let repo = Repository::open(&options.root)?;
    // One branch rule for every push this session commits: the protected branches are the
    // server's, and the identity is the process's ([`StdioIdentity`]), never a command's.
    let policy = PushPolicy::new(options.protected.clone(), identity == StdioIdentity::Admin);
    // The staging area of the push session this connection has open, if any. It is
    // dropped with the connection, so a session that ends without `REFSET` gives
    // its records up instead of leaving them in `incoming/`.
    let mut session: Option<PushSession> = None;
    loop {
        let line = match read_line_bounded(input, MAX_COMMAND_LINE)? {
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
            let bytes = match read_declared(input, declared, Body::Bundle.limit()) {
                Ok(bytes) => bytes,
                Err(error) => {
                    // The declared length frames the rest of the stream, so a
                    // session that got it wrong cannot be resynchronised.
                    write_error(output, &error)?;
                    return Ok(());
                }
            };
            let result = (|| -> Result<()> {
                let bundle = decode_bundle(&bytes)?;
                let updates = push_updates(&bundle)?;
                // The bundle lands in a session of its own, so a bundle that fails
                // half-way gives the records it wrote up instead of leaving them
                // in `incoming/`. Committing it - judging the branch rule,
                // publishing the records and moving the refs under one guard - is
                // the same step HTTP takes.
                let session = PushSession::open(&repo)?;
                stage_bundle(&session, &bundle)?;
                Push::new(Some(session), updates, "SSH bundle push", policy.clone()).commit(&repo)
            })();
            match result {
                Ok(()) => output.write_all(b"OK\n")?,
                Err(error) => {
                    eprintln!("{error:#}");
                    write_error(output, &error)?;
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
            let bytes = match read_declared(input, declared, Body::Comments.limit()) {
                Ok(bytes) => bytes,
                Err(error) => {
                    write_error(output, &error)?;
                    return Ok(());
                }
            };
            let merged = repo.import_comments(&bytes, false)?;
            writeln!(output, "OK {}", merged.len())?;
            output.write_all(&merged)?;
            output.flush()?;
        } else if line == "REFS" {
            // The same listing HTTP answers as its body; only the `END` line, the
            // frame every stdio command ends with, belongs to this transport.
            let mut body = ref_listing(&repo)?;
            body.push_str("END\n");
            output.write_all(body.as_bytes())?;
            output.flush()?;
        } else if let Some(rest) = line.strip_prefix("PAGELIST\t") {
            // One page of the record listing: the names after a cursor, and whether
            // the listing goes on - the answer HTTP gives to `?after=`, from the
            // same implementation ([`listing_answer`]).
            let (branch, after) = rest.split_once('\t').unwrap_or((rest, ""));
            let answer = match listing_answer(
                &repo,
                (!branch.is_empty()).then_some(branch),
                ListingRequest::Page {
                    after: (!after.is_empty()).then_some(after),
                },
            ) {
                Ok(answer) => answer,
                Err(error) => {
                    write_error(output, &error)?;
                    output.flush()?;
                    continue;
                }
            };
            write_listing(output, answer)?;
            output.flush()?;
        } else if line == "LIST" || line.starts_with("LIST ") {
            // The whole listing, for a client that does not page. It goes through the
            // same implementation as `PAGELIST` and HTTP's `GET /files`, and is
            // answered only while it fits one answer's budget: a listing whose size is
            // the repository's size is what paging exists to avoid, and a client that
            // is told so has to ask page by page.
            let branch = line.strip_prefix("LIST ").map(str::trim);
            let answer = match listing_answer(
                &repo,
                branch.filter(|branch| !branch.is_empty()),
                ListingRequest::Whole,
            ) {
                Ok(answer) => answer,
                Err(error) => {
                    write_error(output, &error)?;
                    output.flush()?;
                    continue;
                }
            };
            write_listing(output, answer)?;
            output.flush()?;
        } else if line == "SOURCE" {
            let url = repo.source_url().unwrap_or_default();
            writeln!(output, "OK {}", url.len())?;
            output.write_all(url.as_bytes())?;
            output.flush()?;
        } else if let Some(relative) = line.strip_prefix("GET ") {
            // `record_answer` is the read HTTP's `GET files/<record>` makes as well:
            // the name is checked once, for both transports.
            let bytes = match record_answer(&repo, relative) {
                Ok(Some(bytes)) => bytes,
                Ok(None) => {
                    writeln!(output, "ERR record not found")?;
                    output.flush()?;
                    continue;
                }
                Err(error) => {
                    write_error(output, &error)?;
                    output.flush()?;
                    continue;
                }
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
            let bytes = match read_declared(input, declared, Body::Record.limit()) {
                Ok(bytes) => bytes,
                Err(error) => {
                    write_error(output, &error)?;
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
                Err(error) => write_error(output, &error)?,
            }
            output.flush()?;
        } else if line == "REFSET" {
            // The refs are read to `END` before the maintenance lock is taken: how
            // long a client takes to send them is decided by the client, and the
            // lock is what a collection pass queues on, so the wait cannot be part
            // of the critical section. Only publishing the records and moving the
            // refs - the local work that has to stay together - is: see
            // `Repository::write_guard`.
            let updates = match read_refset(input) {
                Ok(Some(updates)) => updates,
                // The client ended the session before `END`, so its records were
                // never published and there is nothing to make reachable.
                Ok(None) => return Ok(()),
                Err(error) => {
                    // The block was read to its end, so the stream is back in step;
                    // the session is not, and its staging area goes with the
                    // records that will never be published.
                    session = None;
                    write_error(output, &error)?;
                    continue;
                }
            };
            // One `REFSET` is one push: all of the block or none of it, with the
            // records staged before it, through the same commit - and the same branch
            // rule - the HTTP commands and `BUNDLE` take ([`Push::commit`]). Applying
            // the refs one at a time would leave a client whose second ref was refused
            // with a remote that moved its first one and no way to learn which.
            let push = Push::new(session.take(), updates, "SSH ref push", policy.clone());
            match push.commit(&repo) {
                Ok(()) => output.write_all(b"OK\n")?,
                Err(error) => {
                    eprintln!("{error:#}");
                    write_error(output, &error)?;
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
    use std::path::Path;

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

    /// The whole-listing form is answered only while it fits one answer's budget, and
    /// the page form answers the same names under the same budget: a listing whose size
    /// is the repository's size is the one thing an answer must not be, so a client that
    /// asks for it whole is refused and told to page instead of being sent it.
    #[test]
    fn a_listing_that_does_not_fit_one_answer_is_refused_whole() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        repo.intern("a symbol a listing names").unwrap();

        let whole = listing_with(&repo, None, ListingRequest::Whole, 1).unwrap();
        assert!(
            matches!(whole, ListingAnswer::TooLarge),
            "a listing larger than the budget was answered whole"
        );

        // The same listing, asked for one page at a time, is answered under the same
        // budget: a page always carries at least one name, and the cursor moves.
        let page = listing_with(&repo, None, ListingRequest::Page { after: None }, 1).unwrap();
        let ListingAnswer::Page(body) = page else {
            panic!("a page was not answered as one");
        };
        assert!(body.starts_with("commits/"), "{body:?}");
        assert!(body.contains("\nMORE commits/"), "{body:?}");
    }

    /// A push is committed in one place, and both transports reach it: the HTTP and
    /// stdio commands differ in what they decode, not in what they do. The test that
    /// pins the shared step is the value it builds - one ref update per ref the client
    /// asked for, refused when it names more than a push may carry.
    #[test]
    fn a_push_is_as_many_refs_as_the_client_named_and_no_more() {
        let zero = "0".repeat(64);
        let first = "1".repeat(64);
        let second = "2".repeat(64);
        let mut refs = RefUpdates::default();
        refs.line(&format!("main\t{zero}\t{first}\t0"));
        refs.line("not a ref line");
        // A non-zero expectation is the value the client last saw the ref at.
        refs.line(&format!("feature/x\t{first}\t{second}\t1"));
        let updates = refs.finish().unwrap();
        assert_eq!(updates.len(), 2, "{updates:?}");
        assert_eq!(updates[0].0, "refs/heads/main");
        assert_eq!(updates[0].1, None, "a zero expectation is no expectation");
        assert!(updates[1].1.is_some());
        assert!(updates[1].3, "the force flag was lost");

        let mut too_many = RefUpdates::default();
        let line = format!("main\t{zero}\t{first}\t0");
        for _ in 0..=MAX_REF_UPDATES {
            too_many.line(&line);
        }
        assert!(
            too_many.finish().is_err(),
            "a push carried more ref updates than one push may"
        );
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

    /// A stdio session is judged by the branch rule too: Foundry's agents push over SSH,
    /// and that is the transport the server used to leave unjudged, so a client that
    /// presents no admin identity must not be able to move `main` - while a session the
    /// process started as the admin moves the same refs, exactly like a request carrying
    /// the admin token.
    #[test]
    fn a_stdio_session_is_judged_by_the_same_branch_rule() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        repo.create_technical_system("app").unwrap();
        repo.add_all().unwrap();
        repo.commit_index("init", true).unwrap();
        // A commit on another branch, so the ref update below moves `main` onto a commit
        // the repository can serve: what refuses it is then the branch rule and nothing
        // else.
        repo.branch_create("feature").unwrap();
        repo.checkout("feature", false).unwrap();
        repo.create_technical_system("second").unwrap();
        repo.add_all().unwrap();
        repo.commit_index("second", true).unwrap();
        let tip = repo.ref_hash("refs/heads/feature").unwrap().unwrap();
        // The value the client last saw `main` at: the expectation a push carries.
        let base = repo.ref_hash("refs/heads/main").unwrap().unwrap();
        let refset = format!(
            "REFSET\nmain\t{}\t{}\t1\nEND\n",
            base.to_hex(),
            tip.to_hex()
        );

        let client = stdio_session(temp.path(), StdioIdentity::Client, &refset);
        assert!(
            client.contains("ERR protected branch main may only be moved by the admin"),
            "a client moved a protected branch over stdio: {client:?}"
        );

        let admin = stdio_session(temp.path(), StdioIdentity::Admin, &refset);
        assert_eq!(admin, "OK\n", "the admin was refused: {admin:?}");
        assert_eq!(
            repo.ref_hash("refs/heads/main").unwrap(),
            Some(tip),
            "the admin's push did not move the branch"
        );
    }

    /// One stdio session over a script, and the answer it wrote.
    fn stdio_session(root: &Path, identity: StdioIdentity, commands: &str) -> String {
        let options = ServerOptions::new(root);
        let mut input = BufReader::new(commands.as_bytes());
        let mut output = Vec::new();
        run_stdio(&options, identity, &mut input, &mut output).unwrap();
        String::from_utf8(output).unwrap()
    }

    /// The branch rule is a policy that has to be readable back, and one that cannot be
    /// mistyped into silence: a protected value that is not a branch name matches no
    /// branch and would protect nothing, so it is refused when the server starts instead
    /// of being carried along. What did take effect is what the startup line names -
    /// including the empty set (only a library caller can ask for it), which is a policy
    /// too and is named as such rather than looking like a default.
    #[test]
    fn a_protected_branch_rule_is_validated_and_named() {
        let default = ServerOptions::new("root");
        default.validate().unwrap();
        assert_eq!(default.protected_line(), "main");

        let misspelt = ServerOptions::new("root").protected(vec!["release branch".to_owned()]);
        let error = format!("{:#}", misspelt.validate().unwrap_err());
        assert!(
            error.contains("invalid protected branch name"),
            "a name that can never match a branch was accepted: {error}"
        );

        // `--protect release` protects `release` and no longer `main`: the set is the
        // flags', not the flags plus the default, and this is the value the server says.
        let replaced = ServerOptions::new("root").protected(vec!["release".to_owned()]);
        assert_eq!(replaced.protected_line(), "release");

        let nothing = ServerOptions::new("root").protected(Vec::new());
        nothing.validate().unwrap();
        assert_eq!(nothing.protected_line(), "none");
    }
}
