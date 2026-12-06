//! The one sequence a change to `.arche/comments` goes through: read the table, change it,
//! publish it, with the writer lock held for the whole of it.
//!
//! Reads do not take the lock, because a published table is always complete ([`CommentStore`]).

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::util::{lock_file, lock_path, write_atomic};

use super::codec::{decode_comments, decode_comments_as_recorded, encode_comments};
use super::merge::merge_comments;
use super::{Comment, CommentFilter, comment_on_branch, next_id, now};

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
    /// The file this store publishes, for a reader that checks what a change wrote.
    #[cfg(test)]
    pub(super) fn path(&self) -> &Path {
        &self.path
    }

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
                id: next_id(comments)?,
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

    /// Bring a cleared comment back, on `branch`.
    ///
    /// The comment is judged by the branch it is recorded under (`branch_is_visible`), the rule
    /// the listings and [`Self::clear`] use: an id another branch's table holds is
    /// refused instead of being changed, so a workspace cannot restore a comment it cannot
    /// even list.
    /// `deleted` is the state written last, like every other field
    /// (reconcile), so a tombstone is not permanent: it is what one workspace
    /// wrote, and a newer write overrides it. That is what this is - a change of the
    /// record with a stamp strictly newer than the tombstone
    /// ([`next_stamp`], so a restore in the same second still wins), which the next
    /// push carries to the other side - and it is why an accidental or hostile
    /// `clear` no longer erases a review comment from every copy of the store with
    /// no way back.
    pub fn restore(&self, branch: &str, id: u64, by: &str) -> Result<Comment> {
        self.update(|comments| {
            let comment = comments
                .iter_mut()
                .find(|comment| comment.id == id)
                .with_context(|| format!("comment {id} not found"))?;
            // The branch is judged here, in the same locked read-modify-write as the change:
            // an id is global to the table, and a merge of another end's table can renumber
            // it ([`super::merge::merge_comments`]), so a check made against an earlier read
            // would guard a comment that is not the one this write lands on.
            if !comment_on_branch(comment, branch) {
                bail!("comment {id} is not on branch {branch}");
            }
            comment.deleted = false;
            comment.updated_at = next_stamp(comment.updated_at);
            comment.updated_by = by.to_owned();
            Ok(comment.clone())
        })
    }

    /// Mark a comment of `branch` resolved, recording `conclusion` and the `agent` that wrote
    /// it.
    pub fn resolve(&self, branch: &str, id: u64, conclusion: &str, agent: &str) -> Result<Comment> {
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
            // Judged with the write, for the reason [`Self::restore`] gives.
            if !comment_on_branch(comment, branch) {
                bail!("comment {id} is not on branch {branch}");
            }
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
    /// the state written last (reconcile). Two rules - the remote copy always
    /// wins, or the local copy always wins - are both wrong, because neither side
    /// is the newest everywhere: a `fetch` during a review would revert a local
    /// `resolve`/`clear` that has not been pushed yet, and a `pull` after another
    /// workspace closed a comment would never carry that resolution here. The
    /// store's `updated_at` is what both commands write on every change and what
    /// travels with the record, so it is the judgement the merge was missing; the
    /// stamps themselves are bounded by [`crate::comment::MAX_CLOCK_SKEW`], so a peer cannot win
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
        let (merged, changed) = merge_comments(current, &incoming, remote_authoritative)?;
        if !changed {
            // The table the merge produced is the one the file already holds, so the bytes
            // that were read are its answer: encoding it again is the whole table, and the
            // caller that matters (`fetch`, importing a remote store that already matches)
            // drops the answer.
            return Ok(before.unwrap_or_else(|| encode_comments(&merged)));
        }
        self.update(|comments| {
            let (merged, _) =
                merge_comments(std::mem::take(comments), &incoming, remote_authoritative)?;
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
        // Read as recorded, not as a claim from another end: what this store wrote has to
        // come back as it wrote it for a change to be newer than the state it replaces
        // ([`decode_comments_as_recorded`]).
        Ok((decode_comments_as_recorded(&bytes)?, Some(bytes)))
    }

    pub(super) fn load(&self) -> Result<Vec<Comment>> {
        Ok(self.load_bytes()?.0)
    }

    #[cfg(test)]
    pub(super) fn save(&self, comments: &[Comment]) -> Result<()> {
        write_atomic(&self.path, &encode_comments(comments), &self.tmp)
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

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;
    use crate::comment::fixtures::{comment, store};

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
        // A checkout is read-only when the directory cannot take a new name either: a
        // publish is a `rename` into it, so the write bits on the directory are what would
        // let a merge that wrongly published something leave a file behind. (A test running
        // as root can write anyway, which is why the assertion below is about what the merge
        // *did*, not about whether the kernel refused it.)
        use std::os::unix::fs::PermissionsExt;
        let directory = fs::metadata(temp.path()).unwrap().permissions();
        let writable = directory.mode();
        let mut read_only = directory.clone();
        read_only.set_mode(writable & !0o222);
        fs::set_permissions(temp.path(), read_only).unwrap();

        let tmp = temp.path().join("tmp");
        let names = |dir: &Path| -> Vec<std::ffi::OsString> {
            let mut names: Vec<_> = fs::read_dir(dir)
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect();
            names.sort();
            names
        };
        let staged = names(&tmp);

        let bytes = encode_comments(std::slice::from_ref(&added));
        let merged = store.merge(&bytes, true).unwrap();
        assert_eq!(merged, bytes);
        let after = fs::metadata(&store.path).unwrap().modified().unwrap();
        assert_eq!(before, after, "a zero-change merge rewrote the store");
        assert_eq!(
            names(&tmp),
            staged,
            "a zero-change merge left a temporary file behind"
        );

        let mut restore = fs::metadata(temp.path()).unwrap().permissions();
        restore.set_mode(writable);
        fs::set_permissions(temp.path(), restore).unwrap();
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
        let resolved = store
            .resolve("main", comment.id, "已完成", "developer")
            .unwrap();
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

    /// A comment is changed by the branch it is recorded under, the rule the listings and
    /// `clear` use: an id another branch's table holds is refused instead of being changed,
    /// and the refusal is made against the table the change is written to.
    #[test]
    fn a_change_of_a_comment_of_another_branch_is_refused() {
        let temp = TempDir::new().unwrap();
        let store = store(&temp);
        let added = store
            .add("main", "technical/app", "needs work", "reviewer")
            .unwrap();

        let error = store
            .restore("topic", added.id, "developer")
            .expect_err("a comment of another branch was restored");
        assert!(
            format!("{error:#}").contains("is not on branch topic"),
            "{error:#}"
        );
        let error = store
            .resolve("topic", added.id, "已完成", "developer")
            .expect_err("a comment of another branch was resolved");
        assert!(
            format!("{error:#}").contains("is not on branch topic"),
            "{error:#}"
        );

        // Neither change reached the table.
        let kept = store.load().unwrap();
        assert_eq!(kept.len(), 1);
        assert!(!kept[0].deleted && !kept[0].resolved);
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

    /// An id is read out of the table verbatim, so the largest one there is can be in
    /// it - another end wrote it, or the file is damaged. A new comment cannot be
    /// numbered after it: the answer is an error, not a panic (debug) or a wrap to
    /// zero (release), and the table the failed add read stays as it was.
    #[test]
    fn an_add_after_the_last_id_reports_the_exhausted_space_instead_of_panicking() {
        let temp = TempDir::new().unwrap();
        let store = store(&temp);
        let last = comment(u64::MAX, "last", false);
        store.save(std::slice::from_ref(&last)).unwrap();

        let error = store
            .add("main", "technical/app", "next", "reviewer")
            .unwrap_err();
        let error = format!("{error:#}");
        assert!(
            error.contains(&u64::MAX.to_string()),
            "the add did not report the exhausted id space: {error}"
        );

        let comments = store.load().unwrap();
        assert_eq!(comments.len(), 1, "{comments:?}");
        assert_eq!(comments[0].id, u64::MAX);
    }
}
