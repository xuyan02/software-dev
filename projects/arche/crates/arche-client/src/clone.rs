//! A clone: a new repository claimed, filled from another one, and given up as whole as
//! its claim if anything fails.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use arche_core::CommitHash;
use arche_core::Repository;
use arche_core::pack::PackKind;
use arche_core::protocol::{read_ref_file, validate_branch_name};
use arche_core::repo::{ARCHE_DIR, DEFAULT_BRANCH};

/// The directory a clone creates, while the clone may still fail.
///
/// A clone's first action is [`Repository::clone_claiming`], which makes `.arche` under
/// an initialisation's claim and takes the clone's own lease on it
/// ([`CloneLease`]); the transfer, the branches it completes and the branches it points
/// all follow that call and can fail. Every one of those errors asks the caller to run
/// the clone again, and a rerun only works in a directory that holds no repository:
/// `init` answers `.arche already exists`, and the leftover opens as a repository
/// ([`Repository::open`]), so nothing but the clone's lease tells it apart from a clone
/// that finished. What a clone that returns an error created is therefore taken back -
/// and what a clone that was killed created is taken back by the rerun, which finds the
/// lease free and reads the directory as that clone's leftover ([`CloneLease`]).
///
/// What it created is what it made itself, told by the two steps that make it: the
/// root ([`Self::claim_root`]) and the claim on `.arche` ([`Self::claimed`]), each of
/// them one atomic `create_dir` rather than a look at the directory before the clone
/// runs. A clone is not alone in a directory - `arche clone` twice, an `arche init`, or
/// a retry a preparer started next to a hand-run clone - and a look is an answer the
/// other process invalidates by making the repository in between, after which the
/// cleanup of the one that failed would remove the directory the one that is still
/// running is writing into.
///
/// A build that fails *inside* `clone_claiming` - the skeleton or the bootstrap commit
/// cannot be written - is taken back by that call's own claim, so there is nothing here
/// to record for it: this guard only holds what a *finished* build left behind when a
/// later step of the clone failed.
///
/// A finished build is a repository, so a command can be working in it by the time the
/// clone fails - an `arche fetch`, an `arche status`, a rerun that read it as somebody's
/// repository. The removal is taken under the directory's use alone
/// ([`arche_core::take_back_a_build_nobody_is_using`]): what such a command is writing into
/// is not this clone's to delete, and the directory is left for the rerun, which takes it
/// back once the command is done.
pub(crate) struct CloneCleanup {
    /// The `.arche` directory, once this clone is the one that made it.
    dir: Option<PathBuf>,
    /// The root, when the clone made that too.
    root: Option<PathBuf>,
}

impl CloneCleanup {
    /// Nothing made yet: only [`Self::claim_root`] and [`Self::claimed`] say a
    /// directory is this clone's to remove.
    pub(crate) fn new() -> Self {
        Self {
            dir: None,
            root: None,
        }
    }

    /// Make the target directory, when it is not there yet.
    ///
    /// `create_dir` answers "is this directory mine" in one step, so a root another
    /// clone made is never removed here. A nested target whose parents are missing is
    /// left to `init_claiming` and is not a root this clone then removes.
    fn claim_root(&mut self, path: &Path) -> Result<()> {
        match fs::create_dir(path) {
            Ok(()) => self.root = Some(path.to_path_buf()),
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::AlreadyExists | std::io::ErrorKind::NotFound
                ) => {}
            Err(error) => {
                return Err(error).with_context(|| format!("create {}", path.display()));
            }
        }
        Ok(())
    }

    /// The `.arche` directory the clone's own claim made.
    ///
    /// Reaching this is the answer "the claim this clone made is a finished
    /// repository": a claim `clone_claiming` could not fill was taken back before it
    /// returned. A claim the clone filled may have been the `.arche` a killed
    /// initialisation or a killed clone left - `clone_claiming` takes that leftover
    /// over rather than answering `already exists` - and it is the clone's to remove
    /// for the same reason: nobody else owns it.
    fn claimed(&mut self, path: &Path) {
        self.dir = Some(path.join(ARCHE_DIR));
    }

    /// Keeps what the clone created: it finished.
    pub(crate) fn keep(mut self) {
        self.dir = None;
        self.root = None;
    }
}

impl Drop for CloneCleanup {
    fn drop(&mut self) {
        // The root goes whether or not this clone made `.arche`: a clone that failed to
        // claim `.arche` still made the root it was to build in, and leaving that behind
        // is exactly the leftover the rerun has to get past. `remove_dir` only removes a
        // directory that is empty, so a root another process has since put a repository
        // in is left alone.
        if let Some(dir) = self.dir.take() {
            // The clone's own error is the one the caller reads: a directory that cannot
            // be removed leaves what a failed clone left before this guard existed. The removal is
            // taken under the directory's use ([`arche_core::take_back_a_build_nobody_is_using`]):
            // a command that opened the repository this clone published works in it, and what it is
            // writing into is not this failed clone's to delete - the directory stays, and the rerun
            // the caller is told to make takes it back once that command is done.
            let _ = arche_core::take_back_a_build_nobody_is_using(&dir);
        }
        if let Some(root) = self.root.take() {
            let _ = fs::remove_dir(&root);
        }
    }
}

pub fn clone_from(
    remote_path: &str,
    dir: impl AsRef<Path>,
    branch: Option<&str>,
) -> Result<Repository> {
    let path = dir.as_ref().to_path_buf();
    // A clone carries the whole repository and ends with a repack of it, so it is the
    // longest silent command there is (`agentd` ends a command after five minutes
    // without output, and Foundry clones for every new workspace).
    let progress = Progress::new("clone");
    // Whatever this clone creates under `path` is dropped again unless it finishes:
    // the directory it makes is not a repository anyone can use, and the error paths
    // below tell the caller to run the same clone again.
    let mut created = CloneCleanup::new();
    if is_http(remote_path) || is_ssh(remote_path) {
        created.claim_root(&path)?;
        // The clone's claim on the directory it makes, and nothing less: a `.arche`
        // that is already there is somebody else's (another clone, an `arche init`),
        // and this clone has nothing to build it around - except the leftovers of an
        // initialisation or a clone that was killed, which `clone_claiming` fills (a
        // free claim) or takes back (a clone lease no clone holds any more).
        let Some((repo, lease)) = Repository::clone_claiming(&path, None)? else {
            bail!("{} already exists", path.join(ARCHE_DIR).display());
        };
        created.claimed(&path);
        repo.set_remote(remote_path)?;
        let repo = Repository::open(&path)?;
        // The branch this clone is to be built around: a remote that does not name it
        // has nothing to build, and that is not a transfer to take again.
        let transfer = if is_http(remote_path) {
            http_fetch(&repo, remote_path, None)?
        } else {
            ssh_fetch(&repo, remote_path, None)?
        };
        if let Some(source) = transfer.source.clone() {
            repo.set_source_url(&source)?;
        }
        if let Some(branch) = branch
            && !transfer.refs.iter().any(|(name, _)| name == branch)
        {
            bail!("remote branch {branch} not found");
        }
        if branch.is_none() && transfer.refs.is_empty() {
            bail!("remote has no branches");
        }
        // The transfer is the listing of every record, so it named every branch the
        // remote had and pointed a ref only at the ones it carried. The others are taken
        // again here, before this repository is built around those refs - and so is every
        // branch the remote created while one of them was being repaired: a branch left
        // behind has no `refs/remotes/origin/<branch>` and is not in `remote_branches`,
        // and nothing in a fresh directory tells that apart from a branch the remote does
        // not have - a `checkout` of it would then say "branch <name> does not exist"
        // about a branch the remote has, and only another `arche fetch` would correct it.
        // A clone, unlike a fetch, is over at that point.
        complete_every_branch(&repo, "clone", transfer)?;
        // The branches the refs name now, after the transfers completed them: every one
        // of them is the remote's tip, which is what the local branches are pointed at.
        let branches = repo.remote_branches()?;
        let wanted = match branch {
            Some(branch) => branches.iter().find(|(name, _)| name == branch),
            None => branch_to_build_around(&branches),
        };
        let Some((branch, hash)) = wanted.map(|(name, hash)| (name.clone(), *hash)) else {
            match branch {
                Some(branch) => bail!(
                    "clone: the remote stopped naming branch {branch} while the clone ran; \
                     run `arche clone` again"
                ),
                None => bail!(
                    "clone: the remote stopped naming every branch while the clone ran; \
                     run `arche clone` again"
                ),
            }
        };
        // Repository::init creates a bootstrap main branch. Point every local
        // branch at the remote commit so a subsequent push does not send a
        // stale, non-fast-forward branch.
        for (name, remote_hash) in &branches {
            repo.set_ref(&format!("refs/heads/{name}"), *remote_hash)?;
        }
        repo.set_ref(&format!("refs/heads/{branch}"), hash)?;
        // `Repository::init` created a bootstrap `main`, which is part of this
        // repository's branch set only when the remote names it. Leaving it behind made
        // the clone claim a branch the remote does not have: `arche branch list` named
        // it, `arche checkout main` landed on the bootstrap commit (every object gone),
        // and a `push` from it created `main` on the remote at that commit.
        if !branches.iter().any(|(name, _)| name == DEFAULT_BRANCH) {
            repo.delete_ref(&format!("refs/heads/{DEFAULT_BRANCH}"))?;
        }
        // `refs/remotes/origin/*` is written under the lock every writer of that
        // batch takes (`Repository::lock_remote_refs`; see
        // `FetchStaging::publish_and_point_at`, `point_at_listing` and the push
        // side's `record_pushed_refs`): the lock covers "read the remote's
        // listing, then point and prune from it", and a clone writing these refs
        // outside it can overwrite a tip another command (an `arche fetch` in the
        // same directory) read before its own write, or have this ref pruned as
        // if the remote did not have the branch.
        {
            let _remotes = repo.lock_remote_refs()?;
            repo.set_ref(&format!("refs/remotes/origin/{branch}"), hash)?;
        }
        repo.set_head(&branch)?;
        repo.adopt_commit(hash)?;
        progress.set_phase("clone (repack)");
        repack_quiet(&repo, "clone");
        let cloned = Repository::open(&path)?;
        // The repository it published is the one that stays: the lease says the clone
        // finished before it is taken down, so no rerun reads this directory as the
        // leftover of a clone that was killed ([`CloneLease::finish`]).
        lease.finish();
        created.keep();
        return Ok(cloned);
    }

    let remote = Repository::open(remote_path)?;
    let branch = branch.unwrap_or(&remote.current_branch()?).to_owned();
    // `branch` names `refs/heads/{branch}` below, and it comes from the command
    // line or from the other repository's HEAD.
    validate_branch_name(&branch)?;
    // The branch is one ref of the other repository, and a branch it does not have is
    // the mistake a clone is most often run with: read here, before the directory is
    // made, so that answer has nothing to undo.
    let remote_head = read_ref_file(remote.dir(), &format!("refs/heads/{branch}"))?;
    created.claim_root(&path)?;
    // The same claim as in the transport branch: the `.arche` this clone removes if it
    // fails is the one its own claim made - a filled leftover of a killed
    // initialisation included, which is nobody else's - and the clone's lease covers
    // the copy below, the longest step here and the one a kill leaves a repository
    // without the remote's refs in.
    let Some((repo, lease)) = Repository::clone_claiming(&path, remote.source_url())? else {
        bail!("{} already exists", path.join(ARCHE_DIR).display());
    };
    created.claimed(&path);
    // Same window as a fetch: the trees are copied before the refs and the
    // index/worktree that make the records reachable are published. The ref lock is
    // taken before the record guard, which is the order `fetch` uses on both of its
    // transports; the other order let a clone and an `arche fetch` in the same
    // directory wait for each other forever.
    let held = repo.lock_remote_refs()?;
    let records = repo.write_guard()?;
    // The record trees are copied, and the remote's packs are published in this
    // repository's own format rather than copied: see [`copy_record_trees`]. Each record
    // is taken through `Repository::adopt_record`, which records this operation's change
    // the way a network arrival does, so the guard held above covers one recorded change.
    copy_record_trees(&remote, &repo)?;
    // Every branch of the remote repository, as the transport branch gets them from a
    // transfer that carried every name: `copy_tree` carried every record tree, so a branch
    // left out here is one this repository has the commits of but does not name - no
    // `refs/heads`, no `refs/remotes/origin/<branch>` - which makes `arche checkout` say
    // "branch <name> does not exist" about a branch the remote has, and makes the
    // `refs/remotes/origin/<branch>` check an agent's preparation makes answer that the
    // remote does not have it. The one rule for what a ref may name holds here too
    // ([`point_at_listing`]): a branch is pointed at only when its commit record is here.
    for (name, hash) in remote.branch_refs()? {
        if !repo.has_record(PackKind::Commit, hash.0)? {
            continue;
        }
        repo.set_ref(&format!("refs/heads/{name}"), hash)?;
    }
    // The branch this clone was asked for is read before the copy, so its tip is the one
    // the listing above may have moved past since: it is what the caller asked for.
    repo.set_ref(&format!("refs/heads/{branch}"), remote_head)?;
    // `Repository::init` created a bootstrap `main`; a clone's branch set is the
    // remote's, so a `main` the remote does not name is removed (see the transport
    // branch above).
    if !remote
        .branch_refs()?
        .iter()
        .any(|(name, _)| name == DEFAULT_BRANCH)
    {
        repo.delete_ref(&format!("refs/heads/{DEFAULT_BRANCH}"))?;
    }
    // Both remote-tracking writes happen under the lock that owns that batch, as in the
    // transport branch above.
    for (name, hash) in remote.branch_refs()? {
        if !repo.has_record(PackKind::Commit, hash.0)? {
            continue;
        }
        repo.set_ref(&format!("refs/remotes/origin/{name}"), hash)?;
    }
    repo.set_ref(&format!("refs/remotes/origin/{branch}"), remote_head)?;
    drop(records);
    drop(held);
    repo.import_comments(&remote.export_comments()?, true)?;
    if branch != DEFAULT_BRANCH {
        repo.set_head(&branch)?;
    }
    repo.adopt_commit(remote_head)?;
    repo.set_remote(remote_path)?;
    progress.set_phase("clone (repack)");
    repack_quiet(&repo, "clone");
    let cloned = Repository::open(&path)?;
    // The repository it published is the one that stays, as in the transport branch.
    lease.finish();
    created.keep();
    Ok(cloned)
}

use crate::fetch::complete_every_branch;
use crate::local::copy_record_trees;
use crate::local::repack_quiet;
use crate::progress::Progress;
use crate::transport::http::http_fetch;
use crate::transport::is_http;
use crate::transport::is_ssh;
use crate::transport::ssh::ssh_fetch;

/// The branch a clone that was not told one is built around.
///
/// A transport names the branches the remote has and nothing about which of them the remote
/// itself is on: a ref listing is a set of names, so "the first branch" is "the first name",
/// and `code/<task-id>` sorts before `main`. A fresh clone of a repository shaped that way -
/// `main` and one branch per task - would then land on a task's branch, and the `arche push`
/// after it pushes the branch a workspace is on ([`crate::push`]), so the commit a user meant
/// for `main` would move somebody else's branch. [`DEFAULT_BRANCH`] is the branch `arche
/// init` bootstraps and the one a server protects by default, so it is the answer whenever
/// the remote has it; a remote whose branches are all named otherwise is still clonable, and
/// the fallback is the first name its listing gives. A remote on a path is read directly
/// instead: its `HEAD` says which branch it is on ([`Repository::current_branch`]).
fn branch_to_build_around(branches: &[(String, CommitHash)]) -> Option<&(String, CommitHash)> {
    branches
        .iter()
        .find(|(name, _)| name == DEFAULT_BRANCH)
        .or_else(|| branches.first())
}
