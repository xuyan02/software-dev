//! The write direction: what this repository sends, the records it stages, the refs it
//! asks to move, and what it remembers of what the remote answered.

use std::collections::HashSet;

use anyhow::{Context, Result};
use arche_core::listing::relative_record;
use arche_core::pack::{PackKind, PackRecord, PushBundle, RefCommand};
use arche_core::{CommitHash, Hash32, Repository, SymbolHash};

pub fn push(repo: &Repository, force: bool) -> Result<()> {
    // The bundle upload and the remote's merge can be silent for longer than the idle
    // timeout, and a push that is killed mid-flight leaves the remote to expire the
    // session on its own (see `progress`).
    let progress = Progress::new("push");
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
        // The record trees are copied, and a pack is published in the remote's own format
        // rather than copied: see [`copy_record_trees`]. Every record is taken through
        // `Repository::adopt_record`, which records this operation's change the way a
        // network transfer's arrival does - the guard is held across the copy, so all of
        // them land in one recorded change and no listing computed before the push stays
        // the answer for the remote.
        copy_record_trees(repo, &remote)?;
        let branch = repo.current_branch()?;
        let name = format!("refs/heads/{branch}");
        let head = repo.head_commit()?;
        let expected = remote.ref_hash(&name)?;
        remote.update_ref_checked(&name, expected, head, force)?;
        // The branch has moved on the remote, so this workspace has to record that
        // move: the next push sends this ref as the branch's `expected`. It is written
        // here - before the comments, whose failure says nothing about the branch -
        // because a push that landed its branch and then failed would otherwise leave
        // a stale value no retry can satisfy ([`record_pushed_refs`]).
        record_pushed_branch(repo, &branch, head)?;
        // The answer is the remote's store after the merge, and the ids in it are
        // the ones the remote assigned. It is merged rather than installed: a comment
        // added, or a `resolve`/`clear` written, here while the push was in flight is
        // not in that answer and has to survive (see `Repository::import_comments`).
        let merged = remote.import_comments(&repo.export_comments()?, false)?;
        repo.import_comments(&merged, true)?;
        repack_quiet(&remote, "local push");
    }
    progress.set_phase("push (repack)");
    repack_quiet(repo, "push");
    Ok(())
}

/// The error a failed push reports, as one rule for both transports.
///
/// Both ends answer a refused push with the server's own text, and the one judgement
/// made on it is the hint for a branch that moved under the push: the ref a client
/// compares against is the one another client changed, and the fix is to pull and push
/// again. That text is the same over HTTP and over SSH, so it is turned into an error
/// in one place instead of in each transport - the two copies had already drifted
/// into different prefixes and would drift again.
pub(crate) fn push_failure(context: String, answer: &str) -> anyhow::Error {
    if answer.contains("ref refs/heads/") && answer.contains("changed") {
        anyhow::anyhow!("{context}{answer}\nremote branch changed; run `arche pull` and push again")
    } else {
        anyhow::anyhow!("{context}{answer}")
    }
}

pub(crate) fn build_push_bundle(repo: &Repository, force: bool) -> Result<PushBundle> {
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

    // What is sent is read record by record, by name. A record is content addressed, and
    // `Repository::record_bytes` serves it through that name whether it is loose or
    // inside a pack, so the cost of a push is the difference it carries - the commits
    // and objects above - and not the size of the repository. Listing the record trees
    // and decoding every pack to filter it afterwards (what this did before) read the
    // whole record set on every push: `repack_quiet` moves what arrived into packs
    // after the first push, so each push read those packs end to end and decoded every
    // record in them, holding the packs and their decoded records at once, to send a
    // few of them.
    let mut records = Vec::new();
    for hash in &commits {
        records.push(push_record(
            repo,
            &relative_record("commits", hash.0),
            PackKind::Commit,
            hash.0,
        )?);
    }
    for hash in &objects {
        records.push(push_record(
            repo,
            &relative_record("objects", hash.0),
            PackKind::Object,
            hash.0,
        )?);
    }
    // The symbols are the one part of a listing that no branch reaches, and the whole
    // set is sent: it is one answer per record set ([`Repository::symbol_record_listing`]),
    // not one walk of the symbol store per push.
    for relative in repo.symbol_record_listing()?.iter() {
        let name = relative.rsplit('/').next().unwrap_or_default();
        let hash = SymbolHash::from_hex(name)?;
        records.push(push_record(repo, relative, PackKind::Symbol, hash.0)?);
    }
    Ok(PushBundle { records, refs })
}

/// One record of a push, read under the path a listing names it at.
///
/// The bytes come from [`Repository::record_bytes`], which serves a loose record and one
/// inside a pack through the same name, so what a push holds is what it sends. An object
/// travels as the payload its pack record holds: `bundle_record` on the server puts the
/// `DSO2` prefix its loose file is stored with back on.
fn push_record(
    repo: &Repository,
    relative: &str,
    kind: PackKind,
    hash: Hash32,
) -> Result<PackRecord> {
    let bytes = repo
        .record_bytes(relative)?
        .with_context(|| format!("record {relative} is listed but cannot be read"))?;
    let payload = if kind == PackKind::Object && bytes.starts_with(b"DSO2") {
        bytes[4..].to_vec()
    } else {
        bytes
    };
    Ok(PackRecord {
        kind,
        hash,
        payload,
    })
}

/// Record the tips a push left on the remote as this workspace's remote-tracking refs.
///
/// `refs/remotes/origin/<branch>` is not only what a `checkout` of a branch this
/// repository has not worked on starts from: it is also the value a push sends as the
/// branch's `expected` ([`build_push_bundle`]), which the remote compares strictly. It
/// was written by clone/fetch/pull alone, so a push left it at the tip the branch had
/// *before* that push - and the branch's own move then looked like a move by another
/// client: the next push in the same workspace sent that stale value as `expected` and
/// was refused with `ref ... changed`, which the answer tells to repair with a
/// `pull` that only helps because the fetch it runs writes this ref. Two pushes with
/// no fetch between them are the normal case for one Foundry workspace (a review round
/// pushes once per stage), and a push whose branch landed but whose comment step failed
/// could not be retried at all.
///
/// What a push knows is exactly this: the remote applies the bundle's ref commands in
/// one transaction, so a non-2xx answer means none of them landed and a success means
/// the branch is at that command's `new`. The caller therefore records it as soon as
/// the branch has landed, and not after the comments.
///
/// The write is one step with the listing a transfer applies, so it takes
/// [`Repository::lock_remote_refs`] like [`FetchStaging::publish_and_point_at`] does: a
/// transfer holds that lock from reading the remote's branch set to writing the refs it
/// implies (including the prune of the branches it does not name), so a tip recorded
/// outside it can be overwritten with the value the listing had before this push, or
/// pruned as if the remote did not have the branch - which is the stale `expected` this
/// function exists to remove.
pub(crate) fn record_pushed_refs(repo: &Repository, bundle: &PushBundle) -> Result<()> {
    let _remotes = repo.lock_remote_refs()?;
    for command in &bundle.refs {
        record_pushed_branch_locked(repo, &command.branch, command.new)?;
    }
    Ok(())
}

/// Record one branch a push just published ([`record_pushed_refs`]). The local
/// transport does not build a bundle - it copies the record trees and moves the ref
/// itself - but the tip it leaves on the remote is the same fact, recorded under the
/// same lock.
pub(crate) fn record_pushed_branch(repo: &Repository, branch: &str, tip: CommitHash) -> Result<()> {
    let _remotes = repo.lock_remote_refs()?;
    record_pushed_branch_locked(repo, branch, tip)
}

/// [`record_pushed_branch`] with the remote-ref lock already held.
fn record_pushed_branch_locked(repo: &Repository, branch: &str, tip: CommitHash) -> Result<()> {
    repo.set_ref(&format!("refs/remotes/origin/{branch}"), tip)
}

use crate::local::copy_record_trees;
use crate::local::repack_quiet;
use crate::transport::http::http_push;
use crate::transport::is_http;
use crate::transport::is_ssh;
use crate::transport::ssh::ssh_push;

use crate::progress::Progress;
