//! Arche remote client: local, HTTP and SSH transports.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use arche_core::pack::{PackKind, PackRecord, PushBundle, RefCommand, encode_bundle};
use arche_core::protocol::{read_ref_file, record_files, valid_record_path, validate_branch_name};
use arche_core::repo::TRANSFER_SESSION_PREFIX;
use arche_core::snapshot::Snapshot;
use arche_core::util::FileLock;
use arche_core::{CommitHash, Hash32, ObjectHash, Repository, SymbolHash};

/// Emit a heartbeat line while a long fetch/pull is running.
///
/// `agentd` treats five minutes without stdout/stderr as an idle timeout.
/// Fetch and repack can be silent for longer than that.
struct Progress {
    phase: Arc<Mutex<String>>,
    stop: Option<mpsc::Sender<()>>,
    handle: Option<JoinHandle<()>>,
}

impl Progress {
    fn new(phase: &str) -> Self {
        let label = phase.to_owned();
        let phase = Arc::new(Mutex::new(label.clone()));
        let shared = Arc::clone(&phase);
        let (stop, stop_rx) = mpsc::channel();
        eprintln!("arche: {label} started");
        let handle = thread::spawn(move || {
            let started = Instant::now();
            loop {
                match stop_rx.recv_timeout(Duration::from_secs(30)) {
                    Ok(()) | Err(RecvTimeoutError::Disconnected) => break,
                    Err(RecvTimeoutError::Timeout) => {
                        let phase = shared.lock().map(|phase| phase.clone()).unwrap_or_default();
                        eprintln!(
                            "arche: {phase} still running ({}s)",
                            started.elapsed().as_secs()
                        );
                    }
                }
            }
        });
        Self {
            phase,
            stop: Some(stop),
            handle: Some(handle),
        }
    }

    fn set_phase(&self, phase: &str) {
        if let Ok(mut current) = self.phase.lock() {
            *current = phase.to_owned();
        }
    }
}

impl Drop for Progress {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn repack_quiet(repo: &Repository, context: &str) {
    if let Err(error) = repo.repack() {
        eprintln!("arche: repack after {context} failed: {error:#}");
    }
}

fn packed_identity(relative: &str) -> Option<(PackKind, Hash32)> {
    let name = relative.rsplit('/').next()?;
    if relative.starts_with("objects/") {
        ObjectHash::from_hex(name)
            .ok()
            .map(|hash| (PackKind::Object, hash.0))
    } else if relative.starts_with("symbols/") {
        SymbolHash::from_hex(name)
            .ok()
            .map(|hash| (PackKind::Symbol, hash.0))
    } else if relative.starts_with("commits/") {
        CommitHash::from_hex(name)
            .ok()
            .map(|hash| (PackKind::Commit, hash.0))
    } else {
        None
    }
}

/// A loose file already present by path, or the same record in a local pack.
fn local_record_exists(repo: &Repository, relative: &str) -> Result<bool> {
    if repo.dir().join(relative).exists() {
        return Ok(true);
    }
    let Some((kind, hash)) = packed_identity(relative) else {
        return Ok(false);
    };
    repo.has_packed_record(kind, hash)
}

/// True when the commit and every object/symbol in its snapshot already exist
/// locally. In that case a pull for this branch needs no record transfer.
fn branch_snapshot_is_local(repo: &Repository, head: CommitHash) -> Result<bool> {
    // History must be present too: pull may need ancestors for ff/rebase.
    let mut cursor = Some(head);
    loop {
        let Some(hash) = cursor else {
            return Ok(true);
        };
        if hash.is_zero() {
            return Ok(true);
        }
        if !repo.has_record(PackKind::Commit, hash.0)? {
            return Ok(false);
        }
        let commit = match repo.read_commit(hash) {
            Ok(commit) => commit,
            Err(_) => return Ok(false),
        };
        if hash == head {
            for (qname, object) in &commit.objects {
                if !repo.has_record(PackKind::Symbol, qname.0)?
                    || !repo.has_record(PackKind::Object, object.0)?
                {
                    return Ok(false);
                }
            }
        }
        cursor = commit.parent;
    }
}

struct FetchTransfer {
    source: Option<String>,
    downloaded: bool,
}

/// Where a transfer puts the records it downloaded until it publishes them.
///
/// A transfer may not hold [`Repository::write_guard`] while it waits on the
/// remote: the guard is what a collection pass queues on, and how long a transfer
/// takes is decided by the other end, not by this repository. The records still
/// have to be in place before the refs that make them reachable, so they are
/// written into the repository's `incoming/` area during the transfer - where a
/// collection pass does not look - and moved into the record trees under the
/// guard, in one critical section with the refs.
struct FetchStaging<'a> {
    repo: &'a Repository,
    id: String,
    /// Held for as long as the transfer runs: it is what tells a sweep that this
    /// area still has an owner. Dropping it hands the area over to
    /// [`Repository::sweep_incoming`], the way a killed process does.
    lease: Option<FileLock>,
}

impl<'a> FetchStaging<'a> {
    /// A staging area of its own, so two concurrent transfers do not publish each
    /// other's records.
    fn new(repo: &'a Repository) -> Result<Self> {
        // A killed transfer leaves its records behind unpublished and cannot
        // remove them itself, so every transfer first reclaims the areas of the
        // transfers that are gone. A transfer still running keeps its lease, so
        // its area is not touched.
        repo.sweep_incoming()?;
        // The name is leased, not chosen: two transfers in one process can read
        // the same clock tick, and one of them waiting on the other's lease would
        // hold the lock the caller took to get here for the whole transfer.
        let (id, lease) = repo.lease_incoming_session(TRANSFER_SESSION_PREFIX)?;
        Ok(Self {
            repo,
            id,
            lease: Some(lease),
        })
    }

    fn stage(&self, relative: &str, bytes: &[u8]) -> Result<()> {
        // The name came from the remote listing, and this is the last place before
        // it becomes a path under the repository: the repository refuses a name
        // that is not a record path, and writes the bytes through a temporary file
        // and a rename so a half-written record is never visible under its name.
        self.repo.stage_incoming(&self.id, relative, bytes)
    }

    /// Move the staged records into the record trees and point the remote-tracking
    /// refs at them, as one critical section: a collection pass must not run with
    /// the records in place and the refs still pointing elsewhere.
    ///
    /// `scope` is the branch the record listing was scoped to, or `None` when the
    /// transfer asked for every record. The ref listing names every branch either
    /// way, so a transfer that carried one branch must not point the refs of the
    /// others: their tips are not here, and `refs/remotes/origin/<branch>` would
    /// then name a commit nothing can read. A later `checkout` of such a branch
    /// creates `refs/heads/<branch>` from the remote-tracking ref and only then
    /// fails to read it, leaving a branch that no command can use.
    ///
    /// A ref whose commit is missing is left where it is rather than pointed at a
    /// commit that is not here: the listing can be older or newer than the
    /// record listing, and the next transfer brings the records and the ref
    /// together.
    fn publish_and_point_at(
        &self,
        refs: &[(String, CommitHash)],
        scope: Option<&str>,
    ) -> Result<()> {
        let _records = self.repo.write_guard()?;
        self.repo.publish_incoming(&self.id)?;
        for (branch, hash) in refs {
            if scope.is_some_and(|scope| scope != branch) {
                continue;
            }
            if !self.repo.has_record(PackKind::Commit, hash.0)? {
                continue;
            }
            self.repo
                .set_ref(&format!("refs/remotes/origin/{branch}"), *hash)?;
        }
        Ok(())
    }
}

impl Drop for FetchStaging<'_> {
    fn drop(&mut self) {
        // The lease goes first: it is the only thing that says the area still has
        // an owner, so the area is given up before it is removed.
        self.lease.take();
        // A failed or skipped transfer leaves unpublished records behind.
        let _ = self.repo.discard_incoming(&self.id);
    }
}

pub fn push(repo: &Repository, force: bool) -> Result<()> {
    let remote_url = repo.remote_url().context("no remote configured")?;
    if is_http(remote_url) {
        http_push(repo, remote_url, force)?;
    } else if is_ssh(remote_url) {
        ssh_push(repo, remote_url, force)?;
    } else {
        let remote = Repository::open(remote_url)?;
        // The record trees land one after another and the ref that makes them
        // reachable moves last, so a collection pass on the remote must not run
        // until the whole push is done: see `Repository::write_guard`.
        let _records = remote.write_guard()?;
        for name in ["objects", "symbols", "commits", "packs"] {
            copy_tree(&repo.dir().join(name), &remote.dir().join(name))?;
        }
        let branch = repo.current_branch()?;
        let name = format!("refs/heads/{branch}");
        let head = repo.head_commit()?;
        let expected = remote.ref_hash(&name)?;
        remote.update_ref_checked(&name, expected, head, force)?;
        let merged = remote.import_comments(&repo.export_comments()?, false)?;
        repo.replace_comments(&merged)?;
        repack_quiet(&remote, "local push");
    }
    repack_quiet(repo, "push");
    Ok(())
}

pub fn fetch(repo: &Repository) -> Result<()> {
    let _progress = Progress::new("fetch");
    fetch_with_comment_policy(repo, false, false)
}

fn fetch_with_comment_policy(
    repo: &Repository,
    preserve_local_comments: bool,
    current_branch_only: bool,
) -> Result<()> {
    let remote_url = repo.remote_url().context("no remote configured")?;
    let transfer = if is_http(remote_url) {
        http_fetch(
            repo,
            remote_url,
            preserve_local_comments,
            current_branch_only,
        )?
    } else if is_ssh(remote_url) {
        ssh_fetch(
            repo,
            remote_url,
            preserve_local_comments,
            current_branch_only,
        )?
    } else {
        let remote = Repository::open(remote_url)?;
        // The fetched records are written into this repository tree by tree and
        // the refs that make them reachable move after the last one, so a
        // concurrent collection pass has to wait: see `Repository::write_guard`.
        let _records = repo.write_guard()?;
        for name in ["objects", "symbols", "commits", "packs"] {
            copy_tree(&remote.dir().join(name), &repo.dir().join(name))?;
        }
        let branch = repo.current_branch()?;
        if let Some(remote_head) = remote.ref_hash(&format!("refs/heads/{branch}"))? {
            repo.set_ref(&format!("refs/remotes/origin/{branch}"), remote_head)?;
        }
        let comments = remote.export_comments()?;
        if preserve_local_comments {
            repo.import_comments_preserving_local(&comments)?;
        } else {
            repo.import_comments(&comments, true)?;
        }
        FetchTransfer {
            source: None,
            downloaded: true,
        }
    };
    if transfer.downloaded {
        repack_quiet(repo, "fetch");
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PullOutcome {
    Normal,
    /// The current branch was reset to the remote tip. Local work is preserved
    /// on `backup`; the caller should reapply it manually and commit.
    ManualRebase {
        backup: String,
        /// Qnames that differ between the common ancestor and the local tip.
        local_changes: Vec<String>,
    },
}

fn local_snapshot_changes(
    repo: &Repository,
    local: CommitHash,
    remote: CommitHash,
) -> Result<Vec<String>> {
    let base = repo
        .common_ancestor(local, remote)?
        .context("local and remote have no common ancestor")?;
    let base = Snapshot::from_entries(repo.read_commit(base)?.objects);
    let local = Snapshot::from_entries(repo.read_commit(local)?.objects);
    let mut qnames = BTreeSet::new();
    qnames.extend(base.entries().iter().map(|(qname, _)| *qname));
    qnames.extend(local.entries().iter().map(|(qname, _)| *qname));
    let root = SymbolHash::of("root");
    let mut changes = Vec::new();
    for qname in qnames {
        if qname == root || base.get(qname) == local.get(qname) {
            continue;
        }
        changes.push(repo.resolve(qname).unwrap_or_else(|_| qname.to_hex()));
    }
    Ok(changes)
}

pub fn pull(repo: &Repository, rebase: bool, manual: bool) -> Result<PullOutcome> {
    if manual && !rebase {
        bail!("--manual requires --rebase");
    }
    let head = repo.head_snapshot()?;
    if repo.index_snapshot()?.as_ref() != &head || repo.worktree_snapshot()?.as_ref() != &head {
        bail!("index or worktree has local changes; commit or reset first");
    }
    let progress = Progress::new("pull (fetch)");
    // --rebase must not let the remote comment snapshot overwrite a local
    // resolve/clear that has not been pushed yet.
    fetch_with_comment_policy(repo, rebase, true)?;
    progress.set_phase("pull (rebase)");
    let branch = repo.current_branch()?;
    let local_head = read_ref_file(repo.dir(), &format!("refs/heads/{branch}"))?;
    let Some(remote_head) = repo.ref_hash(&format!("refs/remotes/origin/{branch}"))? else {
        // A new local branch has no remote counterpart yet; the later push
        // creates it.
        return Ok(PullOutcome::Normal);
    };
    if local_head == remote_head {
        return Ok(PullOutcome::Normal);
    }
    if rebase {
        if manual {
            if repo.is_ancestor(remote_head, local_head)? {
                return Ok(PullOutcome::Normal);
            }
            if repo.is_ancestor(local_head, remote_head)? {
                repo.set_ref(&format!("refs/heads/{branch}"), remote_head)?;
                repo.adopt_commit(remote_head)?;
                return Ok(PullOutcome::Normal);
            }
            let seconds = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_secs())
                .unwrap_or_default();
            let local_changes = local_snapshot_changes(repo, local_head, remote_head)?;
            let backup = format!("rebase-backup/{branch}-{seconds}");
            repo.branch_create(&backup)?;
            repo.set_ref(&format!("refs/heads/{branch}"), remote_head)?;
            repo.adopt_commit(remote_head)?;
            repack_quiet(repo, "manual rebase");
            return Ok(PullOutcome::ManualRebase {
                backup,
                local_changes,
            });
        }
        repo.rebase_onto(remote_head)?;
        repack_quiet(repo, "pull --rebase");
        return Ok(PullOutcome::Normal);
    }
    if repo.is_ancestor(remote_head, local_head)? {
        // Local has commits the remote does not have yet. Keep them; a later
        // push will fast-forward the remote.
        return Ok(PullOutcome::Normal);
    }
    if !repo.is_ancestor(local_head, remote_head)? {
        bail!(
            "local branch {branch} and origin/{branch} have diverged; \
             rebase or reset before pulling"
        );
    }
    repo.set_ref(&format!("refs/heads/{branch}"), remote_head)?;
    repo.adopt_commit(remote_head)?;
    Ok(PullOutcome::Normal)
}

/// Fetch and move the current branch to the remote tip, discarding the local
/// branch commit, index and worktree.
pub fn pull_discard(repo: &Repository) -> Result<()> {
    fetch(repo)?;
    let branch = repo.current_branch()?;
    let remote_head = read_ref_file(repo.dir(), &format!("refs/remotes/origin/{branch}"))?;
    repo.set_ref(&format!("refs/heads/{branch}"), remote_head)?;
    repo.adopt_commit(remote_head)?;
    repack_quiet(repo, "pull --discard");
    Ok(())
}

pub fn clone_from(
    remote_path: &str,
    dir: impl AsRef<Path>,
    branch: Option<&str>,
) -> Result<Repository> {
    let path = dir.as_ref().to_path_buf();
    if is_http(remote_path) || is_ssh(remote_path) {
        let repo = Repository::init(&path)?;
        repo.set_remote(remote_path)?;
        let repo = Repository::open(&path)?;
        let source = if is_http(remote_path) {
            http_fetch(&repo, remote_path, false, false)?.source
        } else {
            ssh_fetch(&repo, remote_path, false, false)?.source
        };
        if let Some(source) = source {
            repo.set_source_url(&source)?;
        }
        let branches = repo.remote_branches()?;
        let (branch, hash) = match branch {
            Some(branch) => branches
                .iter()
                .find(|(name, _)| name == branch)
                .map(|(name, hash)| (name.clone(), *hash))
                .with_context(|| format!("remote branch {branch} not found"))?,
            None => branches
                .first()
                .map(|(name, hash)| (name.clone(), *hash))
                .context("remote has no branches")?,
        };
        // Repository::init creates a bootstrap main branch. Point every local
        // branch at the remote commit so a subsequent push does not send a
        // stale, non-fast-forward branch.
        for (name, remote_hash) in &branches {
            repo.set_ref(&format!("refs/heads/{name}"), *remote_hash)?;
        }
        repo.set_ref(&format!("refs/heads/{branch}"), hash)?;
        repo.set_ref(&format!("refs/remotes/origin/{branch}"), hash)?;
        repo.set_head(&branch)?;
        repo.adopt_commit(hash)?;
        repack_quiet(&repo, "clone");
        return Repository::open(&path);
    }

    let remote = Repository::open(remote_path)?;
    let branch = branch.unwrap_or(&remote.current_branch()?).to_owned();
    // `branch` names `refs/heads/{branch}` below, and it comes from the command
    // line or from the other repository's HEAD.
    validate_branch_name(&branch)?;
    let repo = Repository::init_with_source(&path, remote.source_url())?;
    // Same window as a fetch: the trees are copied before the refs and the
    // index/worktree that make the records reachable are published.
    let _records = repo.write_guard()?;
    for name in ["objects", "symbols", "commits", "packs"] {
        copy_tree(&remote.dir().join(name), &repo.dir().join(name))?;
    }
    let remote_head = read_ref_file(remote.dir(), &format!("refs/heads/{branch}"))?;
    repo.set_ref(&format!("refs/heads/{branch}"), remote_head)?;
    repo.set_ref(&format!("refs/remotes/origin/{branch}"), remote_head)?;
    repo.import_comments(&remote.export_comments()?, true)?;
    if branch != "main" {
        repo.set_head(&branch)?;
    }
    repo.adopt_commit(remote_head)?;
    repo.set_remote(remote_path)?;
    repack_quiet(&repo, "clone");
    Repository::open(&path)
}

fn http_push(repo: &Repository, url: &str, force: bool) -> Result<()> {
    let body = encode_bundle(&build_push_bundle(repo, force)?);
    let base = url.trim_end_matches('/');
    let response = http_client()
        .post(format!("{base}/push"))
        .body(body)
        .send()?;
    if !response.status().is_success() {
        let status = response.status();
        let body = response.text().unwrap_or_default();
        let body = body.trim();
        if body.contains("ref refs/heads/") && body.contains("changed") {
            bail!(
                "push: HTTP {status}: {body}\nremote branch changed; run `arche pull` and push again"
            );
        }
        bail!("push: HTTP {status}: {body}");
    }
    let comments = http_client()
        .put(format!("{base}/comments"))
        .body(repo.export_comments()?)
        .send()?;
    if !comments.status().is_success() {
        bail!("push comments: HTTP {}", comments.status());
    }
    repo.replace_comments(&read_http_body(comments, "push comments")?)?;
    Ok(())
}

fn build_push_bundle(repo: &Repository, force: bool) -> Result<PushBundle> {
    // Push only the branch this checkout is actually publishing. Local
    // branches for other tasks may be stale; they are not part of this push.
    let branch = repo.current_branch()?;
    let new = repo
        .ref_hash(&format!("refs/heads/{branch}"))?
        .unwrap_or(CommitHash::ZERO);
    let expected = repo
        .ref_hash(&format!("refs/remotes/origin/{branch}"))?
        .unwrap_or(CommitHash::ZERO);
    let mut refs = Vec::new();
    if force || new != expected {
        refs.push(RefCommand {
            branch,
            expected,
            new,
            force,
        });
    }
    if refs.is_empty() {
        // Nothing to publish on the branch; only comments may need syncing.
        return Ok(PushBundle {
            records: Vec::new(),
            refs,
        });
    }

    // Send only commits and objects reachable from the pushed commit. The
    // remote already has everything up to `expected`, so stop there. Symbols
    // are small and shared across branches; send them all.
    let mut commits = HashSet::new();
    let mut objects = HashSet::new();
    let mut cursor = Some(new);
    while let Some(hash) = cursor {
        if hash.is_zero() || hash == expected || !commits.insert(hash) {
            break;
        }
        let commit = repo.read_commit(hash)?;
        objects.insert(commit.root);
        for (_, object) in &commit.objects {
            objects.insert(*object);
        }
        cursor = commit.parent;
    }

    let mut records: HashMap<(PackKind, Hash32), PackRecord> = HashMap::new();
    for relative in record_files(repo.dir())? {
        let bytes = fs::read(repo.dir().join(&relative))?;
        let name = relative.rsplit('/').next().unwrap_or_default();
        if relative.starts_with("objects/") {
            let hash = ObjectHash::from_hex(name)?;
            if !objects.contains(&hash) {
                continue;
            }
            let payload = if bytes.starts_with(b"DSO2") {
                bytes[4..].to_vec()
            } else {
                bytes
            };
            records.insert(
                (PackKind::Object, hash.0),
                PackRecord {
                    kind: PackKind::Object,
                    hash: hash.0,
                    payload,
                },
            );
        } else if relative.starts_with("symbols/") {
            let hash = SymbolHash::from_hex(name)?;
            records.insert(
                (PackKind::Symbol, hash.0),
                PackRecord {
                    kind: PackKind::Symbol,
                    hash: hash.0,
                    payload: bytes,
                },
            );
        } else if relative.starts_with("commits/") {
            let hash = CommitHash::from_hex(name)?;
            if !commits.contains(&hash) {
                continue;
            }
            records.insert(
                (PackKind::Commit, hash.0),
                PackRecord {
                    kind: PackKind::Commit,
                    hash: hash.0,
                    payload: bytes,
                },
            );
        } else if relative.starts_with("packs/") {
            collect_packed_records(&bytes, &commits, &objects, &mut records)?;
        }
    }
    Ok(PushBundle {
        records: records.into_values().collect(),
        refs,
    })
}

fn collect_packed_records(
    bytes: &[u8],
    commits: &HashSet<CommitHash>,
    objects: &HashSet<ObjectHash>,
    records: &mut HashMap<(PackKind, Hash32), PackRecord>,
) -> Result<()> {
    for record in arche_core::pack::decode(bytes)? {
        match record.kind {
            PackKind::Pack => collect_packed_records(&record.payload, commits, objects, records)?,
            PackKind::Object if objects.contains(&ObjectHash(record.hash)) => {
                records.insert((record.kind, record.hash), record);
            }
            PackKind::Symbol => {
                records.insert((record.kind, record.hash), record);
            }
            PackKind::Commit if commits.contains(&CommitHash(record.hash)) => {
                records.insert((record.kind, record.hash), record);
            }
            _ => {}
        }
    }
    Ok(())
}

/// Whether the records of the remote branch tip are already in this repository,
/// so the transfer can skip them.
fn branch_records_present(
    repo: &Repository,
    branch: Option<&str>,
    refs: &[(String, CommitHash)],
) -> Result<bool> {
    let Some(branch) = branch else {
        return Ok(false);
    };
    match refs.iter().find(|(name, _)| name == branch) {
        Some((_, head)) => branch_snapshot_is_local(repo, *head),
        None => Ok(false),
    }
}

/// How often one transfer may ask for the record listing again after a pack name
/// it was given has been replaced by a repack.
///
/// A repack writes a new pack and removes the old one, so the names of one
/// listing can be gone by the time they are asked for. Each fresh listing names
/// the pack that holds those records now; the budget only exists so a server that
/// repacks continuously cannot turn a fetch into a loop.
const MAX_RELISTS: usize = 4;

/// The largest body the client accepts from the other end.
///
/// Every framed answer declares its length - `OK <len>` on stdio, a
/// `Content-Length` over HTTP - and that length belongs to the other end: a
/// server whose framing is buggy, an older version, a proxy that rewrites a
/// response or a corrupted stream can name an amount unrelated to the bytes that
/// follow. The declared number must not become an allocation before it is
/// bounded: over-allocating either waits for bytes that never come, or fails the
/// allocation, and an allocation failure in Rust aborts the process - no error is
/// returned, so `FetchStaging::drop` never runs and the staging area and its
/// lease stay behind until a later `sweep_incoming`.
///
/// The limit is the one the server puts on a request body
/// (`MAX_REQUEST_BODY`), because one push bundle is the largest thing the two
/// sides exchange.
const MAX_RESPONSE_BODY: usize = 128 * 1024 * 1024;

/// Read the body declared by an `OK <len>` line.
///
/// `declared` is the other end's number, so it is bounded before it is turned
/// into an allocation; the device then has to deliver all of it, because the
/// declared length frames everything the session reads after the body.
fn read_ssh_declared(stdout: &mut impl Read, declared: &str, what: &str) -> Result<Vec<u8>> {
    let len: usize = declared
        .trim()
        .parse()
        .with_context(|| format!("{what}: invalid byte count {declared:?}"))?;
    if len > MAX_RESPONSE_BODY {
        bail!("{what}: declared {len} bytes, more than {MAX_RESPONSE_BODY}");
    }
    let mut bytes = vec![0u8; len];
    stdout
        .read_exact(&mut bytes)
        .with_context(|| format!("{what}: expected {len} bytes"))?;
    Ok(bytes)
}

/// Read an HTTP response body, bounding what the response declares as well as
/// what it actually delivers.
///
/// `take` is what bounds a response whose declared length is missing or wrong:
/// the bytes that arrive are counted, and a body over the limit is refused
/// instead of being read into memory.
fn read_http_body(response: reqwest::blocking::Response, what: &str) -> Result<Vec<u8>> {
    if let Some(len) = response.content_length()
        && len > MAX_RESPONSE_BODY as u64
    {
        bail!("{what}: declared {len} bytes, more than {MAX_RESPONSE_BODY}");
    }
    let mut bytes = Vec::new();
    response
        .take(MAX_RESPONSE_BODY as u64 + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("{what}: read response body"))?;
    if bytes.len() > MAX_RESPONSE_BODY {
        bail!("{what}: body is larger than {MAX_RESPONSE_BODY} bytes");
    }
    Ok(bytes)
}

/// Take one fresh listing, after a pack name turned out to be gone.
///
/// Running out of the budget is a failed transfer, never a dropped name: what the
/// pack held may be part of what the transfer has to carry, and a transfer that
/// skipped it would finish "successfully" with the refs it was supposed to move
/// left at their old values. See [`MAX_RELISTS`].
fn may_relist(relative: &str, relists: &mut usize) -> Result<()> {
    if *relists >= MAX_RELISTS {
        bail!(
            "fetch {relative}: gone, and a fresh listing still names it after {MAX_RELISTS} of them"
        );
    }
    *relists += 1;
    Ok(())
}

/// Add the names of a fresh listing to what the transfer still has to fetch.
///
/// A name that reached this queue once is never queued again, so a server that
/// keeps listing the same records cannot make one transfer fetch them twice; a
/// name that does not reach into a record tree is dropped, as in
/// [`listed_record_paths`], because the remote chose it.
fn extend_pending<'a>(
    pending: &mut VecDeque<String>,
    seen: &mut HashSet<String>,
    names: impl IntoIterator<Item = &'a str>,
) {
    for name in names {
        if valid_record_path(name) && seen.insert(name.to_owned()) {
            pending.push_back(name.to_owned());
        }
    }
}

/// The record paths a listing names, in the order the remote listed them.
///
/// Every name in a listing is both the URL of a record and the path that record
/// is written to, so a name that does not reach into one of the record trees is
/// dropped rather than fetched or written: a transfer stages inside `.arche`, and
/// a `..` in a name would otherwise let the other end choose the file a fetch
/// overwrites - a ref, a table, `config`, or anything outside the repository.
fn listed_record_paths(listing: &str) -> impl Iterator<Item = &str> {
    listing
        .lines()
        .map(str::trim)
        .filter(|relative| valid_record_path(relative))
}

/// The record listing of `branch`, or of every record when it is `None`.
///
/// The second value says whether the listing that came back was the scoped one. A
/// server that does not know `?branch=` answers the unscoped listing as a
/// fallback, and then the transfer has every record the repository holds, not just
/// one branch's.
fn http_record_listing(
    client: &reqwest::blocking::Client,
    base: &str,
    branch: Option<&str>,
) -> Result<(String, bool)> {
    let Some(branch) = branch else {
        let response = client.get(format!("{base}/files")).send()?;
        if !response.status().is_success() {
            bail!("fetch files: HTTP {}", response.status());
        }
        return Ok((response.text()?, false));
    };
    let response = client.get(format!("{base}/files?branch={branch}")).send()?;
    if response.status().is_success() {
        return Ok((response.text()?, true));
    }
    // Older server: it answers the unscoped listing instead.
    let response = client.get(format!("{base}/files")).send()?;
    if !response.status().is_success() {
        bail!("fetch files: HTTP {}", response.status());
    }
    Ok((response.text()?, false))
}

fn http_fetch(
    repo: &Repository,
    url: &str,
    preserve_local_comments: bool,
    current_branch_only: bool,
) -> Result<FetchTransfer> {
    let client = http_client();
    let base = url.trim_end_matches('/');
    // Everything that waits on the remote runs before the write guard is taken:
    // the guard is what a collection pass queues on, so it may only cover the
    // local work that has to stay together, never a transfer whose duration the
    // remote decides (see `Repository::write_guard`).
    let refs = remote_refs(url)?;
    let branch = current_branch_only
        .then(|| repo.current_branch())
        .transpose()?;
    let skip_records = branch_records_present(repo, branch.as_deref(), &refs)?;
    let staging = FetchStaging::new(repo)?;
    let mut downloaded = false;
    // What the reference pointing may cover: only a branch-scoped listing keeps
    // the transfer to one branch, and a server that answered the unscoped listing
    // as a fallback handed over every record instead.
    let mut scoped = true;
    if !skip_records {
        let (listing, listing_scoped) = http_record_listing(&client, base, branch.as_deref())?;
        scoped = listing_scoped;
        let mut pending: VecDeque<String> = VecDeque::new();
        let mut seen: HashSet<String> = HashSet::new();
        extend_pending(&mut pending, &mut seen, listed_record_paths(&listing));
        let mut relists = 0;
        while let Some(relative) = pending.pop_front() {
            if local_record_exists(repo, &relative)? {
                continue;
            }
            let response = client.get(format!("{base}/files/{relative}")).send()?;
            if !response.status().is_success() {
                // A pack is where records were stored when the listing was made,
                // not a record of its own: every push repacks, and a repack writes
                // a new pack and removes the old file. Asking for the listing again
                // names the pack that holds those records now, so a name that is
                // gone costs the pack, not the transfer. Only a 404 says the name is
                // gone - a 500, a 403 or a 400 is about the request, and following
                // it as a stale name would drop the records it carried and let the
                // transfer end as if it had succeeded.
                if relative.starts_with("packs/")
                    && response.status() == reqwest::StatusCode::NOT_FOUND
                {
                    may_relist(&relative, &mut relists)?;
                    let (listing, listing_scoped) =
                        http_record_listing(&client, base, branch.as_deref())?;
                    scoped = listing_scoped;
                    extend_pending(&mut pending, &mut seen, listed_record_paths(&listing));
                    continue;
                }
                bail!("fetch {relative}: HTTP {}", response.status());
            }
            let bytes = read_http_body(response, &format!("fetch {relative}"))?;
            staging.stage(&relative, &bytes)?;
            downloaded = true;
        }
    }
    let comments = client.get(format!("{base}/comments")).send()?;
    let comments = if comments.status().is_success() {
        Some(read_http_body(comments, "fetch comments")?)
    } else if comments.status() == reqwest::StatusCode::NOT_FOUND {
        None
    } else {
        bail!("fetch comments: HTTP {}", comments.status());
    };
    // Only what this transfer carried may move a ref: see `publish_and_point_at`.
    let scope = if scoped { branch.as_deref() } else { None };
    staging.publish_and_point_at(&refs, scope)?;
    if let Some(bytes) = comments {
        if preserve_local_comments {
            repo.import_comments_preserving_local(&bytes)?;
        } else {
            repo.import_comments(&bytes, true)?;
        }
    }
    Ok(FetchTransfer {
        source: http_source(url)?,
        downloaded,
    })
}

fn http_source(url: &str) -> Result<Option<String>> {
    let base = url.trim_end_matches('/');
    let response = http_client().get(format!("{base}/source")).send()?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !response.status().is_success() {
        bail!("fetch source: HTTP {}", response.status());
    }
    let source = response.text()?.trim_end_matches(['\r', '\n']).to_owned();
    Ok((!source.is_empty()).then_some(source))
}

/// One `name<TAB>hash` line of a ref listing.
///
/// The name is a branch name this end turns into a ref path -
/// `refs/remotes/origin/{name}`, and `refs/heads/{name}` for a clone - so it is
/// checked here, where the other end's text stops being text. `Path::join` keeps
/// `..`, so a listing line naming `../../../HEAD` would otherwise be written as
/// `.arche/HEAD` instead of a remote-tracking ref.
fn remote_ref(branch: &str, hash: &str) -> Result<(String, CommitHash)> {
    validate_branch_name(branch)
        .with_context(|| format!("remote listed an invalid branch name {branch}"))?;
    Ok((branch.to_owned(), CommitHash::from_hex(hash)?))
}

fn remote_refs(url: &str) -> Result<Vec<(String, CommitHash)>> {
    let base = url.trim_end_matches('/');
    let response = http_client().get(format!("{base}/refs")).send()?;
    if !response.status().is_success() {
        bail!("fetch refs: HTTP {}", response.status());
    }
    let mut refs = Vec::new();
    for line in response.text()?.lines() {
        let Some((branch, hash)) = line.split_once('\t') else {
            continue;
        };
        refs.push(remote_ref(branch, hash)?);
    }
    Ok(refs)
}

fn ssh_push(repo: &Repository, url: &str, force: bool) -> Result<()> {
    let (mut child, mut stdin, mut stdout) = ssh_connect(url)?;
    let bundle = encode_bundle(&build_push_bundle(repo, force)?);
    writeln!(stdin, "BUNDLE {}", bundle.len())?;
    stdin.write_all(&bundle)?;
    stdin.flush()?;
    let mut line = String::new();
    if stdout.read_line(&mut line)? == 0 {
        bail!("ssh push failed: connection closed before response");
    }
    if line.trim() != "OK" {
        let error = line.trim();
        let error = error.strip_prefix("ERR").map(str::trim).unwrap_or(error);
        if error.contains("ref refs/heads/") && error.contains("changed") {
            bail!(
                "ssh push failed: {error}\nremote branch changed; run `arche pull` and push again"
            );
        }
        bail!("ssh push failed: {error}");
    }
    let comments = repo.export_comments()?;
    writeln!(stdin, "COMMENTS {}", comments.len())?;
    stdin.write_all(&comments)?;
    stdin.flush()?;
    let mut header = String::new();
    if stdout.read_line(&mut header)? == 0 {
        bail!("ssh push comments: connection closed before response");
    }
    let len = header
        .trim()
        .strip_prefix("OK ")
        .with_context(|| format!("ssh push comments: {header}"))?;
    let bytes = read_ssh_declared(&mut stdout, len, "ssh push comments")?;
    repo.replace_comments(&bytes)?;
    drop(stdin);
    let _ = child.wait();
    Ok(())
}

/// The record listing of `branch`, or of every record when it is `None`.
///
/// The second value says whether the listing that came back was the scoped one: a
/// server without branch-scoped listing answers `ERR`, and the transfer falls back
/// to the listing of every record.
fn ssh_record_listing(
    stdin: &mut ChildStdin,
    stdout: &mut BufReader<ChildStdout>,
    branch: Option<&str>,
) -> Result<(Vec<String>, bool)> {
    let Some(branch) = branch else {
        writeln!(stdin, "LIST")?;
        stdin.flush()?;
        return Ok((read_ssh_file_list(stdout)?, false));
    };
    writeln!(stdin, "LIST {branch}")?;
    stdin.flush()?;
    let mut first = String::new();
    if stdout.read_line(&mut first)? == 0 {
        bail!("ssh fetch: connection closed while reading file list");
    }
    let first = first.trim_end();
    if first.starts_with("ERR") {
        // Older server without branch-scoped listing.
        writeln!(stdin, "LIST")?;
        stdin.flush()?;
        return Ok((read_ssh_file_list(stdout)?, false));
    }
    Ok((read_ssh_file_list_after(stdout, first)?, true))
}

fn read_ssh_file_list(stdout: &mut impl BufRead) -> Result<Vec<String>> {
    let mut files = Vec::new();
    loop {
        let mut line = String::new();
        if stdout.read_line(&mut line)? == 0 {
            bail!("ssh fetch: connection closed while reading file list");
        }
        let relative = line.trim_end();
        if relative == "END" {
            break;
        }
        files.push(relative.to_owned());
    }
    Ok(files)
}

fn read_ssh_file_list_after(stdout: &mut impl BufRead, first: &str) -> Result<Vec<String>> {
    if first == "END" {
        return Ok(Vec::new());
    }
    let mut files = vec![first.to_owned()];
    loop {
        let mut line = String::new();
        if stdout.read_line(&mut line)? == 0 {
            bail!("ssh fetch: connection closed while reading file list");
        }
        let relative = line.trim_end();
        if relative == "END" {
            break;
        }
        files.push(relative.to_owned());
    }
    Ok(files)
}

fn ssh_fetch(
    repo: &Repository,
    url: &str,
    preserve_local_comments: bool,
    current_branch_only: bool,
) -> Result<FetchTransfer> {
    let (mut child, mut stdin, mut stdout) = ssh_connect(url)?;
    writeln!(stdin, "REFS")?;
    stdin.flush()?;
    let mut refs = Vec::new();
    loop {
        let mut line = String::new();
        if stdout.read_line(&mut line)? == 0 {
            bail!("ssh fetch: connection closed while reading refs");
        }
        let line = line.trim_end();
        if line == "END" {
            break;
        }
        if let Some((branch, hash)) = line.split_once('\t') {
            refs.push(remote_ref(branch, hash)?);
        }
    }
    // The remote-tracking refs are set after the records land, not while the
    // session runs: see [`FetchStaging`].
    let branch = current_branch_only
        .then(|| repo.current_branch())
        .transpose()?;
    let skip_records = branch_records_present(repo, branch.as_deref(), &refs)?;
    let staging = FetchStaging::new(repo)?;
    let mut downloaded = false;
    // What the reference pointing may cover, as over HTTP: only a branch-scoped
    // listing keeps the transfer to one branch.
    let mut scoped = true;
    if !skip_records {
        let (files, listing_scoped) =
            ssh_record_listing(&mut stdin, &mut stdout, branch.as_deref())?;
        scoped = listing_scoped;
        // A name from the remote is only used when it names a record: see
        // `extend_pending` and `listed_record_paths`.
        let mut pending: VecDeque<String> = VecDeque::new();
        let mut seen: HashSet<String> = HashSet::new();
        extend_pending(&mut pending, &mut seen, files.iter().map(String::as_str));
        let mut relists = 0;
        while let Some(relative) = pending.pop_front() {
            if local_record_exists(repo, &relative)? {
                continue;
            }
            writeln!(stdin, "GET {relative}")?;
            stdin.flush()?;
            let mut header = String::new();
            if stdout.read_line(&mut header)? == 0 {
                bail!("ssh fetch {relative}: connection closed before response");
            }
            let header = header.trim_end();
            let Some(len) = header.strip_prefix("OK ") else {
                // The same rule as over HTTP: only a server that says it does not
                // have the name may be followed with a fresh listing. Any other
                // error - a refused path, a record that failed to read - is about
                // the request, and treating it as a stale name would carry the
                // transfer past the records it was supposed to bring.
                if relative.starts_with("packs/") && header == "ERR record not found" {
                    may_relist(&relative, &mut relists)?;
                    let (files, listing_scoped) =
                        ssh_record_listing(&mut stdin, &mut stdout, branch.as_deref())?;
                    scoped = listing_scoped;
                    extend_pending(&mut pending, &mut seen, files.iter().map(String::as_str));
                    continue;
                }
                bail!("ssh fetch {relative}: {header}");
            };
            let bytes = read_ssh_declared(&mut stdout, len, &format!("ssh fetch {relative}"))?;
            staging.stage(&relative, &bytes)?;
            downloaded = true;
        }
    }
    writeln!(stdin, "SOURCE")?;
    stdin.flush()?;
    let mut header = String::new();
    if stdout.read_line(&mut header)? == 0 {
        bail!("ssh fetch: connection closed before source response");
    }
    let len = header
        .trim()
        .strip_prefix("OK ")
        .with_context(|| format!("ssh fetch source: {header}"))?;
    let bytes = read_ssh_declared(&mut stdout, len, "ssh fetch source")?;
    let source = if bytes.is_empty() {
        None
    } else {
        Some(String::from_utf8(bytes).context("ssh source URL is not UTF-8")?)
    };
    writeln!(stdin, "COMMENTS")?;
    stdin.flush()?;
    let mut header = String::new();
    if stdout.read_line(&mut header)? == 0 {
        bail!("ssh fetch comments: connection closed before response");
    }
    let len = header
        .trim()
        .strip_prefix("OK ")
        .with_context(|| format!("ssh fetch comments: {header}"))?;
    let comments = read_ssh_declared(&mut stdout, len, "ssh fetch comments")?;
    // The session is done before the guard is taken: waiting on the remote must
    // not be part of the critical section a collection pass queues on.
    drop(stdin);
    let _ = child.wait();
    // Only what this transfer carried may move a ref: see `publish_and_point_at`.
    let scope = if scoped { branch.as_deref() } else { None };
    staging.publish_and_point_at(&refs, scope)?;
    if preserve_local_comments {
        repo.import_comments_preserving_local(&comments)?;
    } else {
        repo.import_comments(&comments, true)?;
    }
    Ok(FetchTransfer { source, downloaded })
}

fn http_client() -> reqwest::blocking::Client {
    let mut headers = reqwest::header::HeaderMap::new();
    if let Some(token) = auth_token()
        && let Ok(value) = reqwest::header::HeaderValue::from_str(&format!("Bearer {token}"))
    {
        headers.insert(reqwest::header::AUTHORIZATION, value);
    }
    reqwest::blocking::Client::builder()
        .default_headers(headers)
        .build()
        .unwrap_or_else(|_| reqwest::blocking::Client::new())
}

fn auth_token() -> Option<String> {
    if let Ok(token) = std::env::var("ARCHE_TOKEN") {
        return Some(token);
    }
    let mut paths = vec![PathBuf::from("/run/foundry/arche_token")];
    if let Ok(config) = std::env::var("XDG_CONFIG_HOME") {
        paths.push(PathBuf::from(config).join("arche/token"));
    }
    if let Ok(home) = std::env::var("HOME") {
        paths.push(PathBuf::from(home).join(".config/arche/token"));
    }
    for path in paths {
        if let Ok(token) = fs::read_to_string(path) {
            let token = token.trim();
            if !token.is_empty() {
                return Some(token.to_owned());
            }
        }
    }
    None
}

fn is_http(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}

fn is_ssh(url: &str) -> bool {
    url.starts_with("ssh://")
}

fn ssh_connect(url: &str) -> Result<(Child, ChildStdin, BufReader<ChildStdout>)> {
    let (authority, port, path) = parse_ssh_url(url)?;
    let mut command = Command::new("ssh");
    if let Some(port) = port {
        command.args(["-p", &port]);
    }
    command
        .arg(authority)
        .arg("arche")
        .arg("serve")
        .arg("--stdio")
        .arg("--root")
        .arg(path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    let mut child = command.spawn().context("spawn ssh")?;
    let stdin = child.stdin.take().context("ssh stdin")?;
    let stdout = child.stdout.take().context("ssh stdout")?;
    Ok((child, stdin, BufReader::new(stdout)))
}

fn parse_ssh_url(url: &str) -> Result<(String, Option<String>, String)> {
    let rest = url.strip_prefix("ssh://").context("invalid ssh url")?;
    let (authority, path) = rest.split_once('/').context("ssh url has no path")?;
    if path.is_empty() {
        bail!("ssh url has an empty path");
    }
    let (authority, port) = if let Some((host, port)) = authority.rsplit_once(':') {
        (host.to_owned(), Some(port.to_owned()))
    } else {
        (authority.to_owned(), None)
    };
    Ok((authority, port, format!("/{path}")))
}

fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    if !from.exists() {
        return Ok(());
    }
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let source = entry.path();
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_tree(&source, &target)?;
        } else if !target.exists() {
            fs::copy(&source, &target)
                .with_context(|| format!("copy {} to {}", source.display(), target.display()))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn reads_the_whole_file_list_before_getting_files() {
        let mut text = String::new();
        for index in 0..500 {
            text.push_str(&format!("objects/{index:04}/record\n"));
        }
        text.push_str("END\n");
        let mut reader = Cursor::new(text.into_bytes());
        let files = read_ssh_file_list(&mut reader).unwrap();
        assert_eq!(files.len(), 500);
        assert_eq!(files.last().unwrap(), "objects/0499/record");
    }

    #[test]
    fn rejects_a_file_list_that_ends_without_end() {
        let mut reader = Cursor::new(b"objects/0001/record\n".to_vec());
        assert!(read_ssh_file_list(&mut reader).is_err());
    }

    #[test]
    fn push_bundle_only_contains_the_current_branch() {
        use tempfile::TempDir;

        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        repo.create_technical_system("main").unwrap();
        repo.add_all().unwrap();
        let main_commit = repo.commit_index("main", false).unwrap();
        repo.set_ref("refs/remotes/origin/main", main_commit)
            .unwrap();

        repo.branch_create("unrelated").unwrap();
        repo.checkout("unrelated", false).unwrap();
        let (other_qname, _) = repo.create_technical_system("other").unwrap();
        repo.add_all().unwrap();
        let unrelated_commit = repo.commit_index("unrelated", false).unwrap();
        let unrelated_object = repo
            .find_by_qname(&repo.resolve(other_qname).unwrap())
            .unwrap();

        repo.checkout("main", false).unwrap();
        repo.create_technical_system("local").unwrap();
        repo.add_all().unwrap();
        let local_commit = repo.commit_index("local", false).unwrap();

        let bundle = build_push_bundle(&repo, false).unwrap();
        assert_eq!(bundle.refs.len(), 1);
        assert_eq!(bundle.refs[0].branch, "main");
        assert_eq!(bundle.refs[0].new, local_commit);
        assert!(
            bundle
                .records
                .iter()
                .any(|record| record.kind == PackKind::Commit && record.hash == local_commit.0)
        );
        assert!(
            !bundle
                .records
                .iter()
                .any(|record| record.kind == PackKind::Commit && record.hash == unrelated_commit.0)
        );
        assert!(!bundle.records.iter().any(|record| {
            record.kind == PackKind::Object && record.hash == unrelated_object.0
        }));
    }
}
