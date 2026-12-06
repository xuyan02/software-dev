//! The push sessions a server keeps: one staging area per client upload.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use arche_core::Repository;
use arche_core::protocol::valid_record_path;
use arche_core::repo::PUSH_SESSION_PREFIX;
use arche_core::util::Lease;

use crate::SpawnThread;
use crate::body::MAX_BUNDLE_BODY;

/// One push session: the staging area a client uploads records into before it
/// sends the refs that make them reachable.
///
/// The area is named here, and it is leased for as long as the session lives. Both
/// follow from what the area is: it is the place where the records of one upload wait,
/// so two uploads must not read or publish each other's files, and
/// [`Repository::sweep_incoming`] has to be able to tell an area whose owner is gone
/// from one that is still being written. The name is therefore also the session's own
/// ([`PushSessions::open`]): a client brings it back instead of choosing one, so no two
/// uploads can be given the same area to stage into.
///
/// A session is shared ([`Arc`]) because it outlives the request that addresses it: the
/// registry holds one reference for as long as the upload may go on, and a record write
/// takes another for the length of that write. The reference a write holds is what keeps
/// the area from being removed under it - the area goes when the last reference does
/// ([`Drop`]).
pub(crate) struct PushSession {
    repo: Repository,
    /// Name of the staging area under `.arche/incoming`.
    area: String,
    /// Held while the session exists; the kernel drops it with the process, which
    /// is what makes the area of a killed server collectable.
    _lease: Lease,
    /// What this upload has taken, and whether the area is still its own.
    ///
    /// One lock for both, because they are one answer: "may this record go in" is decided
    /// by whether the session has been given up, how much room is left and whether the
    /// upload is still live, and a record write that refreshed the deadline in one lock and
    /// checked the others in another could be answered past its own deadline.
    state: Mutex<SessionState>,
    /// Held by the record write in progress.
    ///
    /// Giving the session up - a publish, the idle deadline, a size it may not pass - waits
    /// for this, so a record that was answered `200` is in the area before the area is
    /// published or removed, and a record that arrives after the give-up is refused by
    /// [`PushSession::stage`] instead of landing in an area that is no longer this upload's.
    writing: Mutex<()>,
}

/// What one session has taken, and whether it is still an upload's.
struct SessionState {
    /// When the client last addressed the session.
    touched: Instant,
    /// Bytes this upload's writes put in the staging area.
    staged: u64,
    /// Set once the session is given up: no record lands in the area afterwards.
    given_up: bool,
}

impl PushSession {
    /// Open a session with a staging area of its own.
    pub(crate) fn open(repo: &Repository) -> Result<Arc<Self>> {
        // The area is named and checked free here, not by the caller: the registry
        // below opens sessions while holding its own lock, so a name that another
        // session already holds must be another name rather than a wait on that
        // session's lease.
        let (area, lease) = repo.lease_incoming_session(PUSH_SESSION_PREFIX)?;
        Ok(Arc::new(Self {
            repo: repo.clone(),
            area,
            _lease: lease,
            state: Mutex::new(SessionState {
                touched: Instant::now(),
                staged: 0,
                given_up: false,
            }),
            writing: Mutex::new(()),
        }))
    }

    /// The staging area this session publishes, as the name it is leased under.
    ///
    /// It is the session's name as well: the request that opened the session was answered
    /// with it, and every later request of that upload carries it.
    pub(crate) fn area(&self) -> &str {
        &self.area
    }

    /// Put one record into the area this session publishes.
    ///
    /// The record and the answer "this area is still this upload's" are one step: the write
    /// is made while the session is pinned ([`Self::writing`]), and a session that is given
    /// up while this waits for its turn answers [`SessionGivenUp`] instead of writing into a
    /// directory no later request of this upload will publish. An upload that would take
    /// more than [`PUSH_SESSION_BYTES`] is answered [`SessionFull`] and given up, so what it
    /// staged is not left on the disk until the idle deadline.
    pub(crate) fn stage(&self, relative: &str, bytes: &[u8]) -> Result<()> {
        let written = bytes.len() as u64;
        let _writing = guard(&self.writing);
        // What the area holds for this record now: a record staged a second time replaces
        // the first, and what this upload took is the bytes on the disk, not the bytes it
        // sent.
        let kept = self.staged_size(relative)?;
        let before = {
            let mut state = guard(&self.state);
            // The deadline moves with the record: a client that is uploading is addressing
            // its session, whatever else it sends.
            state.touched = Instant::now();
            if state.given_up {
                return Err(SessionGivenUp(self.area.clone()).into());
            }
            let wanted = state.staged.saturating_sub(kept).saturating_add(written);
            if wanted > PUSH_SESSION_BYTES {
                // The upload cannot go on within what one push may stage, so it is given up
                // here rather than holding the bytes it already wrote: what it staged is
                // removed with the session ([`PushSessions::stage`] takes the session out of
                // the registry), and the answer says why instead of leaving the client to
                // keep sending into a session that can never be published.
                state.given_up = true;
                return Err(SessionFull {
                    area: self.area.clone(),
                    staged: state.staged,
                    record: written,
                }
                .into());
            }
            let before = state.staged;
            state.staged = wanted;
            before
        };
        if let Err(error) = self.repo.stage_incoming(&self.area, relative, bytes) {
            // Nothing was written - the bytes go through a temporary file and a rename - so
            // the room this record asked for is given back, and only that: `before` is the
            // count this write found and not the count at large, because the pin taken above
            // is held for the whole of the write, so no other record of this upload can be
            // between the ask for the room and this answer. The bytes of a record this one
            // was replacing stay counted, as the failed write left that record in the area.
            guard(&self.state).staged = before;
            return Err(error);
        }
        Ok(())
    }

    /// Bytes the area holds for `relative` now.
    fn staged_size(&self, relative: &str) -> Result<u64> {
        // The name comes from a request or from a bundle, and this is the last place before
        // it becomes a path under `.arche`.
        if !valid_record_path(relative) {
            bail!("refusing to stage {relative}: not a record path");
        }
        let path = self.repo.incoming_path(&self.area)?.join(relative);
        match std::fs::metadata(&path) {
            Ok(metadata) => Ok(metadata.len()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(0),
            Err(error) => Err(error).with_context(|| format!("read {}", path.display())),
        }
    }

    /// Give the session up: no record lands in its area afterwards.
    ///
    /// A write that is already in the area is finished first, and it was answered `200`, so
    /// it is published with the rest of the upload - which is what makes "the area is this
    /// upload's" one answer for a request and for the record it wrote.
    fn give_up(&self) {
        guard(&self.state).given_up = true;
        // Nothing is written under the state's lock, so the write in flight is waited for
        // here: a record being put in the area right now belongs to this upload and has to
        // be in the area before it is published or removed.
        drop(guard(&self.writing));
    }

    /// Give the session up if it has not been addressed for `idle`, and say whether it is
    /// given up now.
    ///
    /// The deadline and the give-up are decided under [`SessionState`]'s lock, and a record
    /// write refreshes the deadline under the same lock before it writes: an upload that is
    /// being served is never given up in the middle of its record.
    fn give_up_if_idle(&self, idle: Duration) -> bool {
        {
            let mut state = guard(&self.state);
            if state.given_up {
                // Already going away: the request that gave it up waits for the record in
                // flight, and what this pass does is take it out of the registry.
                return true;
            }
            if state.touched.elapsed() < idle {
                return false;
            }
            state.given_up = true;
        }
        // A write in the area refreshed the deadline, so a session given up here has none -
        // the wait is what makes that a fact rather than an assumption.
        drop(guard(&self.writing));
        true
    }
}

impl Drop for PushSession {
    fn drop(&mut self) {
        // The session gives its area up itself, lease included. It is the last reference
        // that gets here, so no write is in flight: a write holds one for its length. A
        // session the process did not get to drop - a killed server - leaves the area and
        // the lease behind, and that pair is what `sweep_incoming` collects.
        let _ = self.repo.discard_incoming(&self.area);
    }
}

/// A lock of a session, with a poisoned one treated as usable.
///
/// The state holds nothing a panic would leave broken - a deadline, a count of bytes, and
/// whether a request may still write - and one request thread that panicked must not take
/// every later push of that session with it.
fn guard<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(|error| error.into_inner())
}

/// The answer to a record that arrived for a session this upload no longer holds.
///
/// The session was given up - it was published, it went past [`PUSH_SESSION_IDLE`], or it
/// took more than [`PUSH_SESSION_BYTES`] - so the record is refused rather than written into
/// an area no later request of this upload will publish. It is a type of its own because the
/// answer is decided by it: HTTP says the upload has to be started again, which is not the
/// same as "this name was never a session here".
#[derive(Debug)]
pub(crate) struct SessionGivenUp(String);

impl std::fmt::Display for SessionGivenUp {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "push session {:?} was given up; start a new upload",
            self.0
        )
    }
}

impl std::error::Error for SessionGivenUp {}

/// The answer to a record that would take one upload past what it may stage.
///
/// One upload is one session, so what keeps a session from filling the disk is the bytes it
/// may stage: [`PUSH_SESSION_BYTES`]. The answer names the three numbers a client needs to
/// see why this record is not accepted.
#[derive(Debug)]
pub(crate) struct SessionFull {
    area: String,
    /// Bytes this upload had staged when the record arrived.
    staged: u64,
    /// Bytes the refused record would add.
    record: u64,
}

impl std::fmt::Display for SessionFull {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "push session {:?} may stage at most {PUSH_SESSION_BYTES} bytes: it holds {}, and \
             this record is {} more",
            self.area, self.staged, self.record
        )
    }
}

impl std::error::Error for SessionFull {}

/// How many push sessions one server process keeps open at the same time.
pub(crate) const MAX_PUSH_SESSIONS: usize = 256;

/// The answer to an upload that asked for a session while the process already stages
/// [`MAX_PUSH_SESSIONS`] of them.
///
/// It is a type of its own because the answer is decided by it: the table being full is a
/// state of this process and not a mistake in the request - the request carries no name and
/// nothing else that could be wrong, and the state ends by itself when an upload is
/// published or given up after [`PUSH_SESSION_IDLE`]. A client that reads it as "your
/// request is wrong" would never come back, so HTTP answers it "not now, try again"
/// (`503 Service Unavailable`) rather than `400`, and not `500` either - this server is
/// working, it is serving what it may stage.
///
/// The table is the registry's, so [`PushSessions::open`] is the only thing that answers
/// this: `POST /push-session` is the request it refuses, while a bundle push stages in a
/// session of its own that is published and given up within its request and never enters
/// the table ([`PushSession::open`]).
#[derive(Debug)]
pub(crate) struct TooManySessions;

impl std::fmt::Display for TooManySessions {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "too many push sessions: this server stages at most {MAX_PUSH_SESSIONS} uploads at \
             once, and one is given back when an upload is published or goes idle; try again"
        )
    }
}

impl std::error::Error for TooManySessions {}

/// How long a push session may stay idle before the server gives it up.
///
/// A client that stops sending without ever publishing leaves its records in the
/// area it opened; without an upper bound one inactive client at a time could hold
/// a copy of them for the life of the process. The session is dropped when it has
/// not been addressed for this long, and the area goes with it, so the sweep sees
/// the same garbage it collects after a kill.
pub(crate) const PUSH_SESSION_IDLE: Duration = Duration::from_secs(600);

/// How often a server looks for sessions past [`PUSH_SESSION_IDLE`].
///
/// The timeout is a promise about time, so it cannot be kept by the next request:
/// a client that stops sending never makes one, and a server that hosts a
/// repository nobody pushes to would keep the abandoned area - and the lease that
/// makes `sweep_incoming` skip it - until it restarts. The registry therefore
/// reaps on a timer of its own, and every request also expires on the way through
/// so a session is never served after its deadline.
pub(crate) const PUSH_SESSION_REAP_INTERVAL: Duration = Duration::from_secs(60);

/// Most bytes one push session may stage.
///
/// [`MAX_PUSH_SESSIONS`] bounds how many uploads the process stages at once and
/// [`PUSH_SESSION_IDLE`] how long one may go unaddressed, but neither bounds what one
/// upload may write: a client that keeps sending records is addressing its session, so the
/// idle deadline never runs out on it, and every request it makes is bounded on its own
/// ([`crate::body::Body::Record`], [`crate::body::Body::Pack`]) while the area it is filling
/// is not. A session is one upload, so the bound belongs to it: what one push may carry is
/// [`MAX_BUNDLE_BODY`], and a session may stage that much however its records arrive - a
/// push whose records came one at a time may not claim more disk than the same push sent as
/// one bundle.
///
/// The process's own stake in this is [`MAX_PUSH_SESSIONS`] times this number, which is why
/// the two are stated together: 256 uploads of 128 MiB each is 32 GiB of `.arche` - the disk
/// Foundry shares with its control plane - and not an unbounded amount of it.
///
/// The bound is kept by [`PushSession::stage`], which is where a record becomes bytes in the
/// area, and a session that reaches it is given up: an upload that cannot be published can
/// only be refused, and refusing it while keeping its bytes would leave the disk full of an
/// upload nobody will finish.
pub(crate) const PUSH_SESSION_BYTES: u64 = MAX_BUNDLE_BODY as u64;

/// Longest name a request may carry for a push session.
///
/// The name is the server's ([`PushSessions::open`]) and a request only carries it back, so
/// this bounds what a request can say rather than what a client may choose: a name longer
/// than this is not one this server answered.
pub(crate) const MAX_SESSION_NAME: usize = 200;

/// The push sessions of one server process, by the name the server gave each of them.
///
/// An HTTP push spans requests, so the lease that keeps a sweep off an area has to
/// outlive the request that opened it: the session lives here until the refs
/// request publishes it or it has been idle for [`PUSH_SESSION_IDLE`]. The last of
/// those is kept by this type on its own: the map is shared with a reaper thread, so
/// an area a client abandoned is given up after its deadline whether or not another
/// request ever arrives.
///
/// A session has one name, and it is the server's: [`Self::open`] names it, and every
/// later request of that upload is answered only when it carries that name. A name a
/// client chose cannot do this work - two uploads that picked the same name would be
/// one entry here, one area on disk, and one publish of both their records - so no
/// request ever brings a name in ([`Self::stage`], [`Self::take`]).
pub(crate) struct PushSessions {
    sessions: SharedSessions,
    /// How long a session may go unaddressed.
    ///
    /// A field only so a test can observe the reaping; every server holds
    /// [`PUSH_SESSION_IDLE`].
    idle: Duration,
}

/// The session map, shared with the reaper thread that opens it up.
pub(crate) type SharedSessions = Arc<Mutex<HashMap<SessionKey, Arc<PushSession>>>>;

/// The map itself, with a poisoned lock treated as a usable one.
///
/// The map holds no invariant a panic would leave broken, and a session is only a
/// staging area plus a lease: a request thread that panicked must not take every
/// later push with it.
pub(crate) fn sessions_guard(
    sessions: &Mutex<HashMap<SessionKey, Arc<PushSession>>>,
) -> MutexGuard<'_, HashMap<SessionKey, Arc<PushSession>>> {
    sessions.lock().unwrap_or_else(|error| error.into_inner())
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct SessionKey {
    /// The repository of the root the session stages for.
    repo: PathBuf,
    /// The name the server gave the session - the one its area is leased under; a key,
    /// never a path a request may build.
    name: String,
}

/// A name a request carried that is not one this server hands out.
///
/// The name is the server's ([`PushSessions::open`]) and a request only carries it back, so
/// what is refused here is a name that was never a session here at all: one that is empty,
/// longer than [`MAX_SESSION_NAME`], or holds a control character. It is a type because a
/// caller that answers requests has to tell it from the server failing to stage the record -
/// a name that cannot be one of this server's is the request's own answer (`400`), a staging
/// area that cannot be written is `500` ([`crate::routes`]).
#[derive(Debug)]
pub(crate) struct InvalidSessionName(String);

impl std::fmt::Display for InvalidSessionName {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "invalid push session name {:?}", self.0)
    }
}

impl std::error::Error for InvalidSessionName {}

impl SessionKey {
    /// The key of a session name a request carried, or the name this server never answered.
    ///
    /// The name is the server's ([`PushSessions::open`]) and a request only carries it back,
    /// so what is refused here is a name that was never one of this server's: empty, longer
    /// than [`MAX_SESSION_NAME`], or holding a control character, all of them
    /// [`InvalidSessionName`]. That is the request's own answer - `400`, a name it must not
    /// send again - and not the server failing to stage a record, which is `500`: the
    /// registry is only asked whether it holds this name, and a name no session of this
    /// server can have is judged here, where it would become a lookup key.
    pub(crate) fn new(repo: &Repository, name: &str) -> Result<Self> {
        if name.is_empty() || name.len() > MAX_SESSION_NAME || name.chars().any(char::is_control) {
            return Err(InvalidSessionName(name.to_owned()).into());
        }
        Ok(Self {
            repo: repo.dir().to_path_buf(),
            name: name.to_owned(),
        })
    }
}

/// The error a request that names a session this server did not open is answered with.
///
/// The session exists only if the server opened it and answered its name: a client that made
/// a name up, and one whose session was given up after [`PUSH_SESSION_IDLE`], have no area
/// here, and a push that went on would publish nothing and move refs to records it never
/// sent.
///
/// It is a type because a caller that answers requests has to tell it from the server failing
/// to stage a record: a name this server never answered is the request's own answer (`400`),
/// while a staging area that cannot be written is `500` - the split [`SessionFull`] and
/// [`TooManySessions`] give the other two, decided by type and not by text.
#[derive(Debug)]
pub(crate) struct NoSuchSession(String);

impl std::fmt::Display for NoSuchSession {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "no push session {:?}: a session is opened by the server, and the name it answers is \
             the one to send",
            self.0
        )
    }
}

impl std::error::Error for NoSuchSession {}

fn no_such_session(key: &SessionKey) -> anyhow::Error {
    NoSuchSession(key.name.clone()).into()
}

impl Default for PushSessions {
    fn default() -> Self {
        Self::with_idle(PUSH_SESSION_IDLE)
    }
}

impl PushSessions {
    /// A registry that gives a session up once it has been idle for `idle`.
    ///
    /// The reaper is started here, and a thread that cannot be made does not fail this: the
    /// sessions that go idle are given up on the next request path instead ([`Self::open`],
    /// [`Self::stage`] and [`Self::take`] all run [`Self::expire`]), so the registry is
    /// whole without its timer. Panicking instead ended the process - `thread::spawn` is
    /// `Builder::new().spawn(..).expect(..)` - over a cleanup timer nobody waits for.
    pub(crate) fn with_idle(idle: Duration) -> Self {
        Self::with_idle_and_spawn(idle, &mut crate::spawn_thread)
    }

    /// [`Self::with_idle`] with the way a thread is started named, so a test can drive the
    /// registry a reaper that could not start leaves behind.
    pub(crate) fn with_idle_and_spawn(idle: Duration, spawn: &mut SpawnThread) -> Self {
        let sessions: SharedSessions = Arc::new(Mutex::new(HashMap::new()));
        Self::spawn_reaper(Arc::downgrade(&sessions), idle, spawn);
        Self { sessions, idle }
    }

    /// Give up idle sessions on a timer, not on the next request.
    ///
    /// The reaper holds a [`Weak`] reference and ends with the registry: a server
    /// that is dropped - or a test that made one - leaves nothing running.
    ///
    /// A thread that cannot be started is logged and returns: the timer is an optimisation
    /// of [`Self::expire`], which the request paths run anyway.
    pub(crate) fn spawn_reaper(
        sessions: Weak<Mutex<HashMap<SessionKey, Arc<PushSession>>>>,
        idle: Duration,
        spawn: &mut SpawnThread,
    ) {
        let interval = (idle / 10).clamp(Duration::from_millis(1), PUSH_SESSION_REAP_INTERVAL);
        let spawned = spawn(
            Box::new(move || {
                loop {
                    thread::sleep(interval);
                    // Upgrading lasts for one pass: once every owner is gone the map
                    // is dropped and this returns `None` on the next turn.
                    let Some(sessions) = sessions.upgrade() else {
                        return;
                    };
                    let expired = {
                        let mut sessions = sessions_guard(&sessions);
                        Self::expire(&mut sessions, idle)
                    };
                    // The areas of those sessions are removed here, with the registry's lock
                    // released: one abandoned upload must not hold up every push of the process
                    // while its records are deleted.
                    drop(expired);
                }
            }),
            "arche-push-session-reaper",
        );
        if let Err(error) = spawned {
            eprintln!(
                "arche-server: no thread for the push-session reaper ({error}); an idle \
                 session is given up on the next request instead"
            );
        }
    }

    /// Open a session for one upload and answer the name it is addressed by.
    ///
    /// The name is the server's, and this is the one place it is handed out: the session
    /// names and leases its own staging area ([`PushSession::open`]), and the area's name is
    /// what every later request of this upload carries. A name a client chose would make two
    /// uploads that picked the same one a single session here - one area holding both their
    /// records and one publish of them - which is the state [`PushSession`] rules out.
    ///
    /// Sessions past their deadline are given up here too, and the areas they hold are
    /// removed after the registry's lock is released ([`Self::expire`]).
    ///
    /// An upload that arrives while [`MAX_PUSH_SESSIONS`] are already staged is answered
    /// [`TooManySessions`]: the table is full now and the state ends when one of them is
    /// published or goes idle, so the answer a transport gives is "try again", not "your
    /// request is wrong". This is the only place the table is asked, so `POST /push-session`
    /// is the route that answer belongs to; a bundle push opens its own session
    /// ([`PushSession::open`]) and holds no row here.
    pub(crate) fn open(&self, repo: &Repository) -> Result<String> {
        // The area is made outside the registry's lock. This lock is not one repository's:
        // it is the push registry of every repository in the process, and every
        // `POST /push-session`, `PUT files?push=` and `PUT refs?push=` takes it
        // ([`Self::open`], [`Self::stage`], [`Self::take`]). Leasing the name and making the
        // directory are the disk's work - a full disk, a read-only remount or a slow network
        // filesystem would otherwise make every push in the process queue for as long as the
        // disk takes, with nothing in the log pointing at it. What the lock protects is the
        // map: the check that the table is not full and the insert.
        let session = PushSession::open(repo)?;
        let name = session.area().to_owned();
        let key = SessionKey::new(repo, &name)?;
        let mut sessions = self.lock();
        let expired = Self::expire(&mut sessions, self.idle);
        let answer = if sessions.len() >= MAX_PUSH_SESSIONS {
            // The area made above is dropped with `session`: an upload answered "try again"
            // leaves nothing staged ([`PushSession`]'s `Drop` gives the area back).
            Err(TooManySessions.into())
        } else {
            sessions.insert(key, session);
            Ok(name)
        };
        // Dropping a session deletes the whole staging area it holds, so the sessions given
        // up above go after the lock, not under it.
        drop(sessions);
        drop(expired);
        answer
    }

    /// Put one record into the session `name`, for a request that names one this server
    /// opened.
    ///
    /// Writing and owning the area are one step: the session is taken from the registry and
    /// pinned for the length of the write ([`PushSession::stage`]), so a write cannot land in
    /// an area that a `PUT refs` of the same upload has already published or that the idle
    /// deadline has given up - the two would answer a record `200` and then drop it, leaving
    /// the client to report a commit the server never stored.
    ///
    /// A session that the record took past [`PUSH_SESSION_BYTES`] is given up here, after
    /// the registry's lock is released: the upload cannot be published, so what it staged is
    /// removed now rather than at its deadline.
    ///
    /// A name this server did not open is refused ([`Self::take`] says why), and sessions
    /// past their deadline are given up here too ([`Self::expire`]).
    pub(crate) fn stage(
        &self,
        repo: &Repository,
        name: &str,
        relative: &str,
        bytes: &[u8],
    ) -> Result<()> {
        let key = SessionKey::new(repo, name)?;
        let session = self.session(&key)?;
        match session.stage(relative, bytes) {
            Ok(()) => Ok(()),
            Err(error) => {
                if error.downcast_ref::<SessionFull>().is_some() {
                    // One upload may stage only so much, and this one cannot be published:
                    // giving the session up removes what it wrote instead of keeping it
                    // until [`PUSH_SESSION_IDLE`].
                    self.give_up(&key);
                }
                Err(error)
            }
        }
    }

    /// The session `key`, or the answer that this server does not hold it.
    ///
    /// Sessions past their deadline are given up here too, and the areas they hold are
    /// removed after the registry's lock is released ([`Self::expire`]).
    fn session(&self, key: &SessionKey) -> Result<Arc<PushSession>> {
        let mut sessions = self.lock();
        let expired = Self::expire(&mut sessions, self.idle);
        let session = sessions.get(key).cloned();
        drop(sessions);
        drop(expired);
        session.ok_or_else(|| no_such_session(key))
    }

    /// Take the session `key` out of the registry and give it up.
    ///
    /// The area is removed when the session's last reference is dropped, which is what a
    /// caller does with the session it was answered - after the registry's lock, so a whole
    /// upload's records are never deleted under it ([`Self::expire`]).
    fn give_up(&self, key: &SessionKey) {
        let removed = {
            let mut sessions = self.lock();
            sessions.remove(key)
        };
        if let Some(session) = &removed {
            session.give_up();
        }
        drop(removed);
    }

    /// Take the session `name` out, so the caller can publish what it staged.
    ///
    /// Taking it out is what gives the area up: a publish has already moved every record,
    /// and a caller that fails before publishing leaves the records for the sweep instead of
    /// making them reachable. The session is given up before it is answered, so a record
    /// write of the same upload that is in flight is finished (and published) and one that
    /// arrives afterwards is refused instead of landing in an area this request has taken
    /// ([`PushSession::stage`]). Sessions past their deadline are given up here too, so a
    /// request that only carries the refs of an abandoned upload still collects it instead
    /// of publishing it - and their areas are removed after this registry's lock is
    /// released ([`Self::expire`]).
    ///
    /// A name this server did not open is refused, as in [`Self::stage`]: the records of
    /// the upload it names are not in an area this server holds, so there is nothing to
    /// publish and a push that went on would move refs to records it never received.
    pub(crate) fn take(&self, repo: &Repository, name: &str) -> Result<Arc<PushSession>> {
        let key = SessionKey::new(repo, name)?;
        let mut sessions = self.lock();
        let expired = Self::expire(&mut sessions, self.idle);
        let taken = sessions.remove(&key);
        // The areas of the sessions given up above are removed after the lock, as in
        // [`Self::stage`].
        drop(sessions);
        drop(expired);
        let session = taken.ok_or_else(|| no_such_session(&key))?;
        session.give_up();
        Ok(session)
    }

    /// Give up the sessions that have not been addressed for `idle`, for the caller to
    /// drop once it has released the registry's lock.
    ///
    /// Dropping a session deletes the staging area it holds ([`PushSession`]'s `Drop`), and
    /// that area is a whole abandoned upload - every record one client staged, up to
    /// [`PUSH_SESSION_BYTES`] - while the map is the lock every push request of the process
    /// shares, for every repository under the server's root. Removing an area under it
    /// would make every `PUT files?push=` and `PUT refs?push=` wait for a deletion whose
    /// size it has nothing to do with, and a `PUT refs` that only publishes its own session
    /// would pay for somebody else's. So the sessions past their deadline are given up here,
    /// which is the session's own answer rather than an area to delete, and the caller drops
    /// them after the guard is gone.
    pub(crate) fn expire(
        sessions: &mut HashMap<SessionKey, Arc<PushSession>>,
        idle: Duration,
    ) -> Vec<Arc<PushSession>> {
        // The keys first, because `retain` cannot hand back what it drops; the second pass
        // removes exactly the sessions the first one found.
        let expired: Vec<SessionKey> = sessions
            .iter()
            .filter(|(_, session)| session.give_up_if_idle(idle))
            .map(|(key, _)| key.clone())
            .collect();
        expired
            .into_iter()
            .filter_map(|key| sessions.remove(&key))
            .collect()
    }

    /// The registry's map, under the one lock every push request of the process shares.
    ///
    /// The lock is [`sessions_guard`], so a request thread that panicked while holding it
    /// leaves a map this one still uses: the map holds no invariant a panic would break, and
    /// a session is only a staging area plus a lease. What the caller does under the lock is
    /// the map's work - looking a session up, taking it out, checking that the table is not
    /// full - and never the disk's: the areas are leased, written and removed outside it
    /// ([`Self::open`], [`Self::expire`]).
    pub(crate) fn lock(&self) -> MutexGuard<'_, HashMap<SessionKey, Arc<PushSession>>> {
        sessions_guard(&self.sessions)
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use tempfile::TempDir;

    use super::*;

    /// Giving up a session deletes the staging area it holds, and that area is a whole
    /// abandoned upload. The registry is the lock every push request of the process shares,
    /// for every repository under its root, so the removal must happen after it is
    /// released: `expire` therefore hands the sessions to its caller instead of dropping
    /// them. The test holds the lock across `expire`, and the area is still there until what
    /// `expire` returned is dropped.
    #[test]
    fn an_expired_sessions_area_is_removed_after_the_registry_lock_is_released() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        // A reaper that stays out of the test: the deadline is passed by hand.
        let sessions = PushSessions::with_idle(Duration::from_secs(3600));
        let area = sessions.open(&repo).unwrap();
        sessions
            .stage(&repo, &area, "symbols/aa/bb/cc", b"symbol")
            .unwrap();
        let path = repo.incoming_path(&area).unwrap();
        let key = SessionKey::new(&repo, &area).unwrap();

        let mut guard = sessions.lock();
        // The deadline passes by hand: this session is taken to have been addressed a while
        // ago, and the pass below is asked with a deadline it is past.
        guard.get(&key).unwrap().state.lock().unwrap().touched =
            Instant::now() - Duration::from_secs(1);
        let expired = PushSessions::expire(&mut guard, Duration::from_millis(1));
        assert_eq!(expired.len(), 1, "the expired session was kept");
        assert!(
            !guard.contains_key(&key),
            "the expired session was left in the registry"
        );
        assert!(
            path.is_dir(),
            "the area of an expired session was deleted while the registry was locked"
        );
        drop(guard);
        drop(expired);
        assert!(!path.exists(), "the area of the expired session was kept");
    }

    /// A record write and the answer "this area is still this upload's" are one step: a
    /// session that is given up while a write waits for its turn refuses it, instead of
    /// writing the record into a directory that is no longer this upload's - where it would
    /// keep the bytes of a record the publish has already passed and no later request would
    /// publish, while the client was answered `200`.
    ///
    /// The two steps a request takes - the session it is answered with, and the record it
    /// writes - are separated here the way two concurrent requests of one upload separate
    /// them: the handle is taken first, the `PUT refs` of the same upload takes the session
    /// out next, and only then is the record written.
    #[test]
    fn a_record_write_that_lost_its_session_lands_nowhere() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let sessions = PushSessions::with_idle(Duration::from_secs(3600));
        let name = sessions.open(&repo).unwrap();
        let key = SessionKey::new(&repo, &name).unwrap();
        let session = sessions.lock().get(&key).cloned().unwrap();
        // A record this upload already staged, so the area is one there is something to
        // write into.
        let kept = "symbols/11/22/1122";
        session.stage(kept, b"symbol").unwrap();
        // The refs request of the same upload publishes what the area holds and gives the
        // session up.
        let taken = sessions.take(&repo, &name).unwrap();
        assert!(sessions.take(&repo, &name).is_err());
        let relative = "symbols/aa/bb/cc";
        let error = session.stage(relative, b"symbol").unwrap_err();
        assert!(
            error.downcast_ref::<SessionGivenUp>().is_some(),
            "a record was taken for a session that is gone: {error:#}"
        );
        let area = repo.incoming_path(&name).unwrap();
        assert!(
            area.join(kept).is_file(),
            "the taken session gave its area up before the caller published it"
        );
        assert!(
            !area.join(relative).exists(),
            "a record was written into an area this upload has given up"
        );
        drop(taken);
        drop(session);
        assert!(!area.exists(), "the area of the given-up session was kept");
    }

    /// A write that does not land gives back its own room and nothing else: the bytes the
    /// upload staged before it stay counted, and so do the bytes of the record it was
    /// replacing, which the failed write left in the area. Giving back the bytes the record
    /// carried instead would count a replaced record twice, and giving back a count that is
    /// not this write's would take an addition of the same upload with it - which is the
    /// bound [`PUSH_SESSION_BYTES`] puts on one upload's disk either way.
    #[test]
    fn a_record_that_does_not_land_gives_back_only_its_own_room() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let sessions = PushSessions::with_idle(Duration::from_secs(3600));
        let name = sessions.open(&repo).unwrap();
        let key = SessionKey::new(&repo, &name).unwrap();
        let staged = || {
            sessions
                .lock()
                .get(&key)
                .cloned()
                .unwrap()
                .state
                .lock()
                .unwrap()
                .staged
        };

        let held = "symbols/11/22/1122";
        let replaced = "symbols/33/44/3344";
        sessions.stage(&repo, &name, held, b"symbol").unwrap();
        sessions
            .stage(&repo, &name, replaced, b"a record of ten")
            .unwrap();
        assert_eq!(staged(), 6 + 15, "what the upload staged was not counted");

        // The temporary every record write goes through cannot be made, so this write fails
        // after the room for it was asked for - and it is the record staged above that it
        // was replacing, with fewer bytes than the record holds.
        let tmp = repo.dir().join("tmp");
        std::fs::remove_dir_all(&tmp).unwrap();
        std::fs::write(&tmp, b"").unwrap();
        let error = sessions.stage(&repo, &name, replaced, b"3").unwrap_err();
        assert!(
            error.downcast_ref::<SessionFull>().is_none(),
            "a write that failed was read as an upload past its bound: {error:#}"
        );
        assert_eq!(
            staged(),
            6 + 15,
            "a record that did not land took the room of another with it"
        );
    }

    /// One upload may stage what one push may carry, and no more: a client that keeps
    /// sending records addresses its session every time, so the idle deadline never runs out
    /// on it, and the per-request bounds are per request - the session is what bounds the
    /// bytes on the disk.
    #[test]
    fn an_upload_that_would_take_more_than_one_push_is_given_up() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let sessions = PushSessions::with_idle(Duration::from_secs(3600));
        let name = sessions.open(&repo).unwrap();
        // Something the upload already staged, so the area it holds is one that has to be
        // given up with the session.
        let held = "symbols/ab/cd/".to_owned() + &"ab".repeat(32);
        sessions.stage(&repo, &name, &held, b"symbol").unwrap();
        assert!(repo.incoming_path(&name).unwrap().is_dir());
        // The state is passed by hand - the bound is [`PUSH_SESSION_BYTES`], and staging that
        // many bytes in a test would be the disk this bounds.
        {
            let session = sessions
                .lock()
                .get(&SessionKey::new(&repo, &name).unwrap())
                .cloned()
                .unwrap();
            session.state.lock().unwrap().staged = PUSH_SESSION_BYTES;
        }
        let relative = "objects/ab/cd/".to_owned() + &"ab".repeat(32);
        let error = sessions
            .stage(&repo, &name, &relative, b"one record too many")
            .unwrap_err();
        assert!(
            error.downcast_ref::<SessionFull>().is_some(),
            "an upload past what one session may stage was accepted: {error:#}"
        );
        assert!(
            error.to_string().contains(&PUSH_SESSION_BYTES.to_string()),
            "the answer does not name the bound: {error}"
        );
        // The session is given up with the refusal, so what it staged does not wait for the
        // idle deadline and no later request of it publishes.
        assert!(
            sessions.take(&repo, &name).is_err(),
            "a session past its bound was still in the registry"
        );
        assert!(
            !repo.incoming_path(&name).unwrap().exists(),
            "the area of the given-up session was kept"
        );
    }

    /// A session a client stopped addressing has to be given up by the server on
    /// its own: the client that abandoned it never makes another request, so an
    /// expiry that only runs when a request arrives keeps the area - and the lease
    /// that tells a sweep its owner is still there - for the life of the process.
    #[test]
    fn a_session_past_its_deadline_is_given_up_without_another_request() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let sessions = PushSessions::with_idle(Duration::from_millis(50));

        let area = sessions.open(&repo).unwrap();
        sessions
            .stage(&repo, &area, "symbols/aa/bb/cc", b"symbol")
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
    /// being unaddressed, not about existing. A record write is what addresses a session
    /// ([`PushSessions::stage`]), so it is the request that keeps the area - and it is also
    /// where the record lands, in the same step.
    #[test]
    fn a_session_that_is_still_addressed_keeps_its_area() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let sessions = PushSessions::with_idle(Duration::from_millis(50));

        let name = sessions.open(&repo).unwrap();
        let area = repo.incoming_path(&name).unwrap();
        let relative = "symbols/aa/bb/cc";
        for _ in 0..10 {
            thread::sleep(Duration::from_millis(20));
            sessions.stage(&repo, &name, relative, b"symbol").unwrap();
            assert!(
                area.join(relative).is_file(),
                "the area of a session that is being addressed was reaped"
            );
        }
        assert_eq!(sessions.lock().len(), 1);
    }

    /// Two uploads never share a staging area, and the server is what keeps them apart: every
    /// session is opened by [`PushSessions::open`], its area is named and leased there, and a
    /// request can only address a name it was answered. A name a client sent would make the two
    /// one session - one area holding both their records, one `PUT refs` publishing what the
    /// other upload was still writing - which is what the rule "the area is the session's, not
    /// the client's" forbids.
    #[test]
    fn two_uploads_do_not_share_a_staging_area() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let sessions = PushSessions::with_idle(Duration::from_secs(3600));

        let first = sessions.open(&repo).unwrap();
        let second = sessions.open(&repo).unwrap();
        assert_ne!(
            first, second,
            "two uploads were given one name, so one area"
        );
        assert_ne!(
            repo.incoming_path(&first).unwrap(),
            repo.incoming_path(&second).unwrap(),
            "two uploads stage into one directory"
        );
        assert_eq!(sessions.lock().len(), 2);

        // A name this server never answered is not a session, and it is not opened here: a
        // request cannot bring in the name of the area it stages into.
        let error = sessions
            .stage(&repo, "session-1", "symbols/aa/bb/cc", b"symbol")
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("no push session"),
            "{error:#}"
        );
        assert!(
            sessions.take(&repo, "session-1").is_err(),
            "a name this server never answered was taken as a session"
        );
        assert_eq!(sessions.lock().len(), 2);
    }

    /// A registry whose reaper could not start is still a registry: the timer is an
    /// optimisation of the expiry the request paths run themselves, and `thread::spawn`
    /// panics when it cannot start a thread - which used to make the server fail to start
    /// (`serve_with_listener` returned an error) over a cleanup timer nobody waits for.
    /// The session is given up by the next request path here, and its area - a whole
    /// abandoned upload - is removed.
    #[test]
    fn a_registry_without_a_reaper_gives_an_idle_session_up_on_the_request_path() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        // A process with no thread to spare: the reaper is asked for and not given one.
        let mut no_thread = |_: Box<dyn FnOnce() + Send>, _: &str| {
            Err(std::io::Error::other("no thread could be started"))
        };
        let sessions = PushSessions::with_idle_and_spawn(Duration::from_millis(1), &mut no_thread);
        let area = sessions.open(&repo).unwrap();
        sessions
            .stage(&repo, &area, "symbols/aa/bb/cc", b"symbol")
            .unwrap();
        let path = repo.incoming_path(&area).unwrap();
        let key = SessionKey::new(&repo, &area).unwrap();
        // The deadline passes by hand: the session is taken to have been addressed a while
        // ago, and the next `open` is the request path that has to give it up.
        sessions
            .lock()
            .get(&key)
            .unwrap()
            .state
            .lock()
            .unwrap()
            .touched = Instant::now() - Duration::from_secs(1);
        let second = sessions.open(&repo).unwrap();
        assert!(
            !sessions.lock().contains_key(&key),
            "an idle session was kept by a registry whose reaper could not start"
        );
        assert!(
            !path.exists(),
            "the area of an idle session was kept by a registry whose reaper could not start"
        );
        drop(second);
    }
}
