use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};

use crate::codec::{Reader, Writer};
use crate::util::write_atomic;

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

#[derive(Debug, Clone)]
pub struct CommentStore {
    path: PathBuf,
    tmp: PathBuf,
}

impl CommentStore {
    pub fn new(dir: &Path, tmp: PathBuf) -> Self {
        Self {
            path: dir.join("comments"),
            tmp,
        }
    }

    pub fn add(&self, branch: &str, target: &str, body: &str, created_by: &str) -> Result<Comment> {
        let mut comments = self.load()?;
        let id = next_id(&comments);
        let now = now();
        let comment = Comment {
            id,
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
        self.save(&comments)?;
        Ok(comment)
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
        let mut comments = self.load()?;
        let now = now();
        let mut cleared = 0;
        for comment in &mut comments {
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
        self.save(&comments)?;
        Ok(cleared)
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
        let mut comments = self.load()?;
        let comment = comments
            .iter_mut()
            .find(|comment| comment.id == id)
            .with_context(|| format!("comment {id} not found"))?;
        comment.resolved = true;
        comment.conclusion = conclusion.to_owned();
        comment.resolved_by = agent.to_owned();
        comment.updated_at = now();
        let comment = comment.clone();
        self.save(&comments)?;
        Ok(comment)
    }

    /// Serialize every branch's comments for transfer.
    pub fn export(&self) -> Result<Vec<u8>> {
        Ok(encode_comments(&self.load()?))
    }

    /// Replace the local store with a complete remote snapshot. Used after a
    /// push, when the server returns the authoritative id assignment.
    pub fn replace(&self, bytes: &[u8]) -> Result<Vec<Comment>> {
        let comments = decode_comments(bytes)?;
        self.save(&comments)?;
        Ok(comments)
    }

    /// Merge a remote comment snapshot into the local store and return the
    /// merged store. `remote_authoritative` is true when the server's ids win
    /// (fetch); false when an incoming writer must be renumbered around ids
    /// already assigned by the server (push).
    pub fn merge(&self, bytes: &[u8], remote_authoritative: bool) -> Result<Vec<u8>> {
        let incoming = decode_comments(bytes)?;
        let mut comments = self.load()?;
        let mut alive = vec![true; comments.len()];
        let mut index = MergeIndex::new(&comments);
        for mut remote in incoming {
            if let Some(position) = index.find_same(&comments, &alive, &remote) {
                alive[position] = false;
                index.forget(position, &comments[position]);
            }
            if let Some(position) = index.find_id(&comments, &alive, remote.id) {
                if remote_authoritative {
                    let new_id = index.next_id();
                    index.renumber(&mut comments, position, new_id);
                } else {
                    remote.id = index.next_id();
                }
            }
            index.add(comments.len(), &remote);
            comments.push(remote);
            alive.push(true);
        }
        let comments = compact(comments, alive);
        self.save(&comments)?;
        Ok(encode_comments(&comments))
    }

    /// Merge a remote snapshot without letting it overwrite any comment that
    /// already exists locally. Remote-only comments are still added; ID
    /// collisions renumber the incoming comment.
    pub fn merge_preserving_local(&self, bytes: &[u8]) -> Result<Vec<u8>> {
        let incoming = decode_comments(bytes)?;
        let mut comments = self.load()?;
        let mut alive = vec![true; comments.len()];
        let mut index = MergeIndex::new(&comments);
        for mut remote in incoming {
            if index.find_same(&comments, &alive, &remote).is_some() {
                continue;
            }
            if index.find_id(&comments, &alive, remote.id).is_some() {
                remote.id = index.next_id();
            }
            index.add(comments.len(), &remote);
            comments.push(remote);
            alive.push(true);
        }
        let comments = compact(comments, alive);
        self.save(&comments)?;
        Ok(encode_comments(&comments))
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

/// Position index used while merging a remote comment snapshot.
///
/// Both merges used to scan the whole local store for every incoming comment
/// (`position(..)` for a duplicate and another `position(..)` plus a full
/// `next_id` recount for an ID collision). Review-heavy stores hold thousands of
/// comments, which made a merge quadratic in the store size. The index keeps the
/// same results with hash lookups: identity hashes and IDs point at live
/// positions, and the live IDs stay in a tree so `next_id` is still the maximum
/// assigned ID plus one.
struct MergeIndex {
    /// Positions keyed by [`identity_hash`], in insertion order.
    identities: HashMap<u64, Vec<usize>>,
    /// Positions keyed by comment ID.
    ids: HashMap<u64, Vec<usize>>,
    /// Number of live comments per ID; the largest key drives `next_id`.
    live_ids: BTreeMap<u64, usize>,
}

impl MergeIndex {
    fn new(comments: &[Comment]) -> Self {
        let mut index = Self {
            identities: HashMap::new(),
            ids: HashMap::new(),
            live_ids: BTreeMap::new(),
        };
        for (position, comment) in comments.iter().enumerate() {
            index.add(position, comment);
        }
        index
    }

    fn add(&mut self, position: usize, comment: &Comment) {
        self.identities
            .entry(identity_hash(comment))
            .or_default()
            .push(position);
        self.ids.entry(comment.id).or_default().push(position);
        *self.live_ids.entry(comment.id).or_default() += 1;
    }

    /// Drop the comment at `position` from the index without moving positions.
    fn forget(&mut self, position: usize, comment: &Comment) {
        remove_position(&mut self.identities, identity_hash(comment), position);
        remove_position(&mut self.ids, comment.id, position);
        if let Some(count) = self.live_ids.get_mut(&comment.id) {
            *count -= 1;
            if *count == 0 {
                self.live_ids.remove(&comment.id);
            }
        }
    }

    /// First live comment that is the same as `remote` (matching
    /// [`same_comment`]).
    fn find_same(&self, comments: &[Comment], alive: &[bool], remote: &Comment) -> Option<usize> {
        self.identities
            .get(&identity_hash(remote))?
            .iter()
            .copied()
            .find(|position| alive[*position] && same_comment(&comments[*position], remote))
    }

    /// First live comment that already uses `id`.
    fn find_id(&self, comments: &[Comment], alive: &[bool], id: u64) -> Option<usize> {
        self.ids
            .get(&id)?
            .iter()
            .copied()
            .find(|position| alive[*position] && comments[*position].id == id)
    }

    /// Next free ID: the maximum live ID plus one, like [`next_id`].
    fn next_id(&self) -> u64 {
        self.live_ids.keys().next_back().copied().unwrap_or(0) + 1
    }

    fn renumber(&mut self, comments: &mut [Comment], position: usize, id: u64) {
        let comment = &mut comments[position];
        remove_position(&mut self.ids, comment.id, position);
        if let Some(count) = self.live_ids.get_mut(&comment.id) {
            *count -= 1;
            if *count == 0 {
                self.live_ids.remove(&comment.id);
            }
        }
        comment.id = id;
        self.ids.entry(id).or_default().push(position);
        *self.live_ids.entry(id).or_default() += 1;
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

/// Hash of the fields compared by [`same_comment`], so duplicate detection does
/// not have to compare every comment body against every incoming comment.
fn identity_hash(comment: &Comment) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};

    let mut hasher = DefaultHasher::new();
    comment.branch.hash(&mut hasher);
    comment.target.hash(&mut hasher);
    comment.body.hash(&mut hasher);
    comment.created_by.hash(&mut hasher);
    comment.created_at.hash(&mut hasher);
    hasher.finish()
}

/// Drop removed comments while keeping the original order.
fn compact(comments: Vec<Comment>, alive: Vec<bool>) -> Vec<Comment> {
    comments
        .into_iter()
        .zip(alive)
        .filter_map(|(comment, alive)| alive.then_some(comment))
        .collect()
}

fn comment_on_branch(comment: &Comment, branch: &str) -> bool {
    comment.branch.is_empty() || comment.branch == branch
}

fn same_comment(left: &Comment, right: &Comment) -> bool {
    left.branch == right.branch
        && left.target == right.target
        && left.body == right.body
        && left.created_by == right.created_by
        && left.created_at == right.created_at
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
    let count = reader.u32()? as usize;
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
