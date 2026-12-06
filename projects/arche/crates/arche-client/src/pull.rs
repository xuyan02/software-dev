//! Bringing this branch up to date with the remote.
//!
//! A pull either leaves the branch in step with the remote on its own
//! ([`PullOutcome::Normal`], which also covers the pulls where there was nothing to apply)
//! or, for `--rebase --manual` on a branch whose local commits the remote does not have,
//! stops with the local work kept on a backup branch ([`PullOutcome::ManualRebase`]). A
//! branch that diverged and was not given `--rebase` is neither: it is an error, so a
//! caller is never handed a half-applied pull.

use std::collections::BTreeSet;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use arche_core::protocol::read_ref_file;
use arche_core::snapshot::Snapshot;
use arche_core::{CommitHash, Repository, SymbolHash};

use crate::fetch::transfer_carrying;
use crate::local::repack_quiet;
use crate::progress::Progress;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PullOutcome {
    /// The pull left the branch in step with the remote without asking the caller: the two
    /// tips were already the same; the local branch was ahead of the remote (nothing came
    /// in, and a later push fast-forwards the remote); the local branch had no remote
    /// counterpart yet (nothing came in, and a later push creates the remote branch); or the
    /// remote's commits were applied - by the fast-forward of a plain pull or the rebase of
    /// `--rebase`.
    Normal,
    /// The current branch was reset to the remote tip. Local work is preserved
    /// on `backup`; the caller should reapply it manually and commit.
    ManualRebase {
        backup: String,
        /// The local tip's changes since the common ancestor with the remote, as names to
        /// print: each differing qname is resolved to its name in this repository, the root
        /// qname is left out (there is no name to reapply), and one that does not resolve
        /// here is given as its hex.
        local_changes: Vec<String>,
    },
}

/// How many names a manual rebase tries for the branch that keeps the local work.
const BACKUP_NAME_ATTEMPTS: usize = 8;

/// The branch a manual rebase leaves the local tip on, created at that tip.
///
/// `rebase-backup/{branch}-{seconds}`, the name `help/remote.md` documents, is only as
/// unique as the clock: `agent-runtime` runs `pull --rebase` and `pull --rebase
/// --manual` back to back, so two rebases within the same second used to ask for the same
/// ref. `branch_create` refuses an existing name, so the second pull failed on the backup
/// (the local work untouched, and the user had to guess which branch to delete before
/// retrying), or - had it overwritten - the only record of the earlier local work would
/// have been replaced by the later one. The seconds stay, because that is the name the
/// help text describes; what makes the name unique is the local tip's short hash, which
/// is content addressed and therefore different for two different tips. The same tip
/// twice - two rebases of one workspace racing, which naming cannot rule out - is given
/// the next free numbered name.
fn backup_branch(repo: &Repository, branch: &str, tip: CommitHash) -> Result<String> {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or_default();
    let short = tip.0.to_hex();
    let base = format!("rebase-backup/{branch}-{seconds}-{}", &short[..12]);
    for attempt in 0..BACKUP_NAME_ATTEMPTS {
        let name = if attempt == 0 {
            base.clone()
        } else {
            format!("{base}-{}", attempt + 1)
        };
        // The existence test is the retry this needs: a rerun in the same second is what
        // the name used to collide on, and it is answered here rather than by the failed
        // create. A second process that takes the name between this test and the create
        // makes `branch_create` fail with "already exists", and that failure is reported:
        // the local work is still where it was, so nothing is lost by not retrying the
        // race.
        if repo.ref_hash(&format!("refs/heads/{name}"))?.is_some() {
            continue;
        }
        repo.branch_create(&name)?;
        return Ok(name);
    }
    bail!(
        "manual rebase: the local work of {branch} cannot be put on a backup branch: \
         {base} and its numbered names are all taken; delete one of them and run it again"
    )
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
    let branch = repo.current_branch()?;
    let progress = Progress::new("pull (fetch)");
    // The fetch merges the remote comment snapshot instead of installing it, so a
    // resolve/clear that has not been pushed yet survives the pull, and one another
    // workspace wrote comes in with it ([`Repository::import_comments`]).
    //
    // What follows reads `refs/remotes/origin/<branch>` as the remote's tip, and a
    // transfer that left the branch where it was has not read one: the ref is then the
    // value an earlier transfer wrote, and "equal to the local head", "ancestor of it"
    // and "descendant of it" all decide about a commit the remote is not at any more
    // ([`transfer_carrying`]).
    transfer_carrying(repo, &branch, "pull")?;
    progress.set_phase("pull (rebase)");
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
            let local_changes = local_snapshot_changes(repo, local_head, remote_head)?;
            let backup = backup_branch(repo, &branch, local_head)?;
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
///
/// "The remote does not have this branch" is an answer, not a failed read: the
/// fetch drops the remote-tracking ref of every branch the remote's ref listing no
/// longer names (`prune_remote_refs`), because Foundry deletes a branch after
/// every merge, so a `pull --discard` on such a branch finds no
/// `refs/remotes/origin/<branch>` at all. There is then no remote state to discard
/// the local branch for - the branch exists only here - so nothing is moved, and the
/// answer says which branch it was and that it is the remote that does not have it.
///
/// Reading the ref as one that must exist would instead fail after `fetch` already
/// changed the repository, with an error that says a ref is missing and not that
/// the branch is gone.
///
/// That answer is still a failure and not a second kind of success: the exit code of
/// `arche pull --discard` is the whole of its answer to the command line (`arche` runs it
/// and lets the error set the exit code), and a command that exits 0 after doing nothing
/// reports a workspace that is still on the local branch commit, index and worktree
/// changes. The caller is the one that can decide what to do with "the remote does not
/// have the branch" - create it again or report it - so it is told, rather than being told
/// the discard happened.
///
/// "The remote names this branch, and the transfer did not carry it" is a third
/// answer, and the one that has to be told apart: a ref is only pointed at a tip the
/// transfer carried from a listing computed from that tip
/// (`FetchStaging::publish_and_point_at`), so a branch that moved under the
/// transfer, and every branch of a transfer that lost a record, leave
/// `refs/remotes/origin/<branch>` at the value an earlier transfer wrote
/// (`FetchTransfer::stale`). Resetting the local branch, index and worktree to that
/// value would throw the local commits away and land on a commit the remote is not
/// at any more, without saying anything - so this command fails instead, and says
/// what to run again. Nothing in the repository is moved before that decision.
///
/// The transfer is also scoped to this branch (`transfer_carrying`): a discard
/// reads one ref and moves one branch, so a listing of every record - whose
/// `complete` answers for the repository rather than for this branch, and whose walk
/// carries branches this command does not touch - would both judge it by the wrong
/// listing and make one branch's reset pay for the whole repository.
pub fn pull_discard(repo: &Repository) -> Result<()> {
    // The transfer below is the same whole-repository one `pull` runs, so it reports a
    // heartbeat for the same reason.
    let progress = Progress::new("pull --discard (fetch)");
    let branch = repo.current_branch()?;
    transfer_carrying(repo, &branch, "pull --discard")?;
    let Some(remote_head) = repo.ref_hash(&format!("refs/remotes/origin/{branch}"))? else {
        bail!(
            "pull --discard: the remote does not have branch {branch}, so there is no remote \
             tip to reset to; the local branch, index and worktree are unchanged"
        );
    };
    repo.set_ref(&format!("refs/heads/{branch}"), remote_head)?;
    progress.set_phase("pull --discard (reset)");
    repo.adopt_commit(remote_head)?;
    repack_quiet(repo, "pull --discard");
    Ok(())
}

/// Rebase the current branch onto another branch of the remote.
///
/// `pull --rebase` only carries the remote commits of the *same* branch, so a branch
/// that fell behind the branch its merge request targets never learns about the
/// target's commits. Merging is a fast-forward, which needs the target to be an
/// ancestor of the source; rebasing the source onto the target is what makes that
/// true again. The objects are merged by the same three-way merge `pull --rebase`
/// uses (`Repository::rebase_onto`), so an object changed on both sides is an error
/// naming the qname rather than a silent overwrite.
pub fn pull_onto(repo: &Repository, onto: &str) -> Result<PullOutcome> {
    let onto = onto.trim();
    if onto.is_empty() {
        bail!("pull --onto needs a branch name");
    }
    let head = repo.head_snapshot()?;
    if repo.index_snapshot()?.as_ref() != &head || repo.worktree_snapshot()?.as_ref() != &head {
        bail!("index or worktree has local changes; commit or reset first");
    }
    let progress = Progress::new("pull --onto (fetch)");
    // The transfer is scoped to the branch being rebased onto: that is the ref this
    // command reads, and every object it needs hangs off that tip.
    transfer_carrying(repo, onto, "pull --onto")?;
    let Some(upstream) = repo.ref_hash(&format!("refs/remotes/origin/{onto}"))? else {
        bail!("pull --onto: the remote has no branch {onto} to rebase onto");
    };
    progress.set_phase("pull --onto (rebase)");
    repo.rebase_onto(upstream)?;
    repack_quiet(repo, "pull --onto");
    Ok(PullOutcome::Normal)
}
