use anyhow::{Result, bail};

use crate::codec::{Reader, Writer};
use crate::hash::{CommitHash, Hash32, ObjectHash, SymbolHash};

pub const COMMIT_MAGIC: &[u8; 4] = b"CMT2";
const COMMIT_VERSION: u8 = 2;

/// One commit record: the object table it publishes, named by its own bytes.
///
/// The record is `magic + version + parent + root + message + author + timestamp +
/// (qname, object hash)*` ([`Self::encode`]), and the commit name is the hash of exactly
/// those bytes ([`Self::hash`]); the fields below are therefore all part of the name, and
/// none of them may be changed without producing a different commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Commit {
    /// The commit this one follows, or `None` for a commit with no parent.
    ///
    /// `None` and a zero hash mean the same thing on the wire: the record always writes a
    /// 32-byte parent field and leaves it zero when there is no parent, and [`Self::decode`]
    /// turns that zero back into `None`.
    pub parent: Option<CommitHash>,
    /// The object this commit's tree starts at - the `root` object of the snapshot, kept
    /// here so a walk that collects what a branch needs can start from the commit alone.
    pub root: ObjectHash,
    /// The commit message, written verbatim as text.
    pub message: String,
    /// Who made the commit, written verbatim as text.
    pub author: String,
    /// When the commit was made, as Unix seconds (seconds since the epoch). It is written as
    /// a `u64` and read back as an `i64`, so a value before 1970 survives the round trip as
    /// its two's-complement counterpart.
    pub timestamp: i64,
    /// The ordered `(qname, object hash)` table this commit publishes.
    ///
    /// This is a table, not a set: [`Self::encode`] writes the entries in this order, so the
    /// order takes part in the record hash and the same entries in a different order are a
    /// different commit. Duplicate qnames are neither merged nor rejected - every entry is
    /// written and every entry is decoded.
    pub objects: Vec<(SymbolHash, ObjectHash)>,
}

impl Commit {
    /// How much of a record has to be read to know where the commit goes: the magic, the
    /// version, and the parent - the three fields [`Self::encode`] writes first.
    pub const PARENT_PREFIX: usize = 4 + 1 + 32;

    /// The parent a commit record names, read from its [`Self::PARENT_PREFIX`] bytes.
    ///
    /// A walk that follows a chain needs where each commit goes and not what it holds, and
    /// a commit record repeats its whole snapshot after these bytes. Reading only the
    /// prefix is what keeps such a walk the size of the history in commits rather than in
    /// the snapshots of every commit it passes, while the record itself is still checked
    /// against its name before it answers: a parent is only read out of a record this
    /// repository serves, because the bytes under a name that is not this commit's can name
    /// any parent at all
    /// ([`crate::object::repo::Repository::served_step`] is the walk that needs it).
    ///
    /// `prefix` is the start of a commit record and may be longer than
    /// [`Self::PARENT_PREFIX`]; anything shorter is not a commit record this build can
    /// read, and the answer is an error rather than a guess.
    pub fn parent_of(prefix: &[u8]) -> Result<Option<CommitHash>> {
        let mut reader = Reader::new(prefix);
        if reader.bytes(4)? != COMMIT_MAGIC {
            bail!("invalid commit magic");
        }
        let version = reader.u8()?;
        if version != COMMIT_VERSION {
            bail!("unsupported commit version {version}");
        }
        let parent = reader.hash()?;
        Ok((!parent.is_zero()).then_some(CommitHash(parent)))
    }

    /// The record bytes of this commit. Everything the commit name covers is written here,
    /// in a fixed order, so [`Self::hash`] is the hash of this output.
    pub fn encode(&self) -> Vec<u8> {
        let mut writer = Writer::new();
        writer.raw(COMMIT_MAGIC);
        writer.u8(COMMIT_VERSION);
        match self.parent {
            Some(parent) => writer.hash(parent.0),
            None => writer.hash(Hash32::ZERO),
        }
        writer.hash(self.root.0);
        writer.text(&self.message);
        writer.text(&self.author);
        writer.u64(self.timestamp as u64);
        writer.u32(crate::codec::record_count(self.objects.len()));
        for (qname, object) in &self.objects {
            writer.symbol(*qname);
            writer.hash(object.0);
        }
        writer.finish()
    }

    /// Read a commit record, rejecting a wrong magic, a version this build does not know,
    /// and any trailing bytes after the entry table.
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        let mut reader = Reader::new(bytes);
        if reader.bytes(4)? != COMMIT_MAGIC {
            bail!("invalid commit magic");
        }
        let version = reader.u8()?;
        if version != COMMIT_VERSION {
            bail!("unsupported commit version {version}");
        }
        let parent_hash = reader.hash()?;
        let parent = (!parent_hash.is_zero()).then_some(CommitHash(parent_hash));
        let root = ObjectHash(reader.hash()?);
        let message = reader.text()?;
        let author = reader.text()?;
        let timestamp = reader.u64()? as i64;
        let count = reader.bounded_count(64)?;
        let mut objects = Vec::with_capacity(count);
        for _ in 0..count {
            objects.push((reader.symbol()?, ObjectHash(reader.hash()?)));
        }
        reader.finish()?;
        Ok(Self {
            parent,
            root,
            message,
            author,
            timestamp,
            objects,
        })
    }

    /// The name of this commit: the SHA-256 of [`Self::encode`], so it covers every field
    /// including the order of [`Self::objects`].
    pub fn hash(&self) -> CommitHash {
        CommitHash(Hash32::sha256(&self.encode()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commit_round_trip() {
        let commit = Commit {
            parent: None,
            root: ObjectHash(Hash32::sha256(b"root")),
            message: "init".into(),
            author: "arche".into(),
            timestamp: 1,
            objects: vec![(SymbolHash::of("root"), ObjectHash(Hash32::sha256(b"root")))],
        };
        assert_eq!(Commit::decode(&commit.encode()).unwrap(), commit);
    }

    /// Where a commit goes is in the first bytes of its record, so a walk down a history
    /// reads that much of each commit and not the snapshot it repeats: the answer is the
    /// same as the one the whole record gives, and a prefix that stops inside the parent
    /// is an error rather than a commit with no parent.
    #[test]
    fn the_parent_of_a_commit_is_read_from_the_start_of_its_record() {
        let parent = CommitHash(Hash32::sha256(b"before"));
        let commit = Commit {
            parent: Some(parent),
            root: ObjectHash(Hash32::sha256(b"root")),
            message: "a message long enough that the snapshot behind it is the rest".into(),
            author: "arche".into(),
            timestamp: 2,
            objects: vec![(SymbolHash::of("root"), ObjectHash(Hash32::sha256(b"root")))],
        };
        let record = commit.encode();
        assert_eq!(Commit::parent_of(&record).unwrap(), Some(parent));
        assert_eq!(
            Commit::parent_of(&record[..Commit::PARENT_PREFIX]).unwrap(),
            Some(parent)
        );
        assert!(Commit::parent_of(&record[..Commit::PARENT_PREFIX - 1]).is_err());

        let first = Commit {
            parent: None,
            ..commit
        };
        assert_eq!(Commit::parent_of(&first.encode()).unwrap(), None);
    }
}
