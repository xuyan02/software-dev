use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};

use crate::codec::{Reader, Writer};
use crate::util::{lock_file, lock_path, write_atomic};

const COMMENT_MAGIC: &[u8; 4] = b"CMT1";
const COMMENT_VERSION: u8 = 5;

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
    /// Cleared comments stay as tombstones so the deletion is pushed and
    /// merged like any other comment state change.
    pub deleted: bool,
}

/// The comment store of one repository.
///
/// `.arche/comments` is published whole (`write_atomic`), so a reader always sees
/// a complete table but a change is a `load` → modify → `save` sequence that is
/// only correct when no other change interleaves: two writers that each read
/// before the other published theirs both write a table computed from the same
/// state, so the later one drops what the earlier one added, and both hand out
/// the same `next_id` - two comments under one id, of which `resolve` can only
/// reach the first. Every change therefore goes through [`Self::update`], which
/// holds the store's writer lock around the whole sequence; reads do not take it,
/// because a published table is always complete.
#[derive(Debug, Clone)]
pub struct CommentStore {
    path: PathBuf,
    lock: PathBuf,
    tmp: PathBuf,
}

impl CommentStore {
    pub fn new(dir: &Path, tmp: PathBuf) -> Self {
        let path = dir.join("comments");
        Self {
            lock: lock_path(&path),
            path,
            tmp,
        }
    }

    pub fn add(&self, branch: &str, target: &str, body: &str, created_by: &str) -> Result<Comment> {
        let now = now();
        self.update(|comments| {
            let comment = Comment {
                id: next_id(comments),
                branch: branch.to_owned(),
                target: target.to_owned(),
                body: body.to_owned(),
                conclusion: String::new(),
                resolved_by: String::new(),
                resolved: false,
                created_by: created_by.to_owned(),
                created_at: now,
                updated_at: now,
                deleted: false,
            };
            comments.push(comment.clone());
            Ok(comment)
        })
    }

    pub fn list(
        &self,
        branch: &str,
        target: Option<&str>,
        open_only: bool,
    ) -> Result<Vec<Comment>> {
        self.list_filtered(branch, open_only, |comment| {
            target.is_none_or(|target| comment.target == target)
        })
    }

    /// List comments on `target` and every qname below it, including its
    /// fields and anchored positions (`target/field`, `target/field#anchor`).
    pub fn list_subtree(
        &self,
        branch: &str,
        target: &str,
        open_only: bool,
    ) -> Result<Vec<Comment>> {
        let root = target.trim_end_matches('/');
        self.list_filtered(branch, open_only, |comment| {
            comment.target == root
                || comment
                    .target
                    .strip_prefix(root)
                    .is_some_and(|rest| rest.starts_with('/') || rest.starts_with('#'))
        })
    }

    fn list_filtered(
        &self,
        branch: &str,
        open_only: bool,
        matches_target: impl Fn(&Comment) -> bool,
    ) -> Result<Vec<Comment>> {
        Ok(self
            .load()?
            .into_iter()
            .filter(|comment| !comment.deleted)
            .filter(|comment| comment_on_branch(comment, branch))
            .filter(|comment| !open_only || !comment.resolved)
            .filter(|comment| matches_target(comment))
            .collect())
    }

    /// Remove comments for one target on a branch, or every comment on the
    /// branch when `target` is `None`.
    pub fn clear(&self, branch: &str, target: Option<&str>) -> Result<usize> {
        let now = now();
        self.update(|comments| {
            let mut cleared = 0;
            for comment in comments.iter_mut() {
                if comment.deleted
                    || !comment_on_branch(comment, branch)
                    || target.is_some_and(|target| comment.target != target)
                {
                    continue;
                }
                comment.deleted = true;
                comment.updated_at = now;
                cleared += 1;
            }
            Ok(cleared)
        })
    }

    pub fn resolve(&self, id: u64, conclusion: &str, agent: &str) -> Result<Comment> {
        let conclusion = conclusion.trim();
        if conclusion.is_empty() {
            bail!("comment conclusion must not be empty");
        }
        let agent = agent.trim();
        if agent.is_empty() {
            bail!("comment resolver agent must not be empty");
        }
        let now = now();
        self.update(|comments| {
            let comment = comments
                .iter_mut()
                .find(|comment| comment.id == id)
                .with_context(|| format!("comment {id} not found"))?;
            comment.resolved = true;
            comment.conclusion = conclusion.to_owned();
            comment.resolved_by = agent.to_owned();
            comment.updated_at = now;
            Ok(comment.clone())
        })
    }

    /// Serialize every branch's comments for transfer.
    pub fn export(&self) -> Result<Vec<u8>> {
        Ok(encode_comments(&self.load()?))
    }

    /// Merge a remote comment snapshot into the local store and return the
    /// merged store. `remote_authoritative` is true when the server's ids win
    /// (fetch); false when an incoming writer must be renumbered around ids
    /// already assigned by the server (push).
    pub fn merge(&self, bytes: &[u8], remote_authoritative: bool) -> Result<Vec<u8>> {
        self.merge_with(bytes, Duplicate::Replace, remote_authoritative)
    }

    /// Merge a remote snapshot without letting it overwrite any comment that
    /// already exists locally. Remote-only comments are still added; ID
    /// collisions renumber the incoming comment.
    pub fn merge_preserving_local(&self, bytes: &[u8]) -> Result<Vec<u8>> {
        self.merge_with(bytes, Duplicate::KeepLocal, false)
    }

    /// Merge a remote snapshot into the local store and save the result.
    ///
    /// `duplicates` decides which copy of a comment that both sides already have
    /// survives, `remote_authoritative` whether a colliding ID belongs to the
    /// server or has to be renumbered for the incoming comment. Both public
    /// merges share this implementation, so the store invariants are maintained
    /// in one place instead of in two sequences that had to be kept in step by
    /// hand.
    fn merge_with(
        &self,
        bytes: &[u8],
        duplicates: Duplicate,
        remote_authoritative: bool,
    ) -> Result<Vec<u8>> {
        let incoming = decode_comments(bytes)?;
        self.update(|comments| {
            let mut store = MergeStore::new(std::mem::take(comments));
            for mut remote in incoming {
                match store.find_same(&remote) {
                    Some(position) if duplicates == Duplicate::KeepLocal => continue,
                    Some(position) => store.remove(position),
                    None => {}
                }
                if let Some(position) = store.find_id(remote.id) {
                    if remote_authoritative {
                        let id = store.next_id();
                        store.renumber(position, id);
                    } else {
                        remote.id = store.next_id();
                    }
                }
                store.push(remote);
            }
            *comments = store.into_comments();
            Ok(encode_comments(comments))
        })
    }

    /// Change the store: `load`, `change`, `save`, with the writer lock held for
    /// the whole sequence.
    ///
    /// This is the only place `.arche/comments` is written, so a change cannot be
    /// computed from a table another change has already replaced, and `next_id`
    /// cannot be handed to two comments. Reads (`load`) skip the lock: a published
    /// table is complete, and a missing writer lock is not a reason to refuse a read.
    fn update<T>(&self, change: impl FnOnce(&mut Vec<Comment>) -> Result<T>) -> Result<T> {
        let _writing = lock_file(&self.lock)?;
        let mut comments = self.load()?;
        let outcome = change(&mut comments)?;
        self.save(&comments)?;
        Ok(outcome)
    }

    fn load(&self) -> Result<Vec<Comment>> {
        let bytes = match fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => {
                return Err(error).with_context(|| format!("read {}", self.path.display()));
            }
        };
        decode_comments(&bytes)
    }

    fn save(&self, comments: &[Comment]) -> Result<()> {
        write_atomic(&self.path, &encode_comments(comments), &self.tmp)
    }
}

/// What to do with an incoming comment that is already in the local store.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Duplicate {
    /// The incoming copy replaces the local one (the server is the source of
    /// truth, as on fetch).
    Replace,
    /// The local copy wins and the incoming copy is dropped (push).
    KeepLocal,
}

/// Local comments being merged with a remote snapshot.
///
/// Owns the comments together with the index over them: removal has exactly one
/// representation (`None` in `comments`) and only methods that change the
/// comments may touch the index, so a position can neither stay indexed after it
/// was dropped nor be dropped without leaving the index.
///
/// Both merges used to scan the whole local store for every incoming comment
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

    /// Remove the comment at `position`.
    fn remove(&mut self, position: usize) {
        let Some(comment) = self.comments[position].take() else {
            return;
        };
        remove_position(&mut self.identities, identity_hash(&comment), position);
        remove_position(&mut self.ids, comment.id, position);
        self.release_id(comment.id);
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

    /// Next free ID: the maximum live ID plus one, like [`next_id`].
    fn next_id(&self) -> u64 {
        self.live_ids.keys().next_back().copied().unwrap_or(0) + 1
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

fn comment_on_branch(comment: &Comment, branch: &str) -> bool {
    comment.branch.is_empty() || comment.branch == branch
}

fn same_comment(left: &Comment, right: &Comment) -> bool {
    left.identity() == right.identity()
}

fn next_id(comments: &[Comment]) -> u64 {
    comments.iter().map(|comment| comment.id).max().unwrap_or(0) + 1
}

fn encode_comments(comments: &[Comment]) -> Vec<u8> {
    let mut writer = Writer::new();
    writer.raw(COMMENT_MAGIC);
    writer.u8(COMMENT_VERSION);
    writer.u32(comments.len() as u32);
    for comment in comments {
        writer.u64(comment.id);
        writer.text(&comment.branch);
        writer.text(&comment.target);
        writer.text(&comment.body);
        writer.text(&comment.conclusion);
        writer.text(&comment.resolved_by);
        writer.u8(u8::from(comment.resolved));
        writer.text(&comment.created_by);
        writer.u64(comment.created_at as u64);
        writer.u64(comment.updated_at as u64);
        writer.u8(u8::from(comment.deleted));
    }
    writer.finish()
}

fn decode_comments(bytes: &[u8]) -> Result<Vec<Comment>> {
    let mut reader = Reader::new(bytes);
    if reader.bytes(4)? != COMMENT_MAGIC {
        bail!("invalid comment store magic");
    }
    let version = reader.u8()?;
    if !matches!(version, 3 | 4 | COMMENT_VERSION) {
        bail!("unsupported comment store version {version}");
    }
    // Smallest possible encoded comment: the fixed-size fields alone (id,
    // resolved, both timestamps, deleted). The comment store file is local, but
    // a damaged file must still fail the read instead of reserving memory for a
    // count the remaining bytes cannot hold.
    let count = reader.bounded_count(26)?;
    let mut comments = Vec::with_capacity(count);
    for _ in 0..count {
        let id = reader.u64()?;
        let branch = if version >= 4 {
            reader.text()?
        } else {
            String::new()
        };
        comments.push(Comment {
            id,
            branch,
            target: reader.text()?,
            body: reader.text()?,
            conclusion: reader.text()?,
            resolved_by: reader.text()?,
            resolved: reader.u8()? != 0,
            created_by: reader.text()?,
            created_at: reader.u64()? as i64,
            updated_at: reader.u64()? as i64,
            deleted: version >= 5 && reader.u8()? != 0,
        });
    }
    reader.finish()?;
    Ok(comments)
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn comment(id: u64, body: &str, resolved: bool) -> Comment {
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
            deleted: false,
        }
    }

    fn store(temp: &TempDir) -> CommentStore {
        let tmp = temp.path().join("tmp");
        fs::create_dir_all(&tmp).unwrap();
        CommentStore::new(temp.path(), tmp)
    }

    #[test]
    fn preserving_local_merge_keeps_local_state_and_adds_remote_only() {
        let temp = TempDir::new().unwrap();
        let store = store(&temp);
        let local = comment(1, "local", true);
        store.save(&[local.clone()]).unwrap();

        let remote_same = comment(1, "local", false);
        let remote_only = comment(2, "remote-only", false);
        let merged = decode_comments(
            &store
                .merge_preserving_local(&encode_comments(&[remote_same, remote_only]))
                .unwrap(),
        )
        .unwrap();

        let kept = merged.iter().find(|comment| comment.id == 1).unwrap();
        assert!(kept.resolved);
        assert_eq!(kept.conclusion, "已处理");
        assert!(merged.iter().any(|comment| comment.body == "remote-only"));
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
                comments.remove(index);
            }
            if let Some(index) = comments.iter().position(|comment| comment.id == remote.id) {
                if remote_authoritative {
                    comments[index].id = next_id(&comments);
                } else {
                    remote.id = next_id(&comments);
                }
            }
            comments.push(remote);
        }
        comments
    }

    fn merge_preserving_local_reference(local: &[Comment], incoming: &[Comment]) -> Vec<Comment> {
        let mut comments = local.to_vec();
        for mut remote in incoming.iter().cloned() {
            if comments
                .iter()
                .any(|comment| same_comment(comment, &remote))
            {
                continue;
            }
            if comments.iter().any(|comment| comment.id == remote.id) {
                remote.id = next_id(&comments);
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

    #[test]
    fn indexed_merge_preserving_local_matches_reference() {
        let temp = TempDir::new().unwrap();
        let store = store(&temp);
        let mut generator = Generator(7);
        for _ in 0..200 {
            let local = (0..generator.next() % 6)
                .map(|_| generator.comment())
                .collect::<Vec<_>>();
            let incoming = (0..generator.next() % 6)
                .map(|_| generator.comment())
                .collect::<Vec<_>>();
            store.save(&local).unwrap();
            let merged = decode_comments(
                &store
                    .merge_preserving_local(&encode_comments(&incoming))
                    .unwrap(),
            )
            .unwrap();
            assert_eq!(
                merged,
                merge_preserving_local_reference(&local, &incoming),
                "local {local:?} incoming {incoming:?}"
            );
        }
    }

    /// Every change to the store is a read-modify-write of one whole file, so
    /// two changes that each read before the other published theirs would publish
    /// two tables computed from the same state: the later one drops the comment the
    /// earlier added, and both hand out the same `next_id`, leaving two comments
    /// under one id. The writer lock is what makes each change one step, so every
    /// add is in the table and every id is used once.
    #[test]
    fn concurrent_adds_keep_every_comment_and_every_id() {
        let temp = TempDir::new().unwrap();
        let tmp = temp.path().join("tmp");
        fs::create_dir_all(&tmp).unwrap();
        let writers: Vec<_> = (0..4)
            .map(|writer| {
                let dir = temp.path().to_path_buf();
                let tmp = tmp.clone();
                std::thread::spawn(move || {
                    // A store per thread, as a process per `arche comment add` would:
                    // they share nothing but the files.
                    let store = CommentStore::new(&dir, tmp);
                    for index in 0..10 {
                        store
                            .add(
                                "main",
                                "technical/app",
                                &format!("{writer}-{index}"),
                                "reviewer",
                            )
                            .unwrap();
                    }
                })
            })
            .collect();
        for writer in writers {
            writer.join().unwrap();
        }

        let comments = store(&temp).load().unwrap();
        assert_eq!(comments.len(), 40, "a concurrent add lost a comment");
        let ids: std::collections::BTreeSet<u64> =
            comments.iter().map(|comment| comment.id).collect();
        assert_eq!(ids.len(), 40, "two comments were given the same id");
    }

    /// A push answers with the remote store, and a comment added while the request
    /// was in flight is not in that answer. Writing the answer back is therefore a
    /// merge, not a replacement of the table: a replacement would drop that comment
    /// from both sides.
    #[test]
    fn an_answer_written_back_keeps_a_comment_added_meanwhile() {
        let temp = TempDir::new().unwrap();
        let store = store(&temp);
        let pushed = store
            .add("main", "technical/app", "before the push", "reviewer")
            .unwrap();
        // What the server answers: the store it merged the push into.
        let answer = encode_comments(&[pushed]);
        // A comment added while that request was in flight.
        let meanwhile = store
            .add("main", "technical/app", "during the push", "reviewer")
            .unwrap();

        store.merge(&answer, true).unwrap();

        let comments = store.load().unwrap();
        assert!(
            comments
                .iter()
                .any(|comment| comment.id == meanwhile.id && comment.body == "during the push"),
            "the answer dropped a comment added while the push was in flight: {comments:?}"
        );
    }

    #[test]
    fn preserving_local_merge_renumbers_remote_id_collisions() {
        let temp = TempDir::new().unwrap();
        let store = store(&temp);
        let local = comment(1, "local", true);
        store.save(&[local.clone()]).unwrap();

        let remote_other = comment(1, "remote-other", false);
        let merged = decode_comments(
            &store
                .merge_preserving_local(&encode_comments(&[remote_other]))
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
}
