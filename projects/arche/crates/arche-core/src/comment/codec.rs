//! The bytes of `.arche/comments`, and every version this build still reads.
//!
//! A store is read from whatever release wrote it last, so the layout here is a range of
//! versions rather than one, and a record read from another release is bounded before its
//! timestamps become a merge judgement ([`MAX_CLOCK_SKEW`]).
//!
//! That bound applies to the stamps that came from another end, and not to the ones this
//! workspace wrote: the local table is read as it was recorded
//! ([`decode_comments_as_recorded`]), so a change this store makes to its own table is
//! strictly newer than the state it replaces, even when that state's stamp is above the
//! local ceiling. Clamping the local read too would pin every later change at the ceiling
//! and make a `restore` tie with the tombstone it is written to override.

use anyhow::{Result, bail};

use crate::codec::{Reader, Writer};

use super::{Comment, now};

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

pub(super) fn encode_comments(comments: &[Comment]) -> Vec<u8> {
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

/// The table a repository was sent, read with the stamps bounded as a claim about a time
/// ([`decode_comments_at`] at this machine's clock).
pub(super) fn decode_comments(bytes: &[u8]) -> Result<Vec<Comment>> {
    decode_comments_at(bytes, now())
}

/// [`decode_comments`] with the read clock named, so a test can read the same bytes at
/// two different moments and see that what it gets back is the same comment
/// ([`Comment::sanitized`]).
pub(super) fn decode_comments_at(bytes: &[u8], read_at: i64) -> Result<Vec<Comment>> {
    Ok(read_comments(bytes)?
        .into_iter()
        .map(|comment| comment.sanitized(read_at))
        .collect())
}

/// The table as it was recorded, with no stamp bounded.
///
/// This is the read of a repository's own `.arche/comments` ([`super::CommentStore`]): the
/// stamps in it were either written here (the store's next stamp, from this machine's
/// clock) or clamped before they were stored, and a read that clamped them again would move
/// them backwards. The read-modify-write of a change would then compute the next stamp from a
/// value it cannot exceed - `clear` and `restore` in the same second write the same number
/// above the local ceiling - and the tombstone the write means to override would tie with it
/// in the merge (where a tie keeps the tombstone), so `restore`
/// would be lost with no error. What is bounded is what arrives from another end
/// ([`decode_comments`]).
pub(super) fn decode_comments_as_recorded(bytes: &[u8]) -> Result<Vec<Comment>> {
    read_comments(bytes)
}

/// The records of the table, in the order the bytes hold them, with nothing rewritten.
fn read_comments(bytes: &[u8]) -> Result<Vec<Comment>> {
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
    // A count is never a capacity: the records of a store come from whichever
    // release wrote it last - and a store is also what another end sends
    // (`CommentStore::merge`) - so a damaged or hostile table has to fail the read
    // instead of reserving memory for records the remaining bytes cannot hold. The
    // bound is the smallest record *this version* can encode
    // ([`smallest_record`]): every text field writes its four-byte length even
    // when empty, so the fixed fields alone would understate a record's size and
    // let a count through that the bytes cannot satisfy.
    let count = reader.bounded_count(smallest_record(version))?;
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
    Ok(comments)
}

/// The smallest record `version` can encode: every field the version has, with every
/// text empty.
///
/// [`Writer::text`] writes its four-byte length even for an empty string, so the
/// fixed-size fields alone are smaller than any record of the version. A count read
/// from the table is bounded by this length ([`Reader::bounded_count`]); the numbers
/// it gives (45 for v3, 49 for v4, 50 for v5 and 54 for v6) are pinned by a test.
fn smallest_record(version: u8) -> usize {
    // id, then the five text fields every version has (target, body, conclusion,
    // resolved_by, created_by), the resolved flag and both timestamps.
    let mut length = 8 + 5 * 4 + 1 + 8 + 8;
    if version >= 4 {
        // branch
        length += 4;
    }
    if version >= 5 {
        // deleted
        length += 1;
    }
    if version >= 6 {
        // updated_by
        length += 4;
    }
    length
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
    /// This is applied to the stamps that arrive from another end ([`decode_comments`]); a
    /// workspace's own table is read as it was recorded ([`decode_comments_as_recorded`]),
    /// so a change made here is newer than the state it replaces even when that state's
    /// stamp is above the local ceiling. Bounding the local read as well would pin the next
    /// write at the same number, and a `restore` would tie with the tombstone it overrides.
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
    /// record's `CommentIdentity` - what makes two copies of one comment the same
    /// comment - and an identity has to be decided by the bytes: clamping it to
    /// `read_at + MAX_CLOCK_SKEW` gives each read of the same bytes a different value,
    /// so a copy whose author's clock is ahead no longer pairs with the copy next to
    /// it, and every merge adds a duplicate. Its epoch floor is kept: it is the same
    /// answer for the same bytes, and a creation before the epoch is not a time.
    pub(super) fn sanitized(mut self, read_at: i64) -> Comment {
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

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use super::*;
    use crate::codec::Writer;
    use crate::comment::fixtures::{comment, store};
    use crate::comment::merge::{merge_comments, same_comment};
    use crate::comment::now;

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

    /// A stamp from another end is a claim about a time, not a number that wins for
    /// ever: a copy stamped `i64::MAX` - a buggy clock, an old binary, a hand-made
    /// payload - is read at the local clock plus [`MAX_CLOCK_SKEW`], so a later
    /// write here can still be the newer one.
    ///
    /// The observation point is `clear` + `restore`. `resolved` is one-way
    /// ([`crate::comment::merge::reconcile`] keeps a resolution either side wrote), so it
    /// stays true even when the local write lost the stamp comparison - which is exactly the
    /// regression this test is for. `deleted` follows the newer write, so a restore that lost
    /// shows up as a cleared comment.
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
        assert_eq!(store.clear("main", None, "developer").unwrap(), 1);
        let restored = store.restore("main", 1, "developer").unwrap();
        assert!(!restored.deleted);
        assert!(
            restored.updated_at > pinned.updated_at,
            "the restore is not newer than the stamp it overrides: {:?}",
            restored.updated_at
        );

        // The tombstone travels back with the stamp it had; the restore is the newer write.
        let mut tombstone = comment(1, "shared", true);
        tombstone.deleted = true;
        tombstone.updated_at = pinned.updated_at;
        store.merge(&encode_comments(&[tombstone]), true).unwrap();
        assert!(
            !store.load().unwrap()[0].deleted,
            "a newer local restore lost to the tombstone it overrides"
        );
    }

    /// A stamp above the local ceiling must not make every later local change as new as the
    /// state it replaces. The bound exists for the stamps that arrive from another end; the
    /// table this workspace wrote is read as it was recorded, so `clear` and `restore` write
    /// strictly increasing stamps and the restore wins the merge it is meant to win.
    #[test]
    fn a_restore_above_the_read_clock_is_newer_than_the_tombstone_it_overrides() {
        let temp = TempDir::new().unwrap();
        let store = store(&temp);
        let ceiling = now() + MAX_CLOCK_SKEW;
        let mut ahead = comment(1, "shared", false);
        // A stamp this workspace already holds above its own clock: a clock that was moved
        // back after the comment was written, or a copy merged in before the clock moved.
        ahead.created_at = now();
        ahead.updated_at = ceiling + 100;
        store.save(std::slice::from_ref(&ahead)).unwrap();
        let stored = store.load().unwrap();
        assert_eq!(
            stored[0].updated_at,
            ceiling + 100,
            "the local read rewrote the stamp it is about to build on"
        );

        assert_eq!(store.clear("main", None, "developer").unwrap(), 1);
        let tombstone = store.load().unwrap()[0].clone();
        assert!(tombstone.deleted);
        let restored = store.restore("main", 1, "developer").unwrap();
        assert!(!restored.deleted);
        assert!(
            restored.updated_at > tombstone.updated_at,
            "the restore is not strictly newer than the tombstone: {:?} vs {:?}",
            restored.updated_at,
            tombstone.updated_at
        );

        // The tombstone comes back in a fetched store, at the stamp the other end holds.
        store
            .merge(&encode_comments(std::slice::from_ref(&tombstone)), true)
            .unwrap();
        assert!(
            !store.load().unwrap()[0].deleted,
            "the restore was dropped by the merge it was written to win"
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
        let stored = fs::read(store.path()).unwrap();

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
        let (merged, _) =
            merge_comments(read_later, std::slice::from_ref(&elsewhere), true).unwrap();
        assert!(
            merged[0].resolved,
            "a state written later lost to a stamp pinned at the ceiling: {merged:?}"
        );
    }

    /// The count gate is only as strong as the record length it is given: the fixed
    /// fields alone (26 bytes) fit no version's smallest record, because every text
    /// field writes its four-byte length even when it is empty. The numbers below are
    /// the gate's whole meaning, so they are written out rather than derived in the
    /// test from the implementation.
    #[test]
    fn the_smallest_record_of_each_version_bounds_the_count() {
        assert_eq!(
            [45, 49, 50, 54],
            [
                smallest_record(3),
                smallest_record(4),
                smallest_record(5),
                smallest_record(6),
            ]
        );
    }

    /// A count that the remaining bytes cannot hold fails the read before it is used
    /// as a capacity: a damaged file, a hand-built payload and another end's table
    /// are all inputs this reader has to reject instead of reserving memory for
    /// records that cannot exist. Three records are claimed where the bytes can hold
    /// two - a count the old 26-byte bound let through, so this test failed on the
    /// implementation this gate replaced (it read the first two records and only then
    /// reported `unexpected end of record`).
    #[test]
    fn a_count_beyond_the_records_the_remaining_bytes_hold_fails_the_read() {
        for version in OLDEST_COMMENT_VERSION..=COMMENT_VERSION {
            let smallest = smallest_record(version);
            let mut writer = Writer::new();
            writer.raw(COMMENT_MAGIC);
            writer.u8(version);
            writer.u32(3);
            let room_for_two = vec![0u8; smallest * 2];
            writer.raw(&room_for_two);

            let err = decode_comments_at(&writer.finish(), 1000).unwrap_err();
            let err = format!("{err:#}");
            assert!(
                err.contains("exceeds") && err.contains("bytes that are left"),
                "v{version} reserved memory for a count its bytes cannot hold: {err}"
            );
        }
    }

    /// The gate is a bound, not a ban: a table whose count is what its bytes hold is
    /// still read, including one whose records are as small as the bound.
    #[test]
    fn a_count_the_remaining_bytes_can_hold_is_still_read() {
        for version in OLDEST_COMMENT_VERSION..=COMMENT_VERSION {
            let mut writer = Writer::new();
            writer.raw(COMMENT_MAGIC);
            writer.u8(version);
            writer.u32(1);
            let smallest = vec![0u8; smallest_record(version)];
            writer.raw(&smallest);

            let comments = decode_comments_at(&writer.finish(), 1000).unwrap_or_else(|err| {
                panic!("a minimal v{version} record failed to read: {err:#}")
            });
            assert_eq!(comments.len(), 1, "v{version}");
            assert_eq!(comments[0].id, 0, "v{version}");
        }
    }
}
