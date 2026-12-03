//! The push sessions a server keeps: one staging area per client upload.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};

use arche_core::Repository;
use arche_core::repo::PUSH_SESSION_PREFIX;
use arche_core::util::Lease;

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
pub(crate) struct PushSession {
    repo: Repository,
    /// Name of the staging area under `.arche/incoming`.
    area: String,
    /// Held while the session exists; the kernel drops it with the process, which
    /// is what makes the area of a killed server collectable.
    _lease: Lease,
    /// When the client last addressed the session.
    touched: Instant,
}

impl PushSession {
    /// Open a session with a staging area of its own.
    pub(crate) fn open(repo: &Repository) -> Result<Self> {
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

    /// The staging area this session publishes, as the name it is leased under.
    ///
    /// It is the session's name as well: the request that opened the session was answered
    /// with it, and every later request of that upload carries it.
    pub(crate) fn area(&self) -> &str {
        &self.area
    }

    /// Put one record into the area this session publishes.
    pub(crate) fn stage(&self, relative: &str, bytes: &[u8]) -> Result<()> {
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
pub(crate) const MAX_PUSH_SESSIONS: usize = 256;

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
/// request ever brings a name in ([`Self::area`], [`Self::take`]).
pub(crate) struct PushSessions {
    sessions: SharedSessions,
    /// How long a session may go unaddressed.
    ///
    /// A field only so a test can observe the reaping; every server holds
    /// [`PUSH_SESSION_IDLE`].
    idle: Duration,
}

/// The session map, shared with the reaper thread that opens it up.
pub(crate) type SharedSessions = Arc<Mutex<HashMap<SessionKey, PushSession>>>;

/// The map itself, with a poisoned lock treated as a usable one.
///
/// The map holds no invariant a panic would leave broken, and a session is only a
/// staging area plus a lease: a request thread that panicked must not take every
/// later push with it.
pub(crate) fn sessions_guard(
    sessions: &Mutex<HashMap<SessionKey, PushSession>>,
) -> MutexGuard<'_, HashMap<SessionKey, PushSession>> {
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

impl SessionKey {
    pub(crate) fn new(repo: &Repository, name: &str) -> Result<Self> {
        if name.is_empty() || name.len() > MAX_SESSION_NAME || name.chars().any(char::is_control) {
            bail!("invalid push session name {name:?}");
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
fn no_such_session(key: &SessionKey) -> anyhow::Error {
    anyhow::anyhow!(
        "no push session {:?}: a session is opened by the server, and the name it answers is \
         the one to send",
        key.name
    )
}

impl Default for PushSessions {
    fn default() -> Self {
        Self::with_idle(PUSH_SESSION_IDLE)
    }
}

impl PushSessions {
    /// A registry that gives a session up once it has been idle for `idle`.
    pub(crate) fn with_idle(idle: Duration) -> Self {
        let sessions: SharedSessions = Arc::new(Mutex::new(HashMap::new()));
        Self::spawn_reaper(Arc::downgrade(&sessions), idle);
        Self { sessions, idle }
    }

    /// Give up idle sessions on a timer, not on the next request.
    ///
    /// The reaper holds a [`Weak`] reference and ends with the registry: a server
    /// that is dropped - or a test that made one - leaves nothing running.
    pub(crate) fn spawn_reaper(
        sessions: Weak<Mutex<HashMap<SessionKey, PushSession>>>,
        idle: Duration,
    ) {
        let interval = (idle / 10).clamp(Duration::from_millis(1), PUSH_SESSION_REAP_INTERVAL);
        thread::spawn(move || {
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
        });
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
    pub(crate) fn open(&self, repo: &Repository) -> Result<String> {
        let mut sessions = self.lock();
        let expired = Self::expire(&mut sessions, self.idle);
        let answer = Self::open_into(&mut sessions, repo);
        // Dropping a session deletes the whole staging area it holds, so the sessions given
        // up above go after the lock, not under it.
        drop(sessions);
        drop(expired);
        answer
    }

    /// The area of the session `name`, for a request that names one this server opened.
    ///
    /// A name it did not open is refused: the answer is the session the request named, and
    /// there is none - a client that made one up, or one whose session was given up after
    /// [`PUSH_SESSION_IDLE`], has no area to stage into. Opening one under the name a request
    /// brought would be exactly the client-named session [`Self::open`] rules out.
    ///
    /// Sessions past their deadline are given up here too, and the areas they hold are
    /// removed after the registry's lock is released ([`Self::expire`]).
    pub(crate) fn area(&self, repo: &Repository, name: &str) -> Result<String> {
        let key = SessionKey::new(repo, name)?;
        let mut sessions = self.lock();
        let expired = Self::expire(&mut sessions, self.idle);
        let answer = Self::area_of(&mut sessions, &key);
        drop(sessions);
        drop(expired);
        answer
    }

    /// The area of `key`.
    ///
    /// The caller holds the registry's lock and has already given up the expired sessions:
    /// this neither expires nor drops one, so what it does stays inside the lock for as long
    /// as a look takes.
    fn area_of(
        sessions: &mut HashMap<SessionKey, PushSession>,
        key: &SessionKey,
    ) -> Result<String> {
        let Some(session) = sessions.get_mut(key) else {
            return Err(no_such_session(key));
        };
        session.touched = Instant::now();
        Ok(session.area.clone())
    }

    /// Open a session and register it under the name it gave its own area.
    ///
    /// The caller holds the registry's lock, as in [`Self::area_of`].
    fn open_into(
        sessions: &mut HashMap<SessionKey, PushSession>,
        repo: &Repository,
    ) -> Result<String> {
        if sessions.len() >= MAX_PUSH_SESSIONS {
            bail!("too many push sessions");
        }
        let session = PushSession::open(repo)?;
        let name = session.area.clone();
        sessions.insert(SessionKey::new(repo, &name)?, session);
        Ok(name)
    }

    /// Take the session `name` out, so the caller can publish what it staged.
    ///
    /// Dropping the session is what gives the area up: a publish has already moved
    /// every record, and a caller that fails before publishing leaves the records
    /// for the sweep instead of making them reachable. Sessions past their deadline
    /// are given up here too, so a request that only carries the refs of an
    /// abandoned upload still collects it instead of publishing it - and their areas
    /// are removed after this registry's lock is released ([`Self::expire`]).
    ///
    /// A name this server did not open is refused, as in [`Self::area`]: the records of the
    /// upload it names are not in an area this server holds, so there is nothing to publish
    /// and a push that went on would move refs to records it never received.
    pub(crate) fn take(&self, repo: &Repository, name: &str) -> Result<PushSession> {
        let key = SessionKey::new(repo, name)?;
        let mut sessions = self.lock();
        let expired = Self::expire(&mut sessions, self.idle);
        let taken = sessions.remove(&key);
        // The areas of the sessions given up above are removed after the lock, as in
        // [`Self::area`].
        drop(sessions);
        drop(expired);
        taken.ok_or_else(|| no_such_session(&key))
    }

    /// Give up the sessions that have not been addressed for `idle`, for the caller to
    /// drop once it has released the registry's lock.
    ///
    /// Dropping a session deletes the staging area it holds ([`PushSession`]'s `Drop`), and
    /// that area is a whole abandoned upload - every record one client staged, one of
    /// `MAX_PUSH_SESSIONS` - while the map is the lock every push request of the process
    /// shares, for every repository under the server's root. Removing an area under it
    /// would make every `PUT files?push=` and `PUT refs?push=` wait for a deletion whose
    /// size it has nothing to do with, and a `PUT refs` that only publishes its own session
    /// would pay for somebody else's. So the sessions past their deadline are taken out
    /// here and the caller drops them after the guard is gone.
    pub(crate) fn expire(
        sessions: &mut HashMap<SessionKey, PushSession>,
        idle: Duration,
    ) -> Vec<PushSession> {
        // The keys first, because `retain` cannot hand back what it drops; the second pass
        // removes exactly the sessions the first one found.
        let expired: Vec<SessionKey> = sessions
            .iter()
            .filter(|(_, session)| session.touched.elapsed() >= idle)
            .map(|(key, _)| key.clone())
            .collect();
        expired
            .into_iter()
            .filter_map(|key| sessions.remove(&key))
            .collect()
    }

    pub(crate) fn lock(&self) -> MutexGuard<'_, HashMap<SessionKey, PushSession>> {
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
    /// for every repository under the server's root, so the removal must happen after it is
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
        repo.stage_incoming(&area, "symbols/aa/bb/cc", b"symbol")
            .unwrap();
        let path = repo.incoming_path(&area).unwrap();
        let key = SessionKey::new(&repo, &area).unwrap();

        let mut guard = sessions.lock();
        guard.get_mut(&key).unwrap().touched = Instant::now() - Duration::from_secs(1);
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
}
