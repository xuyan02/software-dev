use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};

use crate::codec::{Reader, Writer};
use crate::util::{lock_file, lock_path, write_atomic};

const COMMENT_MAGIC: &[u8; 4] = b"CMT1";
/// The record layout [`encode_comments`] writes. Reading is not limited to it: every
/// version from [`OLDEST_COMMENT_VERSION`] up to this one is read (see
/// [`decode_comments_at`]), because a workspace's `.arche/comments` was written by
/// whichever release wrote it last.
const COMMENT_VERSION: u8 = 6;
/// The oldest record layout [`decode_comments_at`] still understands. Reading is a
/// range rather than a list of versions so that raising [`COMMENT_VERSION`] cannot
/// drop a version that was readable before it - a store written by the previous
/// release must not become unreadable after an upgrade.
const OLDEST_COMMENT_VERSION: u8 = 3;

/// How far ahead of this machine's clock a comment's timestamps may be.
///
/// A comment arrives from another end - a fetch, a push answer, a workspace whose
/// clock is wrong - and its `updated_at` is what decides which copy of a comment
/// wins a merge. Taken as it comes, a stamp of `i64::MAX` wins every merge for
/// ever, and no later write here can repair it. The stamp is therefore read as a
/// claim about a time, not as a number that decides the future: a time this far
/// ahead of the local clock is clamped to it, so a peer can win a merge by being
/// early by minutes, never by writing a time that has not happened.
pub const MAX_CLOCK_SKEW: i64 = 300;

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
                updated_by: created_by.to_owned(),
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
        filter: CommentFilter,
    ) -> Result<Vec<Comment>> {
        self.list_filtered(branch, filter, |comment| {
            target.is_none_or(|target| comment.target == target)
        })
    }

    /// List comments on `target` and every qname below it, including its
    /// fields and anchored positions (`target/field`, `target/field#anchor`).
    pub fn list_subtree(
        &self,
        branch: &str,
        target: &str,
        filter: CommentFilter,
    ) -> Result<Vec<Comment>> {
        let root = target.trim_end_matches('/');
        self.list_filtered(branch, filter, |comment| {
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
        filter: CommentFilter,
        matches_target: impl Fn(&Comment) -> bool,
    ) -> Result<Vec<Comment>> {
        Ok(self
            .load()?
            .into_iter()
            // A cleared comment is a state of the record, not a comment to read: it is
            // listed only by a caller that asks for the tombstones - which is what
            // `restore` needs an id from, also when the tombstone arrived from another
            // workspace and this one never printed the comment.
            .filter(|comment| filter.cleared || !comment.deleted)
            .filter(|comment| comment_on_branch(comment, branch))
            .filter(|comment| !filter.open_only || !(comment.resolved || comment.deleted))
            .filter(|comment| matches_target(comment))
            .collect())
    }

    /// Remove comments for one target on a branch, or every comment on the
    /// branch when `target` is `None`.
    ///
    /// `by` is recorded as the writer of the new state ([`Comment::updated_by`]):
    /// a tombstone travels, and a merge that brings one in has to be attributable to
    /// the workspace or agent that cleared it. It is also what [`Self::restore`]
    /// overrides - a later, attributable write.
    pub fn clear(&self, branch: &str, target: Option<&str>, by: &str) -> Result<usize> {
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
                comment.updated_at = next_stamp(comment.updated_at);
                comment.updated_by = by.to_owned();
                cleared += 1;
            }
            Ok(cleared)
        })
    }

    /// Bring a cleared comment back.
    ///
    /// `deleted` is the state written last, like every other field
    /// ([`reconcile`]), so a tombstone is not permanent: it is what one workspace
    /// wrote, and a newer write overrides it. That is what this is - a change of the
    /// record with a stamp strictly newer than the tombstone
    /// ([`next_stamp`], so a restore in the same second still wins), which the next
    /// push carries to the other side - and it is why an accidental or hostile
    /// `clear` no longer erases a review comment from every copy of the store with
    /// no way back.
    pub fn restore(&self, id: u64, by: &str) -> Result<Comment> {
        self.update(|comments| {
            let comment = comments
                .iter_mut()
                .find(|comment| comment.id == id)
                .with_context(|| format!("comment {id} not found"))?;
            comment.deleted = false;
            comment.updated_at = next_stamp(comment.updated_at);
            comment.updated_by = by.to_owned();
            Ok(comment.clone())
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
        self.update(|comments| {
            let comment = comments
                .iter_mut()
                .find(|comment| comment.id == id)
                .with_context(|| format!("comment {id} not found"))?;
            comment.resolved = true;
            comment.conclusion = conclusion.to_owned();
            comment.resolved_by = agent.to_owned();
            comment.updated_at = next_stamp(comment.updated_at);
            comment.updated_by = agent.to_owned();
            Ok(comment.clone())
        })
    }

    /// Serialize every branch's comments for transfer.
    pub fn export(&self) -> Result<Vec<u8>> {
        Ok(encode_comments(&self.load()?))
    }

    /// Merge a remote comment snapshot into the local store and return the
    /// merged store. `remote_authoritative` is true when the server's ids win
    /// (fetch, and the server's answer to a push); false when an incoming writer
    /// must be renumbered around ids already assigned by the server (push).
    ///
    /// There is one rule for a comment both sides already have: the record keeps
    /// the state written last ([`reconcile`]). Two rules - the remote copy always
    /// wins, or the local copy always wins - are both wrong, because neither side
    /// is the newest everywhere: a `fetch` during a review would revert a local
    /// `resolve`/`clear` that has not been pushed yet, and a `pull` after another
    /// workspace closed a comment would never carry that resolution here. The
    /// store's `updated_at` is what both commands write on every change and what
    /// travels with the record, so it is the judgement the merge was missing; the
    /// stamps themselves are bounded by [`MAX_CLOCK_SKEW`], so a peer cannot win
    /// that judgement for ever.
    ///
    /// A merge that changes nothing is a read: it takes no writer lock and writes
    /// no file. That is the common case on a shared repository - `arche fetch`
    /// imports a store that already matches, every time a stage is prepared - and a
    /// whole-table publish for it would cost a lock, an encode, an fsync and a
    /// rename for a zero-byte change, and would fail outright on a read-only
    /// checkout.
    pub fn merge(&self, bytes: &[u8], remote_authoritative: bool) -> Result<Vec<u8>> {
        let incoming = decode_comments(bytes)?;
        let (current, before) = self.load_bytes()?;
        let (merged, changed) = merge_comments(current, &incoming, remote_authoritative);
        if !changed {
            // The table the merge produced is the one the file already holds, so the bytes
            // that were read are its answer: encoding it again is the whole table, and the
            // caller that matters (`fetch`, importing a remote store that already matches)
            // drops the answer.
            return Ok(before.unwrap_or_else(|| encode_comments(&merged)));
        }
        drop(merged);
        self.update(|comments| {
            let (merged, _) =
                merge_comments(std::mem::take(comments), &incoming, remote_authoritative);
            *comments = merged;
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
    ///
    /// A change that produces the table that is already there is not published
    /// either: `clear` on a target that has no open comment changes nothing, and the
    /// encode that would have been written is the one the file already holds. The
    /// comparison is against the bytes read under the lock, so it is the published
    /// table that decides - not what the change believes it did.
    fn update<T>(&self, change: impl FnOnce(&mut Vec<Comment>) -> Result<T>) -> Result<T> {
        let _writing = lock_file(&self.lock)?;
        let (mut comments, before) = self.load_bytes()?;
        let outcome = change(&mut comments)?;
        let after = encode_comments(&comments);
        if before.as_deref() != Some(after.as_slice()) {
            write_atomic(&self.path, &after, &self.tmp)?;
        }
        Ok(outcome)
    }

    /// The table, and the bytes it was read from (`None` when there is no file).
    ///
    /// The bytes are what [`Self::update`] compares a change against, so a change
    /// that changes nothing costs no write. They are the bytes the table was decoded
    /// from, so the comparison is about the published state and not about a
    /// re-encoding of it.
    fn load_bytes(&self) -> Result<(Vec<Comment>, Option<Vec<u8>>)> {
        let bytes = match fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok((Vec::new(), None));
            }
            Err(error) => {
                return Err(error).with_context(|| format!("read {}", self.path.display()));
            }
        };
        Ok((decode_comments(&bytes)?, Some(bytes)))
    }

    fn load(&self) -> Result<Vec<Comment>> {
        Ok(self.load_bytes()?.0)
    }

    #[cfg(test)]
    fn save(&self, comments: &[Comment]) -> Result<()> {
        write_atomic(&self.path, &encode_comments(comments), &self.tmp)
    }
}

/// Merge one incoming snapshot into a local table.
///
/// The indexed form of the rule [`reconcile`] states: a comment both sides have
/// becomes one record, a comment only the incoming snapshot has is added, and a
/// collision on an id is settled by the side that assigns ids. The table is consumed
/// rather than copied, because a merge that changes nothing does not need the old one
/// afterwards - [`CommentStore::merge`] compares the encoded result with the bytes it
/// read.
fn merge_comments(
    local: Vec<Comment>,
    incoming: &[Comment],
    remote_authoritative: bool,
) -> (Vec<Comment>, bool) {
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
                let id = store.next_id();
                store.renumber(position, id);
            } else {
                remote.id = store.next_id();
            }
        }
        store.push(remote);
        changed = true;
    }
    (store.into_comments(), changed)
}

/// Reconcile the two copies of one comment.
///
/// A comment is one record on both sides ([`CommentIdentity`]), and every command
/// that changes it - [`CommentStore::add`], `resolve`, `clear`, `restore` - writes a
/// newer `updated_at` and records who wrote it ([`Comment::updated_by`]). Which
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
/// not one-way - [`CommentStore::restore`] writes the live state - so it follows the
/// copy written last, and a tombstone is overridden by a newer write instead of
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
    writer.u32(crate::codec::record_count(comments.len()));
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
        writer.text(&comment.updated_by);
    }
    writer.finish()
}

fn decode_comments(bytes: &[u8]) -> Result<Vec<Comment>> {
    decode_comments_at(bytes, now())
}

/// [`decode_comments`] with the read clock named, so a test can read the same bytes at
/// two different moments and see that what it gets back is the same comment
/// ([`Comment::sanitized`]).
fn decode_comments_at(bytes: &[u8], read_at: i64) -> Result<Vec<Comment>> {
    let mut reader = Reader::new(bytes);
    if reader.bytes(4)? != COMMENT_MAGIC {
        bail!("invalid comment store magic");
    }
    let version = reader.u8()?;
    if !(OLDEST_COMMENT_VERSION..=COMMENT_VERSION).contains(&version) {
        bail!(
            "unsupported comment store version {version} (this build reads \
             {OLDEST_COMMENT_VERSION} to {COMMENT_VERSION})"
        );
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
        let target = reader.text()?;
        let body = reader.text()?;
        let conclusion = reader.text()?;
        let resolved_by = reader.text()?;
        let resolved = reader.u8()? != 0;
        let created_by = reader.text()?;
        let created_at = reader.u64()? as i64;
        let updated_at = reader.u64()? as i64;
        let deleted = version >= 5 && reader.u8()? != 0;
        let updated_by = if version >= 6 {
            reader.text()?
        } else if deleted {
            // The tombstone is the change, and a v5 record does not name the agent
            // that cleared the comment.
            String::new()
        } else if resolved && !resolved_by.trim().is_empty() {
            // A v5 record does not have an `updated_by` field, but a resolution
            // *does* name its writer in `resolved_by`: a change was written by
            // someone this record can answer for. Leaving it empty here lost the
            // attribution for good, because the record is then re-encoded as v6
            // where an empty `updated_by` means "nobody recorded it".
            resolved_by.clone()
        } else if updated_at != created_at {
            // Some other change: a v5 record does not name its writer.
            String::new()
        } else {
            created_by.clone()
        };
        comments.push(Comment {
            id,
            branch,
            target,
            body,
            conclusion,
            resolved_by,
            resolved,
            created_by,
            created_at,
            updated_at,
            updated_by,
            deleted,
        });
    }
    reader.finish()?;
    Ok(comments
        .into_iter()
        .map(|comment| comment.sanitized(read_at))
        .collect())
}

/// A timestamp a comment claims, read as a claim about a time.
///
/// The value arrives from another end, so it is bounded before it becomes a
/// judgement: a stamp before the epoch is read as the epoch, and a stamp ahead of this
/// machine's clock by more than [`MAX_CLOCK_SKEW`] is read as that boundary. What is
/// left is a time that could have happened - never one that wins every merge for ever
/// ([`MAX_CLOCK_SKEW`]). Only what decides a merge is read this way (see
/// [`Comment::sanitized`]).
fn sane_stamp(stamp: i64, floor: i64, read_at: i64) -> i64 {
    stamp.clamp(floor, read_at.saturating_add(MAX_CLOCK_SKEW))
}

impl Comment {
    /// The record with the timestamp a merge reads bounded by what could have
    /// happened ([`sane_stamp`]).
    ///
    /// `updated_at` is the merge's judgement - which copy of a comment was written
    /// last - so it is the field that has to be bounded: a copy stamped `i64::MAX`
    /// would otherwise win every merge for ever. It is floored at the creation, because
    /// an update that predates the creation of the comment is read as the creation -
    /// but only while the creation is itself a time that could have happened. A
    /// creation beyond the ceiling is not, and it cannot be the floor either: flooring
    /// at it would read every `updated_at` at the ceiling, so the field would stop
    /// answering "which copy was written last" for that comment - a conclusion, a
    /// `clear` or a `restore` written elsewhere could never win the merge again, and
    /// writing the result back would not help, because every later read lifts it to
    /// that read's ceiling again. The floor a creation beyond the ceiling can claim is
    /// the epoch, the same floor every stamp has.
    ///
    /// `created_at` is *not* bounded by the read clock, because it is part of the
    /// record's [`CommentIdentity`] - what makes two copies of one comment the same
    /// comment - and an identity has to be decided by the bytes: clamping it to
    /// `read_at + MAX_CLOCK_SKEW` gives each read of the same bytes a different value,
    /// so a copy whose author's clock is ahead no longer pairs with the copy next to
    /// it, and every merge adds a duplicate. Its epoch floor is kept: it is the same
    /// answer for the same bytes, and a creation before the epoch is not a time.
    fn sanitized(mut self, read_at: i64) -> Comment {
        self.created_at = self.created_at.max(0);
        let ceiling = read_at.saturating_add(MAX_CLOCK_SKEW);
        let floor = if self.created_at <= ceiling {
            self.created_at
        } else {
            0
        };
        self.updated_at = sane_stamp(self.updated_at, floor, read_at);
        self
    }
}

/// The stamp a change writes: now, or one second after the state it replaces.
///
/// The stamps have second resolution, and a change can happen in the same second as
/// the state it replaces - the common case of a script that resolves and restores,
/// or of two workspaces writing at once. A change has to be newer than what it
/// replaces, or the merge would read it as "nothing newer on the other side" and
/// keep the state it was meant to override; taking one more second is what makes
/// "written last" true for a change made inside one second.
fn next_stamp(previous: i64) -> i64 {
    now().max(previous.saturating_add(1))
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
            updated_by: if resolved {
                "agent".to_owned()
            } else {
                "reviewer".to_owned()
            },
            deleted: false,
        }
    }

    fn store(temp: &TempDir) -> CommentStore {
        let tmp = temp.path().join("tmp");
        fs::create_dir_all(&tmp).unwrap();
        CommentStore::new(temp.path(), tmp)
    }

    /// One record in the layout of `version`, so a test can read a store written by
    /// another release.
    fn encoded_store(version: u8) -> Vec<u8> {
        let mut writer = Writer::new();
        writer.raw(COMMENT_MAGIC);
        writer.u8(version);
        writer.u32(1);
        writer.u64(7);
        if version >= 4 {
            writer.text("main");
        }
        writer.text("technical/app");
        writer.text("body");
        writer.text("");
        writer.text("");
        writer.u8(0);
        writer.text("reviewer");
        writer.u64(10);
        writer.u64(10);
        if version >= 5 {
            writer.u8(0);
        }
        if version >= 6 {
            writer.text("reviewer");
        }
        writer.finish()
    }

    /// A record in the layout of `version`, resolved by `resolved_by`.
    fn encoded_resolution(version: u8, resolved_by: &str) -> Vec<u8> {
        let mut writer = Writer::new();
        writer.raw(COMMENT_MAGIC);
        writer.u8(version);
        writer.u32(1);
        writer.u64(9);
        if version >= 4 {
            writer.text("main");
        }
        writer.text("technical/app");
        writer.text("body");
        writer.text("已处理");
        writer.text(resolved_by);
        writer.u8(1);
        writer.text("reviewer");
        writer.u64(10);
        // `resolve` stamps the change after the state it replaces.
        writer.u64(11);
        if version >= 5 {
            writer.u8(0);
        }
        if version >= 6 {
            writer.text(resolved_by);
        }
        writer.finish()
    }

    /// A v5 record does not have an `updated_by` field, but a resolution names its
    /// writer in `resolved_by`. Reading it as "nobody recorded it" lost the
    /// attribution for good: the record is re-encoded as v6, where an empty
    /// `updated_by` means exactly that.
    #[test]
    fn a_store_written_by_v5_names_the_agent_that_resolved_the_comment() {
        let comments = decode_comments_at(&encoded_resolution(5, "agent"), 1000).unwrap();
        assert!(comments[0].resolved);
        assert_eq!(comments[0].resolved_by, "agent");
        assert_eq!(comments[0].updated_by, "agent");

        // v3/v4 carry no `deleted` flag and no resolution either; the same record
        // read from the current layout keeps what it wrote.
        let comments =
            decode_comments_at(&encoded_resolution(COMMENT_VERSION, "agent"), 1000).unwrap();
        assert_eq!(comments[0].updated_by, "agent");
    }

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

    /// A workspace, and therefore every clone, holds a store written by whichever
    /// release wrote it last; reading it is the first thing `push` and `fetch` do.
    /// The gate is a range from the oldest readable layout to the current one, so
    /// raising `COMMENT_VERSION` keeps the versions that were readable before it -
    /// a list of versions ("3 | 4 | COMMENT_VERSION") silently drops the release
    /// between the last old layout and the new one.
    #[test]
    fn a_store_written_by_an_older_release_is_still_read() {
        for version in OLDEST_COMMENT_VERSION..COMMENT_VERSION {
            let comments =
                decode_comments_at(&encoded_store(version), 1000).unwrap_or_else(|err| {
                    panic!("a v{version} store became unreadable: {err:#}");
                });
            assert_eq!(comments.len(), 1, "v{version}");
            let read = &comments[0];
            assert_eq!(read.id, 7, "v{version}");
            assert_eq!(read.branch, if version >= 4 { "main" } else { "" });
            assert_eq!(read.created_at, 10);
            assert_eq!(read.updated_at, 10);
        }
        // v5 wrote no `updated_by`: a comment nobody changed is read as its author's.
        let v5 = decode_comments_at(&encoded_store(5), 1000).unwrap();
        assert_eq!(v5[0].updated_by, "reviewer");

        // The gate still refuses a layout this build does not know, in both
        // directions, and names the range it reads.
        for version in [OLDEST_COMMENT_VERSION - 1, COMMENT_VERSION + 1] {
            let err = decode_comments_at(&encoded_store(version), 1000).unwrap_err();
            let err = format!("{err:#}");
            assert!(
                err.contains(&format!("version {version}"))
                    && err.contains(&format!("{OLDEST_COMMENT_VERSION} to {COMMENT_VERSION}")),
                "unexpected error for v{version}: {err}"
            );
        }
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

    /// A stamp from another end is a claim about a time, not a number that wins for
    /// ever: a copy stamped `i64::MAX` - a buggy clock, an old binary, a hand-made
    /// payload - is read at the local clock plus [`MAX_CLOCK_SKEW`], so a later
    /// write here can still be the newer one.
    #[test]
    fn an_impossible_stamp_cannot_win_every_merge() {
        let temp = TempDir::new().unwrap();
        let store = store(&temp);
        let local = comment(1, "shared", false);
        store.save(std::slice::from_ref(&local)).unwrap();

        let mut pinned = comment(1, "shared", true);
        pinned.updated_at = i64::MAX;
        store.merge(&encode_comments(&[pinned]), true).unwrap();
        let after_pin = store.load().unwrap();
        let pinned = after_pin.first().unwrap();
        assert!(pinned.updated_at <= now() + MAX_CLOCK_SKEW);

        // A write after that is newer, and the merge keeps it.
        let resolved = store.resolve(1, "已修复", "developer").unwrap();
        assert!(resolved.updated_at > pinned.updated_at);
        let mut remote_older = comment(1, "shared", false);
        remote_older.updated_at = pinned.updated_at;
        store
            .merge(&encode_comments(&[remote_older]), true)
            .unwrap();
        assert!(
            store.load().unwrap()[0].resolved,
            "a newer local write lost to a stamp written before it"
        );
    }

    /// The creation stamp is part of what identifies a comment, so it cannot depend on
    /// when the bytes were read: a copy whose author's clock is ahead would name a
    /// different comment at every read, and a merge - which reads the two copies at two
    /// different moments - would add another copy of it instead of pairing it.
    #[test]
    fn a_creation_stamp_from_a_clock_ahead_identifies_the_same_comment() {
        let temp = TempDir::new().unwrap();
        let store = store(&temp);
        let mut ahead = comment(1, "shared", false);
        ahead.created_at = now() + MAX_CLOCK_SKEW * 4;
        ahead.updated_at = ahead.created_at;
        let bytes = encode_comments(std::slice::from_ref(&ahead));

        let read_now = decode_comments_at(&bytes, now()).unwrap();
        let read_later = decode_comments_at(&bytes, now() + 600).unwrap();
        assert_eq!(
            read_now[0].created_at, ahead.created_at,
            "decode rewrote the stamp it identifies the comment by"
        );
        assert!(
            same_comment(&read_now[0], &read_later[0]),
            "the same bytes named two comments: {:?} vs {:?}",
            read_now[0],
            read_later[0]
        );

        // The copy the later read named merges into the store as the comment it already
        // holds. It is the creation stamp that pairs them: the copies' `updated_at` are
        // bounded by what could have happened, which is a different number at each read.
        store.merge(&bytes, true).unwrap();
        store.merge(&encode_comments(&read_later), true).unwrap();
        let comments = store.load().unwrap();
        assert_eq!(
            comments.len(),
            1,
            "a merge duplicated the comment: {comments:?}"
        );
    }

    /// A creation stamp is kept as it came because it is the comment's identity, but it
    /// cannot floor the state's stamp: a floor at the ceiling reads `updated_at` at
    /// "now plus the skew" on every read, so the field says nothing about which copy was
    /// written last and a state written later anywhere - a conclusion, a `clear`, a
    /// `restore` - never wins a merge again. Reproduced against a real store, a copy
    /// whose creation is far ahead is merged once (which normalises its `updated_at`),
    /// and the state written next is the newer one.
    #[test]
    fn a_creation_beyond_the_read_clock_cannot_hold_the_state_forever() {
        let temp = TempDir::new().unwrap();
        let store = store(&temp);
        let mut ahead = comment(1, "shared", false);
        ahead.created_at = now() + MAX_CLOCK_SKEW * 100;
        ahead.updated_at = ahead.created_at;
        store
            .merge(&encode_comments(std::slice::from_ref(&ahead)), true)
            .unwrap();
        let stored = fs::read(&store.path).unwrap();

        let read_now = decode_comments_at(&stored, now()).unwrap();
        let read_later = decode_comments_at(&stored, now() + MAX_CLOCK_SKEW).unwrap();
        assert_eq!(
            read_now[0].created_at, ahead.created_at,
            "decode rewrote the stamp it identifies the comment by"
        );
        assert_eq!(
            read_now[0].updated_at, read_later[0].updated_at,
            "the state's stamp moved with the clock it was read at: {:?} vs {:?}",
            read_now[0], read_later[0]
        );

        // A state written later on another end wins, as `next_stamp` makes it.
        let mut elsewhere = read_later[0].clone();
        elsewhere.resolved = true;
        elsewhere.conclusion = "已修复".to_owned();
        elsewhere.resolved_by = "agent".to_owned();
        elsewhere.updated_at = read_later[0].updated_at + 1;
        let (merged, _) = merge_comments(read_later, std::slice::from_ref(&elsewhere), true);
        assert!(
            merged[0].resolved,
            "a state written later lost to a stamp pinned at the ceiling: {merged:?}"
        );
    }

    /// A merge that changes nothing publishes nothing: no writer lock is taken (so a
    /// read-only checkout can import a store it already has), and the file is not
    /// rewritten.
    #[test]
    fn a_merge_that_changes_nothing_writes_nothing() {
        let temp = TempDir::new().unwrap();
        let store = store(&temp);
        let added = store
            .add("main", "technical/app", "needs work", "reviewer")
            .unwrap();
        let before = fs::metadata(&store.path).unwrap().modified().unwrap();
        // A read-only checkout: the writer lock cannot even be created.
        let mut permissions = fs::metadata(&store.path).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&store.path, permissions).unwrap();
        let mut lock_permissions = fs::metadata(&store.lock).unwrap().permissions();
        lock_permissions.set_readonly(true);
        fs::set_permissions(&store.lock, lock_permissions).unwrap();
        let directory = fs::metadata(temp.path()).unwrap().permissions();
        fs::set_permissions(temp.path(), directory).unwrap();

        let bytes = encode_comments(std::slice::from_ref(&added));
        let merged = store.merge(&bytes, true).unwrap();
        assert_eq!(merged, bytes);
        let after = fs::metadata(&store.path).unwrap().modified().unwrap();
        assert_eq!(before, after, "a zero-change merge rewrote the store");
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
                    comments[index].id = next_id(&comments);
                } else {
                    remote.id = next_id(&comments);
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

    /// A push writes the server's store back, and the answer is the state from the
    /// moment this client exported its comments: a `resolve` made while the request
    /// was in flight is not in it. Writing the answer back is a merge, so the
    /// resolve stays here and the next push carries it - a replacement of the table
    /// would revert it locally and leave the server without it too.
    #[test]
    fn an_answer_written_back_keeps_a_resolve_made_meanwhile() {
        let temp = TempDir::new().unwrap();
        let store = store(&temp);
        let comment = store
            .add("main", "technical/app", "needs work", "reviewer")
            .unwrap();
        // What the server answers: the store it merged the push into.
        let answer = encode_comments(std::slice::from_ref(&comment));
        // The resolve written while that request was in flight.
        let resolved = store.resolve(comment.id, "已完成", "developer").unwrap();
        assert!(resolved.resolved);

        store.merge(&answer, true).unwrap();

        let comments = store.load().unwrap();
        let kept = comments
            .iter()
            .find(|kept| kept.id == comment.id)
            .unwrap_or_else(|| panic!("the answer dropped the comment: {comments:?}"));
        assert!(
            kept.resolved,
            "the answer reverted a resolve made while the push was in flight: {comments:?}"
        );
        assert_eq!(kept.conclusion, "已完成");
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
}
