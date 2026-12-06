//! The write direction: what this repository sends, the records it stages, the refs it
//! asks to move, and what it remembers of what the remote answered.

use std::collections::HashSet;

use anyhow::{Context, Result};
use arche_core::listing::relative_record;
use arche_core::pack::{PackKind, PackRecord, PushBundle, RefCommand};
use arche_core::{CommitHash, Hash32, Repository, SymbolHash};

use crate::local::LocalCopy;
use crate::local::repack_quiet;
use crate::progress::Progress;
use crate::transport::http::http_push;
use crate::transport::is_http;
use crate::transport::is_ssh;
use crate::transport::ssh::ssh_push;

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
        // A same-host push is a same-host transfer in the write direction: the other end
        // opened, its record guard held across the copy, each record taken the way a
        // network transfer's arrival is - one owner for that is [`LocalCopy`]. What this
        // direction then does is its own: move the branch's ref, record the tip it left,
        // and merge the comments the other way round.
        let copy = LocalCopy::writing(repo, Repository::open(remote_url)?)?;
        let remote = copy.remote();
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
        // The answer is the other end's store after the merge, and the ids in it are
        // the ones it assigned ([`LocalCopy::finish_writing`]); the other end is packed
        // after that, because what it took is loose until it is.
        let remote = copy.finish_writing(repo)?;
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

    // Send only what the remote does not already have, and stop the walk at the commits
    // this workspace knows it has: the tips of `refs/remotes/origin/*`, plus the ref
    // update's own `expected` when it names one. The two used to be one value - the walk
    // stopped at `expected` - so a new branch (`expected == ZERO`, the value the remote
    // must still have) had `hash.is_zero()` as its only stop: the first push of a
    // `code/<task-id>` branch, created from `main` in a workspace that has
    // `refs/remotes/origin/main`, read and uploaded the whole history, every commit and
    // every object of every snapshot. The cost of that push was the size of the
    // repository, and a repository whose history is larger than the server's
    // `MAX_BUNDLE_BODY` could never push the branch at all - no `force` would help,
    // because the bundle is what the server refuses. What the remote has is what its refs
    // name, so that is where the walk stops; the value the remote must still have in the
    // ref is `ZERO` and stays that ([`RefCommand::expected`]).
    //
    // The walk goes down the parents, so the first known commit it reaches is the deepest
    // one on this history; no ancestor test is needed, because a commit that is not an
    // ancestor of `new` is never reached by it.
    //
    // A stop point is a commit this workspace knows the remote serves, and a ref may only
    // name a commit the remote serves in full: every object its snapshot names is there
    // too (design §14.3). The objects of that commit therefore need not travel again -
    // what is sent is the difference this branch adds, which is what makes a push cost
    // what it publishes instead of what the repository holds. The remote-tracking refs are
    // as old as the last transfer: if one names a tip the remote no longer serves (another
    // client force-pushed that branch and the remote collected the objects), this push is
    // refused for the records it did not send, and the `arche pull` that repairs the ref
    // is the same repair the "ref changed" answer asks for.
    //
    // Symbols are small, shared across branches and not reachable from any ref; send them
    // all.
    let mut known: HashSet<CommitHash> = repo
        .remote_branches()?
        .into_iter()
        .map(|(_, tip)| tip)
        .collect();
    if !expected.is_zero() {
        known.insert(expected);
    }
    let mut commits = HashSet::new();
    let mut objects = HashSet::new();
    // The objects of the commit the walk stops at: the remote serves them (see above).
    let mut served_objects: HashSet<Hash32> = HashSet::new();
    let mut cursor = Some(new);
    while let Some(hash) = cursor {
        if hash.is_zero() {
            break;
        }
        if known.contains(&hash) {
            let commit = repo.read_commit(hash)?;
            served_objects.insert(commit.root.0);
            served_objects.extend(commit.objects.iter().map(|(_, object)| object.0));
            break;
        }
        if !commits.insert(hash) {
            break;
        }
        let commit = repo.read_commit(hash)?;
        objects.insert(commit.root);
        for (_, object) in &commit.objects {
            objects.insert(*object);
        }
        cursor = commit.parent;
    }
    objects.retain(|object| !served_objects.contains(&object.0));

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clone::clone_from;
    use arche_core::pack::encode_bundle;
    use std::path::PathBuf;

    /// A push publishes a branch and records the tip it left on the remote: that ref is
    /// what the next push sends as the branch's `expected`, so a workspace that pushed
    /// and did not fetch in between would otherwise judge its own move as another
    /// client's and be refused.
    #[test]
    fn a_local_push_records_the_tip_it_left_on_the_remote() {
        use tempfile::TempDir;

        let remote_dir = TempDir::new().unwrap();
        let remote = Repository::init(remote_dir.path()).unwrap();
        remote.create_technical_system("app").unwrap();
        remote.add_all().unwrap();
        remote.commit_index("init", true).unwrap();
        let workspace = TempDir::new().unwrap();
        let repo = clone_from(
            remote_dir.path().to_str().unwrap(),
            workspace.path().join("clone"),
            Some("main"),
        )
        .unwrap();
        repo.create_technical_system("main").unwrap();
        repo.add_all().unwrap();
        let head = repo.commit_index("init", true).unwrap();

        push(&repo, false).unwrap();
        assert_eq!(
            remote.ref_hash("refs/heads/main").unwrap(),
            Some(head),
            "the push did not move the remote branch"
        );
        assert_eq!(
            repo.ref_hash("refs/remotes/origin/main").unwrap(),
            Some(head),
            "the push did not record the tip it left on the remote"
        );

        // A second push with no fetch in between publishes nothing and is not refused.
        repo.comment_add("technical/main", "一条评论").unwrap();
        push(&repo, false).unwrap();
    }

    /// A push from a local path copies record trees, and a pack is the one file it must not
    /// copy: the pack's format belongs to the repository that holds it, so a workspace holding
    /// the current (indexed) packs pushing into a repository prepared with
    /// `arche repack --legacy` would leave that repository with a v2 pack its server cannot read,
    /// while the push reports success. What the push carries is published in the remote's format
    /// instead.
    #[test]
    fn a_local_push_writes_the_packs_it_carries_in_the_remotes_format() {
        use tempfile::TempDir;

        fn packs_of(repo: &Repository) -> Vec<PathBuf> {
            let dir = repo.dir().join("packs");
            std::fs::read_dir(&dir)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .collect()
        }

        let remote_dir = TempDir::new().unwrap();
        let remote = Repository::init(remote_dir.path()).unwrap();
        remote.create_technical_system("app").unwrap();
        remote.add_all().unwrap();
        remote.commit_index("init", true).unwrap();
        // The remote is prepared for a server that cannot read the indexed pack.
        assert!(remote.repack_legacy().unwrap() > 0);

        let workspace = TempDir::new().unwrap();
        let repo = clone_from(
            remote_dir.path().to_str().unwrap(),
            workspace.path().join("clone"),
            Some("main"),
        )
        .unwrap();
        // A clone holds the current format itself: a repository's packs are its own format, and
        // reading a repository prepared the other way does not convert the reader either.
        assert!(
            packs_of(&repo)
                .iter()
                .all(|path| arche_core::pack::is_indexed(path).unwrap()),
            "the clone was not written in the current format"
        );

        repo.create_technical_system("main").unwrap();
        repo.add_all().unwrap();
        let head = repo.commit_index("init", true).unwrap();
        push(&repo, false).unwrap();

        assert_eq!(
            remote.ref_hash("refs/heads/main").unwrap(),
            Some(head),
            "the push did not move the remote branch"
        );
        let packs = packs_of(&remote);
        assert!(!packs.is_empty());
        assert!(
            packs
                .iter()
                .all(|path| !arche_core::pack::is_indexed(path).unwrap()),
            "the push carried the workspace's pack format onto a remote prepared for v1"
        );
        let carried = repo.find_by_qname("technical/main").unwrap();
        assert!(
            remote.has_record(PackKind::Object, carried.0).unwrap(),
            "the object the push carried is not served by the remote"
        );
    }

    /// The tip a push records is another answer about the remote's branch set, so it is
    /// written in the same step a transfer applies a listing: a lock held by a transfer
    /// from reading the refs to writing them keeps the push waiting, instead of letting
    /// the transfer overwrite (or prune) a tip the push has already published.
    #[test]
    fn recording_a_pushed_tip_waits_for_the_lock_the_refs_are_read_under() {
        use std::sync::mpsc;
        use std::time::Duration;
        use tempfile::TempDir;

        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let head = repo.head_commit().unwrap();

        // A transfer holds the lock from the moment it reads the remote's refs.
        let remotes = repo.lock_remote_refs().unwrap();
        let (done, finished) = mpsc::channel();
        let writer = repo.clone();
        let recorder = std::thread::spawn(move || {
            let result = record_pushed_branch(&writer, "code/task", head);
            done.send(()).unwrap();
            result
        });
        assert!(
            finished.recv_timeout(Duration::from_millis(200)).is_err(),
            "the pushed tip was recorded while a transfer held the lock it reads refs under"
        );
        drop(remotes);
        finished
            .recv_timeout(Duration::from_secs(30))
            .expect("the pushed tip was never recorded once the lock was released");
        recorder.join().unwrap().unwrap();
        assert_eq!(
            repo.ref_hash("refs/remotes/origin/code/task").unwrap(),
            Some(head),
            "the tip the push published was not recorded"
        );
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

    /// A push of a new branch carries what the branch adds, not the repository it was
    /// created in. The ref update still names `ZERO` as the value the remote must have for
    /// the branch (it has none), but that value used to be the walk's stop as well: with
    /// `ZERO` as the only stop, the first push of a `code/<task-id>` branch - created from
    /// `main` in a workspace that has `refs/remotes/origin/main` - read and uploaded every
    /// commit of the history and every object of their snapshots. The cost of that push was
    /// the size of the repository, and a repository whose history is larger than the
    /// server's `MAX_BUNDLE_BODY` could never push the branch at all.
    ///
    /// The walk now stops at the tips this workspace knows the remote has, and the objects
    /// that tip's commit names need not travel again either: a ref may only name a commit
    /// whose snapshot the remote serves in full (design §14.3). What is asserted here is
    /// the difference: one commit, and none of the objects the remote's `main` already
    /// names.
    #[test]
    fn a_push_of_a_new_branch_uploads_what_the_branch_adds() {
        use tempfile::TempDir;

        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        repo.create_technical_system("main").unwrap();
        repo.add_all().unwrap();
        let main = repo.commit_index("on main", false).unwrap();
        // What an earlier transfer left: the remote's `main`, and the objects it serves.
        repo.set_ref("refs/remotes/origin/main", main).unwrap();
        // The branch a task pushes: created from `main`, one commit of its own.
        repo.branch_create("code/task").unwrap();
        repo.checkout("code/task", false).unwrap();
        let (_, added) = repo.create_technical_system("on-task").unwrap();
        repo.add_all().unwrap();
        let tip = repo.commit_index("on task", false).unwrap();

        let bundle = build_push_bundle(&repo, false).unwrap();
        assert_eq!(bundle.refs.len(), 1);
        assert_eq!(bundle.refs[0].branch, "code/task");
        assert_eq!(
            bundle.refs[0].expected,
            CommitHash::ZERO,
            "the value the remote must have for a new branch changed with the walk's stop"
        );
        assert_eq!(bundle.refs[0].new, tip);
        let commits: Vec<Hash32> = bundle
            .records
            .iter()
            .filter(|record| record.kind == PackKind::Commit)
            .map(|record| record.hash)
            .collect();
        assert_eq!(
            commits,
            vec![tip.0],
            "the push carried the history the remote already has (`main` included)"
        );
        let main_objects = repo.read_commit(main).unwrap().objects;
        for (_, object) in &main_objects {
            assert!(
                !bundle
                    .records
                    .iter()
                    .any(|record| record.kind == PackKind::Object && record.hash == object.0),
                "an object the remote's `main` already names was uploaded again"
            );
        }
        assert!(
            bundle
                .records
                .iter()
                .any(|record| record.kind == PackKind::Object && record.hash == added.0),
            "an object the branch added was not uploaded"
        );
    }

    /// A push reads the records it sends by name, so a record that lives in a pack - what
    /// every record of a repository that has been pushed or fetched is - is carried
    /// without the pack: what the bundle holds is the commits and objects the branch
    /// reaches and the symbol store, and nothing of the repository's size.
    #[test]
    fn a_push_bundle_is_read_by_record_name_out_of_the_pack() {
        use tempfile::TempDir;

        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        repo.create_technical_system("packed").unwrap();
        repo.add_all().unwrap();
        let tip = repo.commit_index("packed", false).unwrap();
        // Every record of the commit is in one pack from here on: the loose files the old
        // bundle builder scanned are gone.
        repo.repack().unwrap();
        let (qname, object) = {
            let qname = SymbolHash::of("technical/packed");
            (
                qname,
                repo.find_by_qname(&repo.resolve(qname).unwrap()).unwrap(),
            )
        };

        let bundle = build_push_bundle(&repo, false).unwrap();
        assert_eq!(bundle.refs.len(), 1);
        assert_eq!(bundle.refs[0].new, tip);
        let record = |kind: PackKind, hash: Hash32| {
            bundle
                .records
                .iter()
                .find(|record| record.kind == kind && record.hash == hash)
                .unwrap_or_else(|| panic!("{kind:?} {hash:?} is not in the bundle"))
        };
        assert!(!record(PackKind::Commit, tip.0).payload.is_empty());
        assert!(!record(PackKind::Object, object.0).payload.is_empty());
        assert!(
            bundle
                .records
                .iter()
                .any(|record| record.kind == PackKind::Symbol && record.hash == qname.0),
            "the symbol store is sent whole"
        );
        // An object travels as the payload of its pack record, not as the loose file:
        // the server puts the `DSO2` prefix back on (`bundle_record`).
        assert!(
            !bundle
                .records
                .iter()
                .any(|record| record.payload.starts_with(b"DSO2")),
            "an object payload carried its loose file prefix"
        );
        assert!(
            !bundle
                .records
                .iter()
                .any(|record| record.kind == PackKind::Pack),
            "the pack itself was sent instead of the records it holds"
        );
        // What the bundle encodes is what the remote decodes: the same records arrive
        // under the same names.
        let decoded = arche_core::pack::decode_bundle(&encode_bundle(&bundle)).unwrap();
        assert_eq!(decoded.records.len(), bundle.records.len());
    }
}
