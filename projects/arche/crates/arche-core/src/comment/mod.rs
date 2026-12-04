//! Review comments, and the four things a comment store is made of.
//!
//! [`Comment`] and [`CommentFilter`] are the record and what a listing answers with; they live
//! here with the two rules every reader of a record needs - which branch a comment belongs to,
//! and which id a new comment gets.
//!
//! The other three units change for their own reasons and are kept apart: `codec` is the bytes on
//! disk and the versions they were written by, `merge` is the rule that decides which copy of a
//! comment wins when two workspaces each wrote one, and `store` is the one sequence a change goes
//! through (read it, change it, publish it, under the writer lock).

use std::time::{SystemTime, UNIX_EPOCH};

mod codec;
mod merge;
mod store;

pub use codec::MAX_CLOCK_SKEW;
pub use store::CommentStore;

/// A comment attached to a design object by qname.
///
/// Comments live outside the versioned object graph: they are not content
/// addressed, not part of commits or snapshots, and do not participate in the
/// property system. They are tagged with the branch they were written on so
/// push and fetch can synchronize a branch's review comments without mixing
/// comments from other branches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Comment {
    pub id: u64,
    pub branch: String,
    pub target: String,
    pub body: String,
    pub conclusion: String,
    pub resolved_by: String,
    pub resolved: bool,
    pub created_by: String,
    pub created_at: i64,
    pub updated_at: i64,
    /// Who wrote the state `updated_at` names.
    ///
    /// A merge keeps the state written last, so this is what says whose state that
    /// is - the clearer of a tombstone, the resolver of a conclusion, the author of
    /// a comment nobody has changed yet. Without it a merge result could not be
    /// attributed to anyone, and an overwritten state could not be told from one
    /// this workspace wrote.
    pub updated_by: String,
    /// Cleared comments stay as tombstones so the deletion is pushed and
    /// merged like any other comment state change.
    pub deleted: bool,
}

/// Which comments a listing answers with.
///
/// A comment is *resolved* when its reviewer wrote a conclusion, and *cleared* when a
/// workspace removed it - the tombstone that travels so the removal reaches the other
/// copies ([`CommentStore::clear`]), and the id [`CommentStore::restore`] takes. A
/// listing leaves the tombstones out, because a cleared comment is a state of the
/// record rather than something to read; a caller that needs the tombstones - the one
/// that has to name an id for `restore`, also when the clear arrived from another
/// workspace - asks for them with `cleared` set.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CommentFilter {
    /// Only the comments that still need an answer: open, and not cleared.
    pub open_only: bool,
    /// Include the cleared comments, as the tombstones they are.
    pub cleared: bool,
}

pub(super) fn comment_on_branch(comment: &Comment, branch: &str) -> bool {
    comment.branch.is_empty() || comment.branch == branch
}

pub(super) fn next_id(comments: &[Comment]) -> u64 {
    comments.iter().map(|comment| comment.id).max().unwrap_or(0) + 1
}

pub(super) fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or_default()
}

#[cfg(test)]
pub(super) mod fixtures {
    use std::fs;

    use tempfile::TempDir;

    use super::*;

    pub(super) fn comment(id: u64, body: &str, resolved: bool) -> Comment {
        Comment {
            id,
            branch: "main".to_owned(),
            target: "technical/app".to_owned(),
            body: body.to_owned(),
            conclusion: if resolved {
                "已处理".to_owned()
            } else {
                String::new()
            },
            resolved_by: if resolved {
                "agent".to_owned()
            } else {
                String::new()
            },
            resolved,
            created_by: "reviewer".to_owned(),
            created_at: 1,
            updated_at: 1,
            updated_by: if resolved {
                "agent".to_owned()
            } else {
                "reviewer".to_owned()
            },
            deleted: false,
        }
    }

    pub(super) fn store(temp: &TempDir) -> CommentStore {
        let tmp = temp.path().join("tmp");
        fs::create_dir_all(&tmp).unwrap();
        CommentStore::new(temp.path(), tmp)
    }
}
