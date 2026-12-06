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

use anyhow::{Context, Result};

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

/// Whether a comment recorded against `recorded` is visible on `branch`.
///
/// The rule of [`comment_on_branch`], for a caller that holds the branch a comment was
/// recorded under rather than the comment itself.
pub(crate) fn branch_is_visible(recorded: &str, branch: &str) -> bool {
    // A record written before v4 has no `branch` field and is read with an empty one
    // ([`codec::decode_comments`]): "empty" therefore means "older than the branch marker",
    // and such a comment counts for every branch - which is why this is a rule of the
    // filter and not a missing comparison. It is the condition `list_filtered` and `clear`
    // filter by.
    recorded.is_empty() || recorded == branch
}

pub(super) fn comment_on_branch(comment: &Comment, branch: &str) -> bool {
    branch_is_visible(&comment.branch, branch)
}

/// The id a new comment gets: one past the largest id in the table.
///
/// An id is not a number this process counted up to: it is read out of a table that
/// another end wrote ([`codec::decode_comments_at`] reads it verbatim, and
/// [`merge::merge_comments`] keeps the remote id), so the largest one can be
/// [`u64::MAX`]. Adding one to that is not a new id - in a debug build it panics, in a
/// release build it wraps to zero and hands the next comment an id the table already
/// uses - so the one past the largest is asked for with [`id_after`], which reports
/// the exhausted space instead. `MergeStore::next_id` is the same
/// question asked of a merge in progress, and answers it the same way.
pub(super) fn next_id(comments: &[Comment]) -> Result<u64> {
    id_after(comments.iter().map(|comment| comment.id).max())
}

/// One past `largest`, the largest id a table or a merge holds.
///
/// The single answer both id allocators use ([`next_id`] and
/// `MergeStore::next_id`): `None` is an empty table, whose first id is
/// one, and `Some(u64::MAX)` is a table no new id can follow. The error is the read
/// answer rather than a panic or a wrapped id, because the largest id arrived in a
/// table written by another end and puts no bound on what this workspace may write
/// here.
pub(super) fn id_after(largest: Option<u64>) -> Result<u64> {
    match largest {
        None => Ok(1),
        Some(largest) => largest.checked_add(1).with_context(|| {
            format!("comment id {largest} is the last id there is; no new comment fits after it")
        }),
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    /// The id after the largest one there is, is not an id: adding one panics in a
    /// debug build and wraps to zero in a release one, and zero is an id a table can
    /// already hold. Both allocators ask [`id_after`], so the boundary is answered
    /// here once.
    #[test]
    fn the_id_after_the_largest_possible_id_is_an_error() {
        assert_eq!(id_after(None).unwrap(), 1);
        assert_eq!(id_after(Some(0)).unwrap(), 1);
        assert_eq!(id_after(Some(u64::MAX - 1)).unwrap(), u64::MAX);

        let error = id_after(Some(u64::MAX)).unwrap_err();
        let error = format!("{error:#}");
        assert!(
            error.contains(&u64::MAX.to_string()),
            "the error does not name the last id: {error}"
        );
    }
}
