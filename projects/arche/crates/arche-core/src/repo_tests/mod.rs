use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::Duration;

use tempfile::TempDir;

use super::*;
use crate::lifecycle::claim::{INITIALISATION_LEASE, Initialisation};
use crate::lifecycle::clone::CLONE_LEASE;
use crate::lifecycle::{ClaimOfADirectory, clone_leftover};
use crate::pack::PackRecord;
use crate::util::fanout_path;

mod comments;
mod documents;
mod gc;
mod init;
mod packs;
mod refs;
mod snapshots;
mod source;
mod technical;

/// The walk over a commit chain is there to check what one update brought, not
/// what the repository already holds: a push uploads the commits down to the
/// value it expected the ref to have and no further, so that value is where
/// the walk ends. Walking through the history below it would make every ref
/// update read the whole repository - under `refs.lock`, on the path a push, a
/// `PUT refs`, a `REFSET` and a `pull --rebase` all take.
/// Write a commit record whose parent is `parent`, made of the snapshot of `from`.
fn write_commit(repo: &Repository, from: Commit, parent: CommitHash, message: &str) -> CommitHash {
    let commit = Commit {
        parent: Some(parent),
        root: from.root,
        message: message.to_owned(),
        author: "client".to_owned(),
        timestamp: 0,
        objects: from.objects.clone(),
    };
    let hash = commit.hash();
    let path = crate::util::fanout_path(&repo.dir().join("commits"), hash.0);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, commit.encode()).unwrap();
    hash
}
