//! Which copy of a comment wins when two workspaces each wrote one.
//!
//! A comment is one record on both sides ([`CommentIdentity`]), and every change writes a newer
//! `updated_at` ([`super::store`]), so the state written last decides the fields the two copies
//! disagree about. The merge is the indexed form of that rule: a table of local comments with
//! identity and id indexes, so merging a large store stays linear in it.

use std::collections::{BTreeMap, HashMap};

use anyhow::Result;

use super::{Comment, id_after};

/// Merge one incoming snapshot into a local table.
///
/// The indexed form of the rule [`reconcile`] states: a comment both sides have
/// becomes one record, a comment only the incoming snapshot has is added, and a
/// collision on an id is settled by the side that assigns ids. The table is consumed
/// rather than copied, because a merge that changes nothing does not need the old one
/// afterwards - [`crate::comment::CommentStore::merge`] compares the encoded result with the
/// bytes it read.
pub(super) fn merge_comments(
    local: Vec<Comment>,
    incoming: &[Comment],
    remote_authoritative: bool,
) -> Result<(Vec<Comment>, bool)> {
    let mut store = MergeStore::new(local);
    let mut changed = false;
    for remote in incoming.iter().cloned() {
        let mut remote = remote;
        if let Some(position) = store.find_same(&remote) {
            // Same comment on both sides: one record has to come out of the
            // merge, carrying the state written last.
            let local = store
                .get(position)
                .expect("find_same only names live comments");
            let merged = reconcile(local, &remote, remote_authoritative);
            if merged == *local {
                // Nothing newer on the other side: leave the comment where it
                // is, so a merge that changes nothing does not reorder the store.
                continue;
            }
            store.take(position);
            remote = merged;
        }
        if let Some(position) = store.find_id(remote.id) {
            if remote_authoritative {
                let id = store.next_id()?;
                store.renumber(position, id);
            } else {
                remote.id = store.next_id()?;
            }
        }
        store.push(remote);
        changed = true;
    }
    Ok((store.into_comments(), changed))
}

/// Reconcile the two copies of one comment.
///
/// A comment is one record on both sides ([`CommentIdentity`]), and every command
/// that changes it - [`crate::comment::CommentStore::add`], `resolve`, `clear`, `restore` -
/// writes a newer `updated_at` and records who wrote it ([`Comment::updated_by`]). Which
/// state was written last is therefore what the merge has to answer; it cannot be
/// answered by letting one whole copy win:
///
/// - keeping the remote copy reverts a local `resolve`/`clear` that has not been
///   pushed yet, which is what a `fetch` (or a `pull` without `--rebase`) does
///   during a review;
/// - keeping the local copy never carries a `resolve`/`clear` another workspace
///   already wrote, so the same comment is reviewed twice and the second
///   resolution overwrites the first conclusion on the server.
///
/// The copy written last decides the fields the two sides disagree about, and the
/// merged record carries that copy's `updated_by`: the state that won the merge can
/// be attributed to the agent or workspace that wrote it. A tie (the stamps have
/// second resolution) keeps the local one.
///
/// `resolved` is one-way: no command un-resolves a comment, so a resolution either
/// side wrote is kept even when the other copy is newer as a whole. `deleted` is
/// not one-way - [`crate::comment::CommentStore::restore`] writes the live state - so it
/// follows the copy written last, and a tombstone is overridden by a newer write instead of
/// surviving every merge for ever. The one exception is a tie: two workspaces can
/// clear and restore in the same second, and the tombstone is the state whose loss is
/// invisible (a cleared comment would simply be listed again), so an equal stamp
/// keeps it.
///
/// `remote_id_wins` is the id half of the same question and has its own answer:
/// the server assigns ids (`CommentStore`'s push answer), so its copy carries the id
/// the two sides converge on when it is the authoritative one.
fn reconcile(local: &Comment, remote: &Comment, remote_id_wins: bool) -> Comment {
    let id = if remote_id_wins { remote.id } else { local.id };
    // Timestamps have second resolution, so equal stamps are not "no news": a tie
    // keeps the local copy.
    let (newest, older) = if remote.updated_at > local.updated_at {
        (remote, local)
    } else {
        (local, remote)
    };
    // `resolved` is one-way, and `CommentStore::resolve` refuses an empty
    // conclusion or agent, so a resolution the merge carries has to be one of
    // those: a copy that claims `resolved` without them (another workspace's
    // export, an older revision whose conclusion was blanked, a hand-built CMB1
    // payload) is not a resolution. Keeping it would publish a comment that is
    // gone from every `--open` list - and that no command can un-resolve - with
    // no conclusion to say what was decided.
    let resolution = |comment: &Comment| {
        comment.resolved
            && !comment.conclusion.trim().is_empty()
            && !comment.resolved_by.trim().is_empty()
    };
    let resolved = if resolution(newest) {
        Some(newest)
    } else if resolution(older) {
        Some(older)
    } else {
        None
    };
    // The tombstone, and the writer of it: the newest copy when it is the one that
    // cleared the comment, otherwise the older copy whose clear a tie keeps.
    let tombstone = if newest.deleted {
        Some(newest)
    } else if older.deleted && remote.updated_at == local.updated_at {
        Some(older)
    } else {
        None
    };
    Comment {
        id,
        resolved: resolved.is_some(),
        conclusion: resolved
            .map(|comment| comment.conclusion.clone())
            .unwrap_or_default(),
        resolved_by: resolved
            .map(|comment| comment.resolved_by.clone())
            .unwrap_or_default(),
        deleted: tombstone.is_some(),
        updated_by: tombstone
            .map(|comment| comment.updated_by.clone())
            .unwrap_or_else(|| newest.updated_by.clone()),
        updated_at: newest.updated_at,
        ..newest.clone()
    }
}

/// Local comments being merged with a remote snapshot.
///
/// Owns the comments together with the index over them: removal has exactly one
/// representation (`None` in `comments`) and only methods that change the
/// comments may touch the index, so a position can neither stay indexed after it
/// was dropped nor be dropped without leaving the index.
///
/// The merge used to scan the whole local store for every incoming comment
/// (`position(..)` for a duplicate and another `position(..)` plus a full
/// `next_id` recount for an ID collision). Review-heavy stores hold thousands of
/// comments, which made a merge quadratic in the store size. The index keeps the
/// same results with hash lookups: identities and IDs point at live positions,
/// and the live IDs stay in a tree so `next_id` is still the maximum assigned ID
/// plus one.
struct MergeStore {
    /// Comments in store order; `None` marks a comment this merge removed.
    comments: Vec<Option<Comment>>,
    /// Live positions keyed by [`CommentIdentity`] hash, in store order.
    identities: HashMap<u64, Vec<usize>>,
    /// Live positions keyed by comment ID.
    ids: HashMap<u64, Vec<usize>>,
    /// Number of live comments per ID; the largest key drives `next_id`.
    live_ids: BTreeMap<u64, usize>,
}

impl MergeStore {
    fn new(comments: Vec<Comment>) -> Self {
        let mut store = Self {
            comments: Vec::with_capacity(comments.len()),
            identities: HashMap::new(),
            ids: HashMap::new(),
            live_ids: BTreeMap::new(),
        };
        for comment in comments {
            store.push(comment);
        }
        store
    }

    /// Append `comment` to the store.
    fn push(&mut self, comment: Comment) {
        let position = self.comments.len();
        self.identities
            .entry(identity_hash(&comment))
            .or_default()
            .push(position);
        self.ids.entry(comment.id).or_default().push(position);
        *self.live_ids.entry(comment.id).or_default() += 1;
        self.comments.push(Some(comment));
    }

    /// The live comment at `position`.
    fn get(&self, position: usize) -> Option<&Comment> {
        self.comments[position].as_ref()
    }

    /// Remove the comment at `position` and return it.
    fn take(&mut self, position: usize) -> Option<Comment> {
        let comment = self.comments[position].take()?;
        remove_position(&mut self.identities, identity_hash(&comment), position);
        remove_position(&mut self.ids, comment.id, position);
        self.release_id(comment.id);
        Some(comment)
    }

    /// First live comment that is the same as `remote` (matching
    /// [`same_comment`]).
    fn find_same(&self, remote: &Comment) -> Option<usize> {
        self.identities
            .get(&identity_hash(remote))?
            .iter()
            .copied()
            .find(|position| {
                self.comments[*position]
                    .as_ref()
                    .is_some_and(|comment| same_comment(comment, remote))
            })
    }

    /// First live comment that already uses `id`.
    fn find_id(&self, id: u64) -> Option<usize> {
        self.ids
            .get(&id)?
            .iter()
            .copied()
            .find(|position| self.comments[*position].is_some())
    }

    /// Next free ID: the maximum live ID plus one, like [`super::next_id`].
    ///
    /// The IDs in a merge are the ones the two tables carry, and a remote table's IDs
    /// come from the other end ([`super::next_id`]). A collision on the last id there is
    /// ([`u64::MAX`]) therefore cannot be renumbered by adding one - that panics in a
    /// debug build and wraps to zero in a release one - so the answer is
    /// [`super::id_after`]'s, the same one [`super::next_id`] gives the store.
    fn next_id(&self) -> Result<u64> {
        id_after(self.live_ids.keys().next_back().copied())
    }

    /// Give the comment at `position` the ID `id`.
    fn renumber(&mut self, position: usize, id: u64) {
        let Some(comment) = self.comments[position].as_mut() else {
            return;
        };
        let previous = comment.id;
        comment.id = id;
        remove_position(&mut self.ids, previous, position);
        self.release_id(previous);
        self.ids.entry(id).or_default().push(position);
        *self.live_ids.entry(id).or_default() += 1;
    }

    /// The live comments in store order.
    fn into_comments(self) -> Vec<Comment> {
        self.comments.into_iter().flatten().collect()
    }

    /// Drop one live use of `id` from the ID index.
    fn release_id(&mut self, id: u64) {
        if let Some(count) = self.live_ids.get_mut(&id) {
            *count -= 1;
            if *count == 0 {
                self.live_ids.remove(&id);
            }
        }
    }
}

fn remove_position(index: &mut HashMap<u64, Vec<usize>>, key: u64, position: usize) {
    if let Some(positions) = index.get_mut(&key) {
        positions.retain(|candidate| *candidate != position);
        if positions.is_empty() {
            index.remove(&key);
        }
    }
}

/// Identity of a comment for duplicate detection during merges.
///
/// The same comment travelling through two paths (a comment pushed and then
/// fetched back, a repeated exchange) is written on the same branch, about the
/// same target, with the same body by the same author at the same second.
/// This is the only definition of comment identity: [`same_comment`] compares
/// identities and [`identity_hash`] hashes one, so a field can never be added to
/// one and forgotten in the other.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct CommentIdentity<'a> {
    branch: &'a str,
    target: &'a str,
    body: &'a str,
    created_by: &'a str,
    created_at: i64,
}

impl Comment {
    fn identity(&self) -> CommentIdentity<'_> {
        CommentIdentity {
            branch: &self.branch,
            target: &self.target,
            body: &self.body,
            created_by: &self.created_by,
            created_at: self.created_at,
        }
    }
}

/// Hash of [`CommentIdentity`], so duplicate detection does not have to compare
/// every comment body against every incoming comment.
fn identity_hash(comment: &Comment) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};

    let mut hasher = DefaultHasher::new();
    comment.identity().hash(&mut hasher);
    hasher.finish()
}

pub(super) fn same_comment(left: &Comment, right: &Comment) -> bool {
    left.identity() == right.identity()
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;
    use crate::comment::codec::{decode_comments, encode_comments};
    use crate::comment::fixtures::{comment, store};
    use crate::comment::next_id;

    /// A merged record is a legal record: `resolved` is one-way and no command
    /// un-resolves it, so a resolution that arrives without its conclusion must
    /// not be kept (`--open` would stop listing a comment whose conclusion nobody
    /// can read, for ever).
    #[test]
    fn a_merge_does_not_keep_a_resolution_without_a_conclusion() {
        let mut local = comment(1, "body", false);
        local.updated_at = 5;
        let mut remote = comment(1, "body", true);
        remote.conclusion = String::new();
        remote.updated_by = "agent".to_owned();
        remote.updated_at = 6;

        let merged = reconcile(&local, &remote, false);
        assert!(!merged.resolved, "a resolution with no conclusion was kept");
        assert!(merged.conclusion.is_empty());
        assert!(merged.resolved_by.is_empty());

        // A copy that carries the conclusion is still the one that wins, whichever
        // side it is on.
        let mut remote = comment(1, "body", true);
        remote.updated_at = 6;
        let merged = reconcile(&local, &remote, false);
        assert!(merged.resolved);
        assert_eq!(merged.conclusion, "已处理");
        assert_eq!(merged.resolved_by, "agent");

        let mut local = comment(1, "body", true);
        local.conclusion = String::new();
        local.resolved_by = String::new();
        let mut remote = comment(1, "body", false);
        remote.updated_by = "agent".to_owned();
        remote.updated_at = 6;
        let merged = reconcile(&local, &remote, false);
        assert!(
            !merged.resolved,
            "a resolution with no conclusion won because it was older"
        );
    }

    /// A merge during a review must not undo a `resolve` that has not been pushed
    /// yet: the remote copy of the same comment is older, so the local state stays
    /// and the comments only the remote has are still added. This is what `fetch`
    /// (and a `pull` without `--rebase`) does in a prepared workspace.
    #[test]
    fn a_fetch_keeps_a_local_resolve_the_remote_copy_predates() {
        let temp = TempDir::new().unwrap();
        let store = store(&temp);
        let mut local = comment(1, "local", true);
        local.updated_at = 5;
        store.save(&[local]).unwrap();

        let mut remote_same = comment(1, "local", false);
        remote_same.updated_at = 4;
        let remote_only = comment(2, "remote-only", false);
        let merged = decode_comments(
            &store
                .merge(&encode_comments(&[remote_same, remote_only]), true)
                .unwrap(),
        )
        .unwrap();

        let kept = merged.iter().find(|comment| comment.id == 1).unwrap();
        assert!(
            kept.resolved,
            "a fetch reverted a local resolve: {merged:?}"
        );
        assert_eq!(kept.conclusion, "已处理");
        assert!(merged.iter().any(|comment| comment.body == "remote-only"));
    }

    /// The other direction: another workspace resolved the comment and this one
    /// has not touched it since, so the merge has to bring that resolution in.
    /// Keeping the local copy - what the `pull --rebase` path used to do - leaves
    /// this workspace listing a closed comment as open and resolving it again,
    /// which then overwrites the other workspace's conclusion on the server.
    #[test]
    fn a_merge_brings_in_a_resolve_written_elsewhere() {
        let temp = TempDir::new().unwrap();
        let store = store(&temp);
        let mut local = comment(1, "shared", false);
        local.updated_at = 4;
        store.save(&[local]).unwrap();

        let mut remote = comment(1, "shared", true);
        remote.updated_at = 5;
        remote.conclusion = "已修复".to_owned();
        remote.resolved_by = "other-agent".to_owned();
        let merged =
            decode_comments(&store.merge(&encode_comments(&[remote]), true).unwrap()).unwrap();

        let merged = merged.iter().find(|comment| comment.id == 1).unwrap();
        assert!(merged.resolved, "a resolve written elsewhere was dropped");
        assert_eq!(merged.conclusion, "已修复");
        assert_eq!(merged.resolved_by, "other-agent");
    }

    /// A clear is the state written last, like every other field, so it travels in
    /// both directions - and a newer write over it is what takes it back. A
    /// tombstone that could not be overridden would be a permanent state no command
    /// repairs, which is what an accidental `clear` - or one another workspace
    /// wrote - must not be.
    #[test]
    fn the_state_written_last_decides_whether_a_comment_is_cleared() {
        let temp = TempDir::new().unwrap();
        let store = store(&temp);
        // A clear written here after the copy the other side has: it survives the
        // older copy.
        let mut cleared = comment(1, "shared", false);
        cleared.updated_at = 5;
        cleared.deleted = true;
        cleared.updated_by = "reviewer".to_owned();
        store.save(&[cleared]).unwrap();
        let mut stale = comment(1, "shared", false);
        stale.updated_at = 4;
        let merged =
            decode_comments(&store.merge(&encode_comments(&[stale]), true).unwrap()).unwrap();
        assert!(
            merged
                .iter()
                .find(|comment| comment.id == 1)
                .unwrap()
                .deleted,
            "a clear was reverted by an older copy: {merged:?}"
        );

        // The reverse: a clear the other side wrote after this copy.
        let mut local = comment(1, "shared", false);
        local.updated_at = 5;
        store.save(&[local]).unwrap();
        let mut cleared = comment(1, "shared", false);
        cleared.updated_at = 6;
        cleared.deleted = true;
        let merged =
            decode_comments(&store.merge(&encode_comments(&[cleared]), true).unwrap()).unwrap();
        assert!(
            merged
                .iter()
                .find(|comment| comment.id == 1)
                .unwrap()
                .deleted,
            "a clear written elsewhere was dropped: {merged:?}"
        );

        // A live copy written after the tombstone wins, and the writer of that
        // state is the one the merged record names: this is the restore path of a
        // comment another workspace cleared.
        let mut restored = comment(1, "shared", false);
        restored.updated_at = 7;
        restored.updated_by = "developer".to_owned();
        let merged =
            decode_comments(&store.merge(&encode_comments(&[restored]), true).unwrap()).unwrap();
        let merged = merged.iter().find(|comment| comment.id == 1).unwrap();
        assert!(
            !merged.deleted,
            "a tombstone was not overridden: {merged:?}"
        );
        assert_eq!(merged.updated_by, "developer");
    }

    /// A change writes a stamp strictly after the state it replaces, so a restore
    /// made in the same second as the clear still wins instead of tying with it.
    #[test]
    fn a_restore_in_the_same_second_is_still_newer_than_the_clear() {
        let temp = TempDir::new().unwrap();
        let store = store(&temp);
        let added = store
            .add("main", "technical/app", "needs work", "reviewer")
            .unwrap();
        store
            .clear("main", Some("technical/app"), "reviewer")
            .unwrap();
        let restored = store.restore(added.id, "developer").unwrap();
        assert!(!restored.deleted);
        assert!(restored.updated_at > added.updated_at);
        assert_eq!(restored.updated_by, "developer");
        // The clear is not in the table any more, and neither is a shadow of it:
        // the set of comments this store lists is the restored one.
        assert!(
            store
                .load()
                .unwrap()
                .iter()
                .any(|comment| comment.id == added.id && !comment.deleted)
        );
    }

    /// Pre-index merge implementation, kept as the reference for the indexed
    /// merge.
    fn merge_reference(
        local: &[Comment],
        incoming: &[Comment],
        remote_authoritative: bool,
    ) -> Vec<Comment> {
        let mut comments = local.to_vec();
        for mut remote in incoming.iter().cloned() {
            if let Some(index) = comments
                .iter()
                .position(|comment| same_comment(comment, &remote))
            {
                let merged = reconcile(&comments[index], &remote, remote_authoritative);
                if merged == comments[index] {
                    continue;
                }
                comments.remove(index);
                remote = merged;
            }
            if let Some(index) = comments.iter().position(|comment| comment.id == remote.id) {
                if remote_authoritative {
                    comments[index].id = next_id(&comments).unwrap();
                } else {
                    remote.id = next_id(&comments).unwrap();
                }
            }
            comments.push(remote);
        }
        comments
    }

    /// Small deterministic generator so the comparison covers duplicate bodies,
    /// duplicate IDs and repeated incoming snapshots without a test dependency.
    struct Generator(u64);

    impl Generator {
        fn next(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(0x2545_f491_4f6c_dd1d)
                .wrapping_add(0x9e37_79b9_7f4a_7c15);
            self.0 >> 33
        }

        fn comment(&mut self) -> Comment {
            let mut comment = comment(
                self.next() % 4 + 1,
                ["local", "remote", "shared"][(self.next() % 3) as usize],
                self.next().is_multiple_of(2),
            );
            comment.branch = ["main", "topic"][(self.next() % 2) as usize].to_owned();
            comment.created_at = (self.next() % 2) as i64 + 1;
            // The stamps decide which copy of a comment survives, so they have to
            // vary - newer, older and equal stamps all have to be compared. They
            // are kept at or after the creation, which is what a store can hold:
            // a stamp written before its own creation is clamped on the way in.
            comment.updated_at = comment.created_at + (self.next() % 4) as i64;
            comment.deleted = self.next().is_multiple_of(5);
            comment
        }
    }

    #[test]
    fn indexed_merge_matches_reference_merge() {
        let temp = TempDir::new().unwrap();
        let store = store(&temp);
        let mut generator = Generator(1);
        for _ in 0..200 {
            let local = (0..generator.next() % 6)
                .map(|_| generator.comment())
                .collect::<Vec<_>>();
            let incoming = (0..generator.next() % 6)
                .map(|_| generator.comment())
                .collect::<Vec<_>>();
            for remote_authoritative in [true, false] {
                store.save(&local).unwrap();
                let merged = decode_comments(
                    &store
                        .merge(&encode_comments(&incoming), remote_authoritative)
                        .unwrap(),
                )
                .unwrap();
                assert_eq!(
                    merged,
                    merge_reference(&local, &incoming, remote_authoritative),
                    "local {local:?} incoming {incoming:?} authoritative {remote_authoritative}"
                );
            }
        }
    }

    /// The merge never drops a `resolved` state: no command un-resolves a comment,
    /// so whichever side wrote it, it is in the merged store - for every combination
    /// of stamps, duplicates and repeated incoming snapshots.
    #[test]
    fn a_merge_never_drops_a_resolved_state() {
        let temp = TempDir::new().unwrap();
        let store = store(&temp);
        let mut generator = Generator(11);
        for _ in 0..50 {
            let local = (0..generator.next() % 6)
                .map(|_| generator.comment())
                .collect::<Vec<_>>();
            let incoming = (0..generator.next() % 6)
                .map(|_| generator.comment())
                .collect::<Vec<_>>();
            for remote_authoritative in [true, false] {
                store.save(&local).unwrap();
                let merged = decode_comments(
                    &store
                        .merge(&encode_comments(&incoming), remote_authoritative)
                        .unwrap(),
                )
                .unwrap();
                for remote in &incoming {
                    let carried = local.iter().chain(incoming.iter());
                    let before = carried
                        .filter(|comment| same_comment(comment, remote))
                        .any(|comment| comment.resolved);
                    let after = merged
                        .iter()
                        .filter(|comment| same_comment(comment, remote))
                        .any(|comment| comment.resolved);
                    assert_eq!(
                        after, before,
                        "a merge dropped a resolve: local {local:?} incoming {incoming:?} \
                         merged {merged:?} authoritative {remote_authoritative}"
                    );
                }
            }
        }
    }

    /// A comment this store has never seen is added, and a colliding ID is
    /// resolved the way the caller's side owns it: the server renumbers the
    /// incoming comment, so the local comment keeps its ID.
    #[test]
    fn a_merge_renumbers_an_incoming_id_collision() {
        let temp = TempDir::new().unwrap();
        let store = store(&temp);
        let local = comment(1, "local", true);
        store.save(std::slice::from_ref(&local)).unwrap();

        let remote_other = comment(1, "remote-other", false);
        let merged = decode_comments(
            &store
                .merge(&encode_comments(&[remote_other]), false)
                .unwrap(),
        )
        .unwrap();

        assert_eq!(
            merged.iter().find(|comment| comment.id == 1).unwrap().body,
            "local"
        );
        assert!(
            merged
                .iter()
                .any(|comment| comment.body == "remote-other" && comment.id != 1)
        );
    }

    /// The ids of an incoming table come from the other end, so a collision on the
    /// last id there is cannot be renumbered by adding one: that panics in a debug
    /// build and wraps to zero in a release one, and zero can be an id the table
    /// already uses. Both directions - the server renumbering the incoming copy and
    /// the client renumbering around the server's - report the exhausted space, and
    /// a failed merge publishes nothing.
    #[test]
    fn a_collision_on_the_last_id_is_an_error_rather_than_a_panic_or_a_wrapped_id() {
        let temp = TempDir::new().unwrap();
        let store = store(&temp);
        let local = comment(u64::MAX, "local", false);
        store.save(std::slice::from_ref(&local)).unwrap();

        let remote_other = comment(u64::MAX, "remote-other", false);
        for remote_authoritative in [true, false] {
            let error = store
                .merge(
                    &encode_comments(std::slice::from_ref(&remote_other)),
                    remote_authoritative,
                )
                .unwrap_err();
            let error = format!("{error:#}");
            assert!(
                error.contains(&u64::MAX.to_string()),
                "authoritative {remote_authoritative}: the collision did not report the \
                 exhausted id space: {error}"
            );
        }

        let comments = store.load().unwrap();
        assert_eq!(
            comments.len(),
            1,
            "a failed merge published a table: {comments:?}"
        );
        assert_eq!(comments[0].id, u64::MAX);
    }
}
