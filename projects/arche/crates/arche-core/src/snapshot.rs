use anyhow::{Result, bail};

use crate::codec::{Reader, Writer};
use crate::hash::{Hash32, ObjectHash, SymbolHash};

pub const SNAPSHOT_MAGIC: &[u8; 4] = b"IDX3";
/// Magic of the format written before snapshots carried a generation stamp.
const LEGACY_SNAPSHOT_MAGIC: &[u8; 4] = b"IDX2";
const SNAPSHOT_VERSION: u8 = 3;
const LEGACY_SNAPSHOT_VERSION: u8 = 2;
/// Size of the fixed prefix of an encoded snapshot: magic, format version and
/// [`SnapshotGeneration`]. Readers that cache a decode only need these bytes to
/// find out whether their decode is still current.
pub const SNAPSHOT_HEADER_LEN: usize = 4 + 1 + 8;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Snapshot {
    entries: Vec<(SymbolHash, ObjectHash)>,
}

impl Snapshot {
    pub fn from_entries(mut entries: Vec<(SymbolHash, ObjectHash)>) -> Self {
        entries.sort_by_key(|(qname, _)| *qname);
        entries.dedup_by_key(|(qname, _)| *qname);
        Self { entries }
    }

    pub fn entries(&self) -> &[(SymbolHash, ObjectHash)] {
        &self.entries
    }

    pub fn get(&self, qname: SymbolHash) -> Option<ObjectHash> {
        self.entries
            .binary_search_by_key(&qname, |(qname, _)| *qname)
            .ok()
            .map(|index| self.entries[index].1)
    }

    pub fn insert(&mut self, qname: SymbolHash, hash: ObjectHash) {
        match self
            .entries
            .binary_search_by_key(&qname, |(qname, _)| *qname)
        {
            Ok(index) => self.entries[index].1 = hash,
            Err(index) => self.entries.insert(index, (qname, hash)),
        }
    }

    pub fn remove(&mut self, qname: SymbolHash) -> Option<ObjectHash> {
        match self
            .entries
            .binary_search_by_key(&qname, |(qname, _)| *qname)
        {
            Ok(index) => Some(self.entries.remove(index).1),
            Err(_) => None,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn encode(&self) -> Vec<u8> {
        let entries = self.encode_entries();
        let mut writer = Writer::new();
        writer.raw(SNAPSHOT_MAGIC);
        writer.u8(SNAPSHOT_VERSION);
        writer.u64(SnapshotGeneration::of(&entries).0);
        writer.raw(&entries);
        writer.finish()
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        let mut reader = Reader::new(bytes);
        if matches_legacy(bytes) {
            reader.bytes(4)?;
            reader.u8()?;
            return Self::decode_entries(&mut reader);
        }
        if reader.bytes(4)? != SNAPSHOT_MAGIC {
            bail!("invalid snapshot magic");
        }
        let version = reader.u8()?;
        if version != SNAPSHOT_VERSION {
            bail!("unsupported snapshot version {version}");
        }
        reader.u64()?;
        Self::decode_entries(&mut reader)
    }

    fn encode_entries(&self) -> Vec<u8> {
        let mut writer = Writer::new();
        writer.u32(self.entries.len() as u32);
        for (qname, hash) in &self.entries {
            writer.symbol(*qname);
            writer.hash(hash.0);
        }
        writer.finish()
    }

    /// Decode the entry table that follows the header of either format.
    fn decode_entries(reader: &mut Reader<'_>) -> Result<Self> {
        let count = reader.u32()? as usize;
        let mut entries = Vec::with_capacity(count);
        for _ in 0..count {
            entries.push((reader.symbol()?, ObjectHash(reader.hash()?)));
        }
        reader.finish()?;
        Ok(Self::from_entries(entries))
    }
}

/// Content identity of one written snapshot file.
///
/// A generation is a digest of the encoded entries, so equal generations mean
/// equal snapshot content: a cached decode stays valid exactly while the
/// generation is unchanged. Because the stamp is part of the file itself, a
/// reader never has to trust file system metadata (modification time
/// granularity, inode reuse after `rename`) to find out whether the content
/// changed, which keeps cache validation correct on every platform.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SnapshotGeneration(u64);

impl SnapshotGeneration {
    fn of(entries: &[u8]) -> Self {
        let digest = Hash32::sha256(entries);
        Self(u64::from_le_bytes(
            digest.as_bytes()[..8].try_into().expect("eight bytes"),
        ))
    }
}

/// Generation stamped into the header of an encoded snapshot.
///
/// `Ok(None)` for a file written before the header carried a generation: its
/// content cannot be identified without decoding it.
pub fn generation(header: &[u8]) -> Result<Option<SnapshotGeneration>> {
    if matches_legacy(header) {
        return Ok(None);
    }
    let mut reader = Reader::new(header);
    if reader.bytes(4)? != SNAPSHOT_MAGIC {
        bail!("invalid snapshot magic");
    }
    let version = reader.u8()?;
    if version != SNAPSHOT_VERSION {
        bail!("unsupported snapshot version {version}");
    }
    Ok(Some(SnapshotGeneration(reader.u64()?)))
}

fn matches_legacy(bytes: &[u8]) -> bool {
    bytes.get(..4) == Some(LEGACY_SNAPSHOT_MAGIC.as_slice())
        && bytes.get(4) == Some(&LEGACY_SNAPSHOT_VERSION)
}

impl FromIterator<(SymbolHash, ObjectHash)> for Snapshot {
    fn from_iter<T: IntoIterator<Item = (SymbolHash, ObjectHash)>>(iter: T) -> Self {
        Self::from_entries(iter.into_iter().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(bodies: &[&str]) -> Snapshot {
        Snapshot::from_entries(
            bodies
                .iter()
                .map(|body| {
                    (
                        SymbolHash::of(body),
                        ObjectHash(Hash32::sha256(body.as_bytes())),
                    )
                })
                .collect(),
        )
    }

    #[test]
    fn snapshot_round_trip() {
        let snapshot = snapshot(&["technical", "requirement"]);
        assert_eq!(Snapshot::decode(&snapshot.encode()).unwrap(), snapshot);
    }

    #[test]
    fn generation_matches_the_encoded_content() {
        let encoded = snapshot(&["technical", "requirement"]).encode();
        let stamped = generation(&encoded[..SNAPSHOT_HEADER_LEN]).unwrap();
        assert!(stamped.is_some());
        assert_eq!(stamped, generation(&encoded).unwrap());
    }

    #[test]
    fn generation_changes_with_the_content() {
        let first = snapshot(&["technical"]).encode();
        let second = snapshot(&["requirement"]).encode();
        assert_ne!(
            generation(&first[..SNAPSHOT_HEADER_LEN]).unwrap(),
            generation(&second[..SNAPSHOT_HEADER_LEN]).unwrap()
        );
    }

    #[test]
    fn legacy_snapshot_decodes_without_a_generation() {
        let mut writer = Writer::new();
        writer.raw(LEGACY_SNAPSHOT_MAGIC);
        writer.u8(LEGACY_SNAPSHOT_VERSION);
        writer.u32(1);
        writer.symbol(SymbolHash::of("technical"));
        writer.hash(Hash32::sha256(b"technical"));
        let legacy = writer.finish();

        assert_eq!(Snapshot::decode(&legacy).unwrap(), snapshot(&["technical"]));
        assert_eq!(generation(&legacy[..SNAPSHOT_HEADER_LEN]).unwrap(), None);
    }
}
