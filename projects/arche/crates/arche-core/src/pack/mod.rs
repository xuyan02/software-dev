use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::SystemTime;

use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};

use crate::hash::{CommitHash, Hash32};

pub const PACK_MAGIC: &[u8; 4] = b"PAK2";
/// Legacy transport format; still accepted by `decode`.
const PACK_VERSION: u8 = 1;
/// On-disk format with a sorted tail index.
const PACK_INDEXED_VERSION: u8 = 2;
/// Entry: kind (1) + hash (32) + record offset (8).
const INDEX_ENTRY_SIZE: usize = 41;
/// Footer: magic (4) + version (1) + index offset (8) + entry count (4).
const INDEX_FOOTER_MAGIC: &[u8; 4] = b"PIX2";
const INDEX_FOOTER_VERSION: u8 = 1;
const INDEX_FOOTER_SIZE: usize = 17;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PackKind {
    Object,
    Symbol,
    Commit,
    Pack,
}

impl PackKind {
    pub(crate) fn tag(self) -> u8 {
        match self {
            Self::Object => 0,
            Self::Symbol => 1,
            Self::Commit => 2,
            Self::Pack => 3,
        }
    }

    fn from_tag(tag: u8) -> Result<Self> {
        Ok(match tag {
            0 => Self::Object,
            1 => Self::Symbol,
            2 => Self::Commit,
            3 => Self::Pack,
            _ => bail!("unknown pack record kind {tag}"),
        })
    }
}

#[derive(Debug, Clone)]
pub struct PackRecord {
    pub kind: PackKind,
    pub hash: Hash32,
    pub payload: Vec<u8>,
}

fn encode_record(bytes: &mut Vec<u8>, record: &PackRecord) {
    bytes.push(record.kind.tag());
    bytes.extend_from_slice(record.hash.as_bytes());
    // The payload length has to fit the 32-bit prefix the format writes: a record larger than
    // that would be written with a length naming fewer bytes than follow it, which no reader
    // can decode, so it fails where the frame is built rather than at the other end.
    let size =
        u32::try_from(record.payload.len()).expect("a pack record is smaller than 2^32 bytes");
    bytes.extend_from_slice(&size.to_le_bytes());
    bytes.extend_from_slice(&record.payload);
}

/// Legacy pack without a tail index. Used by the push transport.
pub fn encode(records: &[PackRecord]) -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(PACK_MAGIC);
    bytes.push(PACK_VERSION);
    bytes.extend_from_slice(&crate::codec::record_count(records.len()).to_le_bytes());
    for record in records {
        encode_record(&mut bytes, record);
    }
    bytes
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct IndexEntry {
    kind: PackKind,
    hash: Hash32,
    /// Offset of the record header.
    offset: u64,
}

impl IndexEntry {
    fn key(self) -> (Hash32, u8) {
        (self.hash, self.kind.tag())
    }
}

fn encode_index_entry(bytes: &mut Vec<u8>, entry: IndexEntry) {
    bytes.push(entry.kind.tag());
    bytes.extend_from_slice(entry.hash.as_bytes());
    bytes.extend_from_slice(&entry.offset.to_le_bytes());
}

fn decode_index_entry(bytes: &[u8]) -> Result<IndexEntry> {
    if bytes.len() < INDEX_ENTRY_SIZE {
        bail!("truncated pack index entry");
    }
    Ok(IndexEntry {
        kind: PackKind::from_tag(bytes[0])?,
        hash: Hash32::from_bytes(bytes[1..33].try_into().expect("32 bytes")),
        offset: u64::from_le_bytes(bytes[33..41].try_into().expect("eight bytes")),
    })
}

/// Encode an on-disk pack with a sorted tail index.
///
/// Layout:
///
/// ```text
/// header (9)
/// records
/// index entries: kind + hash + record offset, sorted by (hash, kind)
/// footer: "PIX2" + version + index offset + entry count
/// ```
pub fn encode_indexed(records: &[PackRecord]) -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(PACK_MAGIC);
    bytes.push(PACK_INDEXED_VERSION);
    bytes.extend_from_slice(&(records.len() as u32).to_le_bytes());

    let mut entries = Vec::with_capacity(records.len());
    for record in records {
        entries.push(IndexEntry {
            kind: record.kind,
            hash: record.hash,
            offset: bytes.len() as u64,
        });
        encode_record(&mut bytes, record);
    }
    entries.sort_by_key(|entry| entry.key());

    let index_offset = bytes.len() as u64;
    for entry in &entries {
        encode_index_entry(&mut bytes, *entry);
    }
    bytes.extend_from_slice(INDEX_FOOTER_MAGIC);
    bytes.push(INDEX_FOOTER_VERSION);
    bytes.extend_from_slice(&index_offset.to_le_bytes());
    bytes.extend_from_slice(&(entries.len() as u32).to_le_bytes());
    bytes
}

/// A v2 pack whose index is a claim of its own: the record section holds `records`, and each
/// entry of `index` names the record the first number names, at the offset of the record the
/// second number names.
///
/// This is the shape a pack of another end has - a record section, and an index beside it that
/// says what the section holds - and it is not what this build writes: [`encode_indexed`] and
/// [`PackWriter`] index exactly the records they wrote. A test that needs a pack whose index
/// says something else about its records builds it here.
#[cfg(test)]
pub(crate) fn pack_with_index(records: &[PackRecord], index: &[(usize, usize)]) -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(PACK_MAGIC);
    bytes.push(PACK_INDEXED_VERSION);
    bytes.extend_from_slice(&(records.len() as u32).to_le_bytes());
    let mut offsets = Vec::new();
    for record in records {
        offsets.push(bytes.len() as u64);
        encode_record(&mut bytes, record);
    }
    let mut entries: Vec<IndexEntry> = index
        .iter()
        .map(|(name, offset)| IndexEntry {
            kind: records[*name].kind,
            hash: records[*name].hash,
            offset: offsets[*offset],
        })
        .collect();
    entries.sort_by_key(|entry| entry.key());
    let index_offset = bytes.len() as u64;
    for entry in &entries {
        encode_index_entry(&mut bytes, *entry);
    }
    bytes.extend_from_slice(INDEX_FOOTER_MAGIC);
    bytes.push(INDEX_FOOTER_VERSION);
    bytes.extend_from_slice(&index_offset.to_le_bytes());
    bytes.extend_from_slice(&(entries.len() as u32).to_le_bytes());
    bytes
}

/// Check that `path` holds a pack this build can read.
///
/// A pack is a container, not a record of a snapshot: its file name is the hash of
/// the record set it holds, which is not the hash of its bytes. What makes a pack
/// usable is therefore its shape - the magic, the format version and a tail index
/// that lies inside the file - rather than a hash of its content; the records it
/// carries are named after their own content and are checked where they are read.
///
/// This is the check a transfer makes before a pack it brought replaces a pack this
/// repository already serves: bytes that are not a pack at all would make every
/// record inside them unreadable.
pub fn check_file(path: &Path) -> Result<()> {
    let mut file = File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mut header = [0u8; 9];
    file.read_exact(&mut header)
        .with_context(|| format!("read the header of {}", path.display()))?;
    if &header[..4] != PACK_MAGIC {
        bail!("invalid pack magic");
    }
    match header[4] {
        PACK_VERSION => Ok(()),
        PACK_INDEXED_VERSION => {
            let len = file
                .metadata()
                .with_context(|| format!("read {}", path.display()))?
                .len();
            if len < (9 + INDEX_FOOTER_SIZE) as u64 {
                bail!("indexed pack is too short");
            }
            let (offset, count) = read_footer(&mut file)?;
            let index_len = count * INDEX_ENTRY_SIZE as u64;
            if offset < 9
                || offset
                    .checked_add(index_len)
                    .and_then(|end| end.checked_add(INDEX_FOOTER_SIZE as u64))
                    != Some(len)
            {
                bail!("pack index bounds are inconsistent");
            }
            Ok(())
        }
        other => bail!("unsupported pack version {other}"),
    }
}

/// How many packs a pack may hold, one inside the next.
///
/// A pack holds a pack as a record, and what a caller reasons about are the records inside it
/// ([`records_of`] lists them in its place): one level down is the level this repository
/// reads, and [`write_in_format`] carries a pack record on as the whole pack it is. What is
/// nested deeper is refused rather than descended, because the depth of the walk would
/// otherwise be a number the other end picks: a pack of a few dozen bytes can nest another
/// one, so an arrival of one body limit would be a call stack the size of the file.
const MAX_NESTED_PACK_DEPTH: u32 = 1;

/// Check that the pack at `path` holds the records it names, and no others.
///
/// A pack's index is what every reader answers out of: [`contains`] - and with it
/// `store::serves_the_record` and `store::holds_the_record` - says "this repository holds that
/// name" from the index alone, and a reader that was told a name reads the bytes the index
/// points at without hashing them. That is only an answer about the records when the payloads
/// agree with the names the index gives them, and a pack written by another end says nothing
/// of the sort: each record is at an offset its index chose, under a name its index chose.
///
/// So this is the check a pack is published with
/// ([`crate::repo::Repository::publish_incoming`]): the record section is walked from its
/// first record to its last, and what is checked is the section - not the index's list of it.
/// A v2 pack's index is a claim beside the records, and the two are not the same claim: the
/// records are what a conversion to the other format writes and what a repack lists
/// ([`write_in_format`], [`records_of`]), so a record the index does not name would still be
/// published under a name nothing checked, and one the index names at another record's offset
/// would be answered with the wrong bytes. Every record of the section is therefore hashed
/// against the name its own header gives it, the index has to name exactly the records the
/// section holds, and the header's count has to be how many there are.
///
/// A record of kind [`PackKind::Pack`] is a pack stored as a record, whose records are what a
/// reader asks for by name; they are checked the same way, one level down
/// ([`MAX_NESTED_PACK_DEPTH`]) - what is nested deeper is refused, so the walk's depth is a
/// property of this build and not a number the other end picks.
///
/// What it costs is one read of the file, a piece at a time, and no copy of a record: the file
/// arrived as a whole and this reads it once, the way [`check_file`] reads its head and its
/// tail.
pub fn check_records(path: &Path) -> Result<()> {
    let mut file = File::open(path).with_context(|| format!("open {}", path.display()))?;
    let len = file
        .metadata()
        .with_context(|| format!("read {}", path.display()))?
        .len();
    let mut piece = vec![0u8; PAYLOAD_PIECE];
    check_region(&mut file, 0, len, &mut piece, 0)
        .with_context(|| format!("check the records of {}", path.display()))
}

/// Check the records of the pack in `start..end` of `file`, and the records of the packs it
/// holds as records.
fn check_region(file: &mut File, start: u64, end: u64, piece: &mut [u8], depth: u32) -> Result<()> {
    let region = pack_region(file, start, end)?;
    // The index's entries by offset: the record section is walked in the order the records are
    // in, and the entry that names each one is the one at its offset.
    let mut named = region.entries.clone();
    named.sort_by_key(|entry| entry.offset);
    let mut held = 0usize;
    let mut offset = start + 9;
    while offset < region.records_end {
        let (kind, hash, payload, payload_end) = record_at(file, offset, region.records_end)?;
        let Some(entry) = named.get(held) else {
            bail!("the pack holds a record at offset {offset} that its index does not name");
        };
        if entry.offset != offset || entry.kind != kind || entry.hash != hash {
            bail!(
                "the record at offset {offset} of the pack is not the record its index names: the index names {} at offset {}",
                entry.hash.to_hex(),
                entry.offset
            );
        }
        held += 1;
        match kind {
            // A record of kind `Pack` is a pack stored as a record, and the records inside it
            // are records of this file at the offsets they have here: they are checked where
            // they are, one level down from this one.
            PackKind::Pack => {
                // A container record is the one kind whose name is not a hash of its
                // bytes: it is the name of the record set it holds (`stored_name`,
                // `record_set_name`). That name is what `contains`, `hashes` and every
                // other answer out of the index stand on, so it is judged here - the
                // records inside are checked one level down, but the record *around*
                // them would otherwise be published under a name no record set earned,
                // and `packs/<name>.pack` would name bytes whose own set name is
                // another.
                let held_by = pack_region(file, payload, payload_end)?;
                let earned = record_set_name_of(
                    held_by.entries.iter().map(|entry| (entry.kind, entry.hash)),
                );
                if earned != hash {
                    bail!(
                        "the pack record at offset {offset} is named {} but the record set it holds is {}",
                        hash.to_hex(),
                        earned.to_hex()
                    );
                }
                if depth >= MAX_NESTED_PACK_DEPTH {
                    bail!(
                        "the pack record at offset {offset} holds a pack inside a pack, which is deeper than a record set this repository reads"
                    );
                }
                check_region(file, payload, payload_end, piece, depth + 1)?;
            }
            kind => {
                let name = payload_name(file, kind, payload, payload_end, piece)?;
                if name != hash {
                    bail!(
                        "the record at offset {offset} of the pack is not the record its index names: {} is not the hash of its content",
                        hash.to_hex()
                    );
                }
            }
        }
        offset = payload_end;
    }
    if held != region.count || held != region.entries.len() {
        bail!(
            "the pack header says {} records, the record section holds {held} and its index names {}",
            region.count,
            region.entries.len()
        );
    }
    Ok(())
}

/// The record at `offset` of a record section ending at `end`: its kind, the name its header
/// gives it, and where its payload is.
fn record_at(file: &mut File, offset: u64, end: u64) -> Result<(PackKind, Hash32, u64, u64)> {
    if end - offset < 37 {
        bail!("unexpected end of pack record");
    }
    file.seek(SeekFrom::Start(offset))?;
    let mut header = [0u8; 37];
    file.read_exact(&mut header)?;
    let kind = PackKind::from_tag(header[0])?;
    let hash = Hash32::from_bytes(header[1..33].try_into().expect("32 bytes"));
    let size = u32::from_le_bytes(header[33..37].try_into().expect("four bytes")) as u64;
    let start = offset + 37;
    let payload_end = start
        .checked_add(size)
        .context("pack record offset overflow")?;
    if payload_end > end {
        bail!("unexpected end of pack record");
    }
    Ok((kind, hash, start, payload_end))
}

/// The name the payload in `start..end` of `file` earns as a record of `kind`, read a piece at
/// a time.
fn payload_name(
    file: &mut File,
    kind: PackKind,
    start: u64,
    end: u64,
    piece: &mut [u8],
) -> Result<Hash32> {
    file.seek(SeekFrom::Start(start))?;
    let mut payload = file.take(end - start);
    match kind {
        // The name of an object is the hash of its kind, its version and its fields, in that
        // order ([`crate::store::object_record_name`]): the payload holds the record version
        // and the kind tag ahead of the fields, and the magic a loose file carries is not part
        // of a pack record.
        PackKind::Object => {
            let mut header = [0u8; 2];
            payload
                .read_exact(&mut header)
                .context("read an object record header")?;
            crate::object::ObjectKind::from_tag(header[1])?;
            let mut hasher = Sha256::new();
            hasher.update([header[1], header[0]]);
            hash_the_rest(&mut payload, &mut hasher, piece)?;
            Ok(Hash32::from_bytes(hasher.finalize().into()))
        }
        // A symbol's name is the hash of its text, so bytes that are not text earn no name:
        // they are judged as they are read.
        PackKind::Symbol => symbol_name(payload, piece),
        PackKind::Commit => {
            let mut hasher = Sha256::new();
            hash_the_rest(&mut payload, &mut hasher, piece)?;
            Ok(Hash32::from_bytes(hasher.finalize().into()))
        }
        // A pack's own name is the record set it holds, which is the index's judgement
        // ([`stored_name`]) and not a hash of its bytes: what is checked here is the records
        // inside it.
        PackKind::Pack => unreachable!("a pack record is checked as a pack of its own"),
    }
}

/// Hash what is left of `reader`, a piece at a time.
fn hash_the_rest(mut reader: impl Read, hasher: &mut Sha256, piece: &mut [u8]) -> Result<()> {
    loop {
        let read = reader.read(piece)?;
        if read == 0 {
            return Ok(());
        }
        hasher.update(&piece[..read]);
    }
}

/// The name a symbol's text earns ([`crate::symbol::SymbolStore::hash`]), read from `payload` a
/// piece at a time.
///
/// The name is the hash of the text, so bytes that are not text earn no name at all - and a
/// character can straddle two pieces. The bytes of an unfinished sequence are carried into the
/// next piece, checked with the bytes that finish it, and hashed once, so a symbol is judged
/// without being held whole.
fn symbol_name(mut payload: impl Read, piece: &mut [u8]) -> Result<Hash32> {
    let mut hasher = Sha256::new();
    let mut carried: Vec<u8> = Vec::new();
    loop {
        let read = payload.read(piece)?;
        if read == 0 {
            break;
        }
        let mut joined = std::mem::take(&mut carried);
        joined.extend_from_slice(&piece[..read]);
        match std::str::from_utf8(&joined) {
            Ok(_) => hasher.update(&joined),
            Err(error) if error.error_len().is_some() => {
                bail!("a symbol record holds bytes that are not UTF-8")
            }
            Err(error) => {
                let text = error.valid_up_to();
                hasher.update(&joined[..text]);
                carried = joined[text..].to_vec();
            }
        }
    }
    if !carried.is_empty() {
        bail!("a symbol record ends in the middle of a character");
    }
    Ok(Hash32::from_bytes(hasher.finalize().into()))
}

/// What stands on a pack's name, against the record set that name stands for.
///
/// A pack is stored under the name of the record set it holds, and every question about a
/// pack file is this one: does the file earn the name it is stored under? The name is not
/// the answer - a version that appended to a pack without renaming leaves a file whose name
/// describes the set it grew from - so a place that asks it asks it here, and the answer
/// means the same thing to a transfer, to a publication and to a collection pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Occupant {
    /// No file stands on the name.
    Free,
    /// The file holds the record set the name spells, whatever its bytes.
    Earns,
    /// The file holds another record set, which earns another name.
    AnotherSet,
    /// The file is there, and its records earn no name this build can read: it was read, and
    /// what it holds is not a pack of this build (a magic, a version or an index bound that
    /// failed, or a record section that ends short). Nothing can be served from it.
    Unreadable,
    /// The file is there, and it could not be read this time: a permission, the process out
    /// of file handles, or a file that kept changing while it was read. Nothing is known
    /// about the records under it, so a publication must not take its name - a transient
    /// failure would otherwise overwrite a pack that may be the only copy of its records.
    Unknown,
}

/// What stands on `path`, against the record set `name` stands for.
///
/// This is the one judgement of "this file earns this name": [`stored_name`] is the read it
/// is made of, and the answers are what every caller has to tell apart - a name to take, a
/// set already here, a set to move to its own name, a file nothing can be served from, and a
/// file this read could not judge.
pub fn occupant(path: &Path, name: Hash32) -> Occupant {
    match load_stable_index(path) {
        Ok(None) => Occupant::Free,
        Ok(Some((_, index))) => {
            let stored = set_name(index.entries.iter().map(|entry| (entry.kind, entry.hash)));
            if stored == name {
                Occupant::Earns
            } else {
                Occupant::AnotherSet
            }
        }
        // A file that is there and whose index cannot be read - another build's format, a
        // writer killed halfway - holds no name this repository can answer for. A file this
        // read could not open or read is not the same thing: it may hold any record set at
        // all, so nothing may be concluded about the name it stands on.
        Err(error) => {
            if crate::pack::index::the_read_failed(&error) {
                Occupant::Unknown
            } else {
                Occupant::Unreadable
            }
        }
    }
}

/// Where the bytes of a record are.
///
/// A record set a pass has to write again - a fold of the packs, a collection that keeps
/// part of them - is held by name, `(kind, hash)`, and the records themselves stay in the
/// files they already are in. This is what such a pass keeps per record instead of the
/// record: where to read it from when the pack that holds it is written ([`PackWriter`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordPlace {
    /// The loose record file at `path`: its payload follows its first `skip` bytes.
    Loose { path: PathBuf, skip: usize },
    /// The record inside the pack at `path`, whose 37-byte header starts at `offset`.
    Packed { path: PathBuf, offset: u64 },
}

/// A record inside a pack, and where its bytes are.
pub type RecordAt = (PackKind, Hash32, RecordPlace);

/// Every record the pack at `path` holds, by name, with where its bytes are.
///
/// A pack is a container, and a container of containers: a record of kind [`PackKind::Pack`]
/// is a pack that arrived from another end and was stored as a record. What a caller
/// reasons about is the records, so such a record is read here and the records inside it are
/// listed in its place - at the offsets they have in this file, so listing them does not
/// read them.
///
/// `None` answers for a path that is not there: a repack collected it between the listing
/// that named it and this read, and its records are in the pack that replaced it.
pub fn records_of(path: &Path) -> Result<Option<Vec<RecordAt>>> {
    let Some(index) = pack_index(path)? else {
        return Ok(None);
    };
    let inside = |entry: IndexEntry| {
        (
            entry.kind,
            entry.hash,
            RecordPlace::Packed {
                path: path.to_path_buf(),
                offset: entry.offset,
            },
        )
    };
    let mut records = Vec::with_capacity(index.entries.len());
    for entry in &index.entries {
        if entry.kind == PackKind::Pack {
            for inner in index.nested_entries(*entry)? {
                records.push(inside(inner));
            }
        } else {
            records.push(inside(*entry));
        }
    }
    Ok(Some(records))
}

/// A pack written one record at a time.
///
/// A pass that rewrites a record set holds the set by name and the records in the files they
/// are already in ([`RecordPlace`]), so the pack is written as the records are read: what is
/// held for the whole of it is the index of the set - one entry per record - and one record
/// at a time as it is copied. The peak a rewrite costs is therefore the name of the record
/// set and its index, not the bytes it holds.
///
/// The loose records held whole are a symbol ([`PackKind::Symbol`]), whose name is the hash of
/// its text, and a pack ([`PackKind::Pack`]), whose name is the name of the record set it holds
/// rather than the hash of its bytes, so it is judged by decoding it - and decoding needs the
/// file whole. Every other record - loose or packed - is read and hashed a piece at a time, so
/// a single large record does not become a copy of itself here.
pub struct PackWriter<W: Write> {
    target: W,
    indexed: bool,
    /// Where the next record goes.
    position: u64,
    /// How many records the header promises.
    count: usize,
    entries: Vec<IndexEntry>,
    /// The packs records are read from, opened once for the pass rather than once per
    /// record.
    sources: HashMap<PathBuf, File>,
}

impl<W: Write> PackWriter<W> {
    /// Start a pack of `count` records, in the format `indexed` names.
    ///
    /// The count comes from the set the caller holds by name, so the header can be written
    /// before the first record is read - there is nothing to seek back to.
    pub fn new(mut target: W, indexed: bool, count: usize) -> Result<Self> {
        let promised =
            u32::try_from(count).context("a pack holds more records than its header can say")?;
        let mut header = [0u8; 9];
        header[..4].copy_from_slice(PACK_MAGIC);
        header[4] = if indexed {
            PACK_INDEXED_VERSION
        } else {
            PACK_VERSION
        };
        header[5..].copy_from_slice(&promised.to_le_bytes());
        target.write_all(&header).context("write the pack header")?;
        Ok(Self {
            target,
            indexed,
            position: 9,
            count,
            entries: Vec::with_capacity(count),
            sources: HashMap::new(),
        })
    }

    /// Write the record `kind`/`hash`, read from `place`.
    ///
    /// What the place names is checked as it is copied, and the check is what a pack is
    /// trusted on: every reader answers "this repository holds that name" out of the pack's
    /// index alone ([`contains`], which is what `store::serves_the_record` and its
    /// "the bytes are already in hand" form `store::holds_the_record` ask), so a pack may
    /// store a record only under the name its content earns. A loose record is checked
    /// against its own content - the bytes written into the pack are the bytes that were
    /// checked - and a packed one against the index entry that names it, which is an answer
    /// about the record because the pack it is read from was checked when it was published
    /// ([`check_records`]).
    ///
    /// A loose file is the case this matters for: it is written under its final name, so a
    /// writer killed halfway, a copy interrupted and a file an older version wrote all leave
    /// bytes on a name that are not the record there. Such a file is refused here rather
    /// than published into a pack, and the refusal leaves it where it is: answering "not
    /// served" is what makes a transfer carry it again, and the checked copy a transfer
    /// brings is what repairs it.
    pub fn copy(&mut self, kind: PackKind, hash: Hash32, place: &RecordPlace) -> Result<()> {
        match place {
            RecordPlace::Loose { path, skip } => {
                // A pack is not a record of a record tree: its file name is not a hash of its
                // bytes but the name of the record set it holds, so it is judged by decoding
                // it ([`crate::store::check_record_content`]). That needs the whole file, and
                // it is the one place this pass reads whole - the check that judges every
                // other loose record reads the file a piece at a time.
                if kind == PackKind::Pack {
                    let bytes =
                        fs::read(path).with_context(|| format!("read {}", path.display()))?;
                    crate::store::check_record_content(kind, hash, &bytes)?;
                    let skip = *skip as u64;
                    let size = (bytes.len() as u64).checked_sub(skip).with_context(|| {
                        format!("{} does not hold a record payload", path.display())
                    })?;
                    write_record_header(
                        &mut self.target,
                        &mut self.entries,
                        &mut self.position,
                        kind,
                        hash,
                        size,
                    )?;
                    self.target.write_all(&bytes[skip as usize..])?;
                    return Ok(());
                }
                // The record is checked against its name a piece at a time, and copied the
                // same way: a loose record can be as large as the transfer limit, and the
                // peak this pass may cost is the index of the set and one record at a time
                // (`PackWriter`). Only a symbol is held whole, because its name is the hash
                // of its text. Both reads are of the one handle, because the record can be
                // unlinked by a repack while it is copied.
                let mut file =
                    File::open(path).with_context(|| format!("read {}", path.display()))?;
                if !crate::store::the_open_loose_record_serves(&mut file, path, kind, hash)? {
                    bail!(
                        "{} is not the record {} stands for, so it is not published into a pack",
                        path.display(),
                        hash.to_hex()
                    );
                }
                let length = file
                    .metadata()
                    .with_context(|| format!("read {}", path.display()))?
                    .len();
                let skip = *skip as u64;
                let size = length.checked_sub(skip).with_context(|| {
                    format!("{} does not hold a record payload", path.display())
                })?;
                write_record_header(
                    &mut self.target,
                    &mut self.entries,
                    &mut self.position,
                    kind,
                    hash,
                    size,
                )?;
                file.seek(SeekFrom::Start(skip))?;
                let copied = std::io::copy(&mut file.take(size), &mut self.target)?;
                if copied != size {
                    bail!("unexpected end of loose record");
                }
                Ok(())
            }
            RecordPlace::Packed { path, offset } => {
                // Split the writer's fields: the record is copied from a file this pass
                // keeps open while it is written to the target.
                let Self {
                    target,
                    entries,
                    position,
                    sources,
                    ..
                } = self;
                if !sources.contains_key(path) {
                    let file =
                        File::open(path).with_context(|| format!("open {}", path.display()))?;
                    sources.insert(path.clone(), file);
                }
                let file = sources.get_mut(path).expect("inserted above");
                let (start, end) = record_region(
                    file,
                    IndexEntry {
                        kind,
                        hash,
                        offset: *offset,
                    },
                )
                .with_context(|| format!("read record {} of {}", hash.to_hex(), path.display()))?;
                write_record_header(target, entries, position, kind, hash, end - start)?;
                file.seek(SeekFrom::Start(start))?;
                let copied = std::io::copy(&mut file.take(end - start), target)?;
                if copied != end - start {
                    bail!("unexpected end of pack record");
                }
                Ok(())
            }
        }
    }

    /// Write the tail index (the indexed format) and hand the target back.
    pub fn finish(mut self) -> Result<W> {
        if self.entries.len() != self.count {
            bail!(
                "a pack was promised {} records and written {}",
                self.count,
                self.entries.len()
            );
        }
        if self.indexed {
            let mut entries = std::mem::take(&mut self.entries);
            entries.sort_by_key(|entry| entry.key());
            let mut bytes =
                Vec::with_capacity(entries.len() * INDEX_ENTRY_SIZE + INDEX_FOOTER_SIZE);
            for entry in &entries {
                encode_index_entry(&mut bytes, *entry);
            }
            bytes.extend_from_slice(INDEX_FOOTER_MAGIC);
            bytes.push(INDEX_FOOTER_VERSION);
            bytes.extend_from_slice(&self.position.to_le_bytes());
            bytes.extend_from_slice(&(entries.len() as u32).to_le_bytes());
            self.target
                .write_all(&bytes)
                .context("write the pack index")?;
        }
        Ok(self.target)
    }
}

/// Write the 37-byte header of a record at `position`, and record where it starts.
fn write_record_header<W: Write>(
    target: &mut W,
    entries: &mut Vec<IndexEntry>,
    position: &mut u64,
    kind: PackKind,
    hash: Hash32,
    size: u64,
) -> Result<()> {
    let size = u32::try_from(size).context("a record is larger than its header can say")?;
    let mut header = [0u8; 37];
    header[0] = kind.tag();
    header[1..33].copy_from_slice(hash.as_bytes());
    header[33..37].copy_from_slice(&size.to_le_bytes());
    target.write_all(&header).context("write the pack record")?;
    entries.push(IndexEntry {
        kind,
        hash,
        offset: *position,
    });
    *position += 37 + size as u64;
    Ok(())
}

/// The tail index of a v2 pack, as its footer gives it: where the index starts, and how
/// many entries it holds.
fn read_footer(file: &mut File) -> Result<(u64, u64)> {
    file.seek(SeekFrom::End(-(INDEX_FOOTER_SIZE as i64)))
        .context("seek in the pack index footer")?;
    let mut footer = [0u8; INDEX_FOOTER_SIZE];
    file.read_exact(&mut footer)
        .context("read the pack index footer")?;
    if &footer[..4] != INDEX_FOOTER_MAGIC {
        bail!("invalid pack index footer");
    }
    if footer[4] != INDEX_FOOTER_VERSION {
        bail!("unsupported pack index version {}", footer[4]);
    }
    let offset = u64::from_le_bytes(footer[5..13].try_into().expect("eight bytes"));
    let count = u32::from_le_bytes(footer[13..17].try_into().expect("four bytes")) as u64;
    Ok((offset, count))
}

/// Write the pack at `source` to `target` in the format `indexed` names: the indexed v2
/// pack, or the legacy v1 one.
///
/// The two formats hold the same records in the same layout - a v2 pack is the record
/// section of a v1 pack followed by the tail index that says where each record is - so
/// turning one into the other is copying the records and writing, or dropping, that
/// index. What this holds is the index (one entry per record) and one record header at a
/// time, never the records: a pack arrives as a whole pack and its size belongs to the
/// other end, so a transfer publishes it in the format its repository holds without
/// reading it through ([`check_file`] checks a pack's shape for the same reason).
///
/// The record section is checked as it is copied - the kind, the hash and the size of
/// every record, and that the records end where the header and the index say - because
/// what this writes is a pack the repository serves from then on: a conversion that meets
/// a record section it cannot read fails, and the caller publishes nothing.
pub fn write_in_format(source: &Path, mut target: impl Write, indexed: bool) -> Result<()> {
    let mut file = File::open(source).with_context(|| format!("open {}", source.display()))?;
    let len = file
        .metadata()
        .with_context(|| format!("read {}", source.display()))?
        .len();
    let mut header = [0u8; 9];
    file.read_exact(&mut header)
        .with_context(|| format!("read the header of {}", source.display()))?;
    if &header[..4] != PACK_MAGIC {
        bail!("invalid pack magic");
    }
    let count = u32::from_le_bytes(header[5..9].try_into().expect("four bytes")) as u64;
    // Where the records end: a v1 pack ends with its last record, and a v2 pack follows
    // them with the index whose offset the footer names.
    let record_end = match header[4] {
        PACK_VERSION => len,
        PACK_INDEXED_VERSION => {
            if len < (9 + INDEX_FOOTER_SIZE) as u64 {
                bail!("indexed pack is too short");
            }
            let (offset, entries) = read_footer(&mut file)?;
            if offset < 9
                || offset
                    .checked_add(entries * INDEX_ENTRY_SIZE as u64)
                    .and_then(|end| end.checked_add(INDEX_FOOTER_SIZE as u64))
                    != Some(len)
            {
                bail!("pack index bounds are inconsistent");
            }
            offset
        }
        other => bail!("unsupported pack version {other}"),
    };
    // A record occupies at least its 37-byte header, so a count the record section cannot
    // hold fails here instead of reserving entries that cannot exist: the count comes from
    // the other end.
    if count > record_end.saturating_sub(9) / 37 {
        bail!(
            "pack record count {count} exceeds the {} record bytes",
            record_end.saturating_sub(9)
        );
    }
    let mut written_header = header;
    written_header[4] = if indexed {
        PACK_INDEXED_VERSION
    } else {
        PACK_VERSION
    };
    target
        .write_all(&written_header)
        .context("write the pack header")?;
    file.seek(SeekFrom::Start(9))?;
    let mut entries = Vec::with_capacity(count as usize);
    let mut position = 9u64;
    let mut record_header = [0u8; 37];
    while position < record_end {
        if record_end - position < 37 {
            bail!("unexpected end of pack record");
        }
        file.read_exact(&mut record_header)?;
        let kind = PackKind::from_tag(record_header[0])?;
        let hash = Hash32::from_bytes(record_header[1..33].try_into().expect("32 bytes"));
        let size = u32::from_le_bytes(record_header[33..37].try_into().expect("four bytes")) as u64;
        let end = position
            .checked_add(37 + size)
            .context("pack record offset overflow")?;
        if end > record_end {
            bail!("unexpected end of pack record");
        }
        entries.push(IndexEntry {
            kind,
            hash,
            offset: position,
        });
        target.write_all(&record_header)?;
        let copied = std::io::copy(&mut (&mut file).take(size), &mut target)?;
        if copied != size {
            bail!("unexpected end of pack record");
        }
        position = end;
    }
    if entries.len() as u64 != count {
        bail!(
            "pack record count {count} does not match the {} records it holds",
            entries.len()
        );
    }
    if indexed {
        entries.sort_by_key(|entry| entry.key());
        let mut bytes = Vec::with_capacity(entries.len() * INDEX_ENTRY_SIZE + INDEX_FOOTER_SIZE);
        for entry in &entries {
            encode_index_entry(&mut bytes, *entry);
        }
        bytes.extend_from_slice(INDEX_FOOTER_MAGIC);
        bytes.push(INDEX_FOOTER_VERSION);
        bytes.extend_from_slice(&record_end.to_le_bytes());
        bytes.extend_from_slice(&(entries.len() as u32).to_le_bytes());
        target.write_all(&bytes).context("write the pack index")?;
    }
    Ok(())
}

/// Read the footer and validate that the index covers the tail exactly.
fn decode_index_footer(bytes: &[u8]) -> Result<(usize, usize)> {
    if bytes.len() < 9 + INDEX_FOOTER_SIZE {
        bail!("indexed pack is too short");
    }
    let footer = &bytes[bytes.len() - INDEX_FOOTER_SIZE..];
    if &footer[..4] != INDEX_FOOTER_MAGIC {
        bail!("invalid pack index footer");
    }
    if footer[4] != INDEX_FOOTER_VERSION {
        bail!("unsupported pack index version {}", footer[4]);
    }
    let offset = u64::from_le_bytes(footer[5..13].try_into().expect("eight bytes"));
    let count = u32::from_le_bytes(footer[13..17].try_into().expect("four bytes")) as usize;
    let offset = usize::try_from(offset).context("pack index offset does not fit usize")?;
    let index_len = count
        .checked_mul(INDEX_ENTRY_SIZE)
        .context("pack index size overflow")?;
    if offset < 9
        || offset
            .checked_add(index_len)
            .and_then(|end| end.checked_add(INDEX_FOOTER_SIZE))
            != Some(bytes.len())
    {
        bail!("pack index bounds are inconsistent");
    }
    Ok((offset, count))
}

/// Read the records of a pack: the v1 transport format and the v2 indexed format both.
///
/// A v2 pack is its record section followed by a tail index ([`encode_indexed`]), and only
/// the record section is decoded here; the index is checked for bounds and then skipped, so
/// the records are read in the order the file holds them, each with the payload its own
/// header gives. The header's record count has to be one the record section can hold
/// (`count <= record_bytes / 37`), the records have to tile the section exactly - bytes left
/// over before the index, or the end of a v1 file, are `pack has trailing bytes before its
/// index` - and a magic or version this build does not know is an error.
///
/// The answer is the whole payload of every record in memory: this is the reader for a
/// caller that wants the records themselves, while [`records_of`] and [`find_into`] list and
/// move them without a copy. Records whose payload is a pack are returned as they are; it is
/// [`records_of`] that reads inside one.
pub fn decode(bytes: &[u8]) -> Result<Vec<PackRecord>> {
    if bytes.len() < 9 {
        bail!("pack is too short");
    }
    if &bytes[..4] != PACK_MAGIC {
        bail!("invalid pack magic");
    }
    let record_end = match bytes[4] {
        PACK_VERSION => bytes.len(),
        PACK_INDEXED_VERSION => decode_index_footer(bytes)?.0,
        other => bail!("unsupported pack version {other}"),
    };
    let count = u32::from_le_bytes(bytes[5..9].try_into().expect("four bytes")) as usize;
    // A record occupies at least its 37-byte header, so a count the record
    // section cannot hold is rejected before it becomes a capacity.
    if count > (record_end - 9) / 37 {
        bail!(
            "pack record count {count} exceeds the {} record bytes",
            record_end - 9
        );
    }
    let mut position = 9;
    let mut records = Vec::with_capacity(count);
    for _ in 0..count {
        let header = bytes
            .get(position..position + 37)
            .context("unexpected end of pack record")?;
        let kind = PackKind::from_tag(header[0])?;
        let hash = Hash32::from_bytes(header[1..33].try_into().expect("32 bytes"));
        let size = u32::from_le_bytes(header[33..37].try_into().expect("four bytes")) as usize;
        position += 37;
        let payload = bytes
            .get(position..position + size)
            .context("unexpected end of pack payload")?
            .to_vec();
        position += size;
        records.push(PackRecord {
            kind,
            hash,
            payload,
        });
    }
    if position != record_end {
        bail!("pack has trailing bytes before its index");
    }
    Ok(records)
}

mod bundle;
mod index;

pub use bundle::{PushBundle, RefCommand, decode_bundle, encode_bundle};
pub(crate) use index::invalidate_pack;
use index::{
    PackIndex, ask_the_packs_of, load_stable_index, pack_index, pack_region, pack_set,
    record_region,
};

/// How much of one record is read at a time.
///
/// A record can be a record set - a pack a listing named - so what reading one costs is
/// decided here and not by the file: a piece is what a reader holds of a record while it
/// reads the record, and it is what a caller that answers with the record appends to the
/// answer it is building.
const PAYLOAD_PIECE: usize = 64 * 1024;

/// Domain separator of a pack name, so a name cannot be confused with the hash of
/// a record or with the hash of the file's bytes.
const PACK_SET_DOMAIN: &[u8] = b"arche-pack-set-1";

/// The name a pack is stored under: the hash of the record set it holds.
///
/// The bytes of a pack depend on how it was built - which records went into it in
/// which order, and whether it was written whole or published as a segment of the
/// record set - while the set of records it holds does not. Naming a pack after that
/// set is what lets the name answer "are these records already here": two
/// repositories that ended up with the same records give the pack the same name, and
/// a different name means a different set. A name taken from the file's bytes would
/// make the same records arrive under a fresh name every time a pack was rewritten.
pub fn record_set_name(records: &[PackRecord]) -> Hash32 {
    set_name(records.iter().map(|record| (record.kind, record.hash)))
}

/// The name a record set earns, from the names of its records alone.
///
/// [`record_set_name`] asks the same question of records a caller holds; this is the form
/// for a caller that holds the set by name - a pass that rewrites a pack it has not read.
pub fn record_set_name_of(records: impl Iterator<Item = (PackKind, Hash32)>) -> Hash32 {
    set_name(records)
}

fn set_name(entries: impl Iterator<Item = (PackKind, Hash32)>) -> Hash32 {
    let mut records = entries
        .map(|(kind, hash)| (kind.tag(), hash))
        .collect::<Vec<_>>();
    records.sort();
    records.dedup();
    let mut hasher = Sha256::new();
    hasher.update(PACK_SET_DOMAIN);
    hasher.update((records.len() as u64).to_le_bytes());
    for (kind, hash) in records {
        hasher.update([kind]);
        hasher.update(hash.as_bytes());
    }
    Hash32::from_bytes(hasher.finalize().into())
}

/// The name the content of `path` earns: the hash of the record set it holds.
///
/// Reading a pack's name is reading its tail index, not its records, so this is
/// cheap enough to check the name of a pack a listing names against the pack
/// stored here.
///
/// The index is not taken from the cache [`contains`], [`find`] and [`hashes`]
/// read packs through. What is named here is a file that is about to stop being
/// that path's file - the temporary file a repack publishes, the pack a transfer
/// staged - and the answer is wanted once; an entry keyed by such a path would hold
/// the file open and never be asked for again, and a repack runs after every push.
pub fn stored_name(path: &Path) -> Result<Hash32> {
    let (_, index) = load_stable_index(path)?.with_context(|| {
        format!(
            "pack {} is no longer there, so it names no records",
            path.display()
        )
    })?;
    Ok(set_name(
        index.entries.iter().map(|entry| (entry.kind, entry.hash)),
    ))
}

/// The name the record set in `path` earns, or `None` when the read learned nothing about it.
///
/// `None` is [`stored_name`]'s `Ok(None)` - the path stopped naming a file - and also the
/// state that answers the same question for a caller walking a listing: the file kept changing
/// while it was read. A repack, a `gc` and a `name_pack` all replace or rename packs while a
/// transfer lists them, and the records of such a pack are in the pack that replaced it, so a
/// caller iterating a listing skips it ([`records_of`] answers `None` for the same reason).
///
/// What is still an error is a file that is there and cannot be read, or that is not a pack
/// this build reads: nothing else in the listing holds those records.
pub fn stored_name_if_there(path: &Path) -> Result<Option<Hash32>> {
    match load_stable_index(path) {
        Ok(Some((_, index))) => Ok(Some(set_name(
            index.entries.iter().map(|entry| (entry.kind, entry.hash)),
        ))),
        Ok(None) => Ok(None),
        Err(error) if error.downcast_ref::<index::KeptChanging>().is_some() => Ok(None),
        Err(error) => Err(error),
    }
}

/// The hashes of every record of `kind` the packs of `dir` hold.
///
/// Records move into packs: a repack collects the loose files and removes them,
/// so a caller that lists what a repository can serve - or asks whether a record
/// is there - cannot stop at the loose files next to the packs.
///
/// The packs themselves are read once for the state the record set is in, and not once
/// per lookup: a listing that asks about every record of a repository does not walk the
/// pack directory once per record.
///
/// A pack stored as a record contributes the records inside it, the same way [`records_of`]
/// lists them: the listing of a record set is the set a reader can serve, not the files it
/// is kept in.
pub fn hashes(dir: &Path, kind: PackKind) -> Result<Vec<Hash32>> {
    let mut hashes = Vec::new();
    for index in pack_set(dir)?.iter() {
        hashes.extend(
            held_entries(index)?
                .into_iter()
                .filter(|record| record.kind == kind)
                .map(|record| record.hash),
        );
    }
    Ok(hashes)
}

/// Every record a pack holds, by name: its own entries, with each record of kind
/// [`PackKind::Pack`] replaced by the records inside it ([`records_of`]'s expansion, for a
/// reader).
///
/// A pack that holds a pack is a record set this repository stores and checks
/// ([`check_records`]), so the records inside it are records this repository holds: a lookup
/// that stopped at the outer index answered "no such record" about a record the repository
/// demonstrably serves.
fn held_entries(index: &PackIndex) -> Result<Vec<IndexEntry>> {
    let mut entries = Vec::with_capacity(index.entries.len());
    for entry in &index.entries {
        if entry.kind == PackKind::Pack {
            entries.extend(index.nested_entries(*entry)?);
        } else {
            entries.push(*entry);
        }
    }
    Ok(entries)
}

/// Whether the packs of `dir` hold the record `kind`/`hash`.
///
/// The answer is the packs' indexes, not their payloads: a record is where an index says it
/// is, and the bytes there are the record that name spells because the pack was checked when
/// it was published ([`check_records`]). That is what makes this cheap enough to ask about
/// every name of a listing, and it is why nothing else may store a pack without that check.
pub fn contains(dir: &Path, kind: PackKind, hash: Hash32) -> Result<bool> {
    let found = ask_the_packs_of(dir, |index| {
        if index.find(kind, hash).is_some() {
            return Ok(Some(()));
        }
        // A record inside a pack stored as a record is a record of this repository
        // ([`records_of`]), so it is answered for as well. Only a pack that holds a pack has
        // records below its own index, and that is not the common case: a miss that has no
        // nested pack to look in answers here without building the expanded listing
        // (`held_entries`), so asking about a name this repository does not hold - what a
        // transfer does about every name of a listing it is fetching - stays the binary search
        // above.
        for entry in index
            .entries
            .iter()
            .filter(|entry| entry.kind == PackKind::Pack)
        {
            if index
                .nested_entries(*entry)?
                .iter()
                .any(|inner| inner.kind == kind && inner.hash == hash)
            {
                return Ok(Some(()));
            }
        }
        Ok(None)
    })?;
    Ok(found.is_some())
}

/// The whole payload of the record `kind`/`hash`, from the first pack of `dir` that holds it.
///
/// The answer is `None` when no pack of `dir` holds that name - a name no pack holds any more
/// is not an error ([`find_into`] answers `false` for the same state). The payload is taken
/// into a `Vec` of its own, which is what a caller that wants the record asks for; a caller
/// answering with the record a piece at a time asks [`find_into`] instead, and one that wants
/// the record's place rather than its bytes asks [`records_of`].
///
/// A record that is a pack stored inside another pack is not what this answers for: what a
/// caller looks up by name is a record of the repository, and the records inside such a pack
/// are answered for in its place (`held_entries`).
pub fn find(dir: &Path, kind: PackKind, hash: Hash32) -> Result<Option<Vec<u8>>> {
    let mut payload = Vec::new();
    let found = find_into(dir, kind, hash, &mut |piece| {
        payload.extend_from_slice(piece);
        Ok(true)
    })?;
    Ok(found.then_some(payload))
}

/// The payload of one record, taken to `into` a piece at a time, and whether a pack of `dir`
/// holds that name at all.
///
/// This is [`find`] for a caller that is answering with the record: what it holds of the
/// record at one time is one piece, not the whole payload, and a caller that has decided the
/// record is not one it will carry answers `false` to a piece - no room for it, or larger
/// than one answer may be - and the read stops there (see `PackIndex::read_payload_into`).
/// The record is the first pack that names it, in the order of the set, and a name no pack
/// holds any more answers `false` like [`find`] answers `None`.
pub fn find_into(
    dir: &Path,
    kind: PackKind,
    hash: Hash32,
    into: &mut dyn FnMut(&[u8]) -> Result<bool>,
) -> Result<bool> {
    for index in pack_set(dir)?.iter() {
        if let Some(record) = index.find(kind, hash) {
            index.read_payload_into(record, into)?;
            return Ok(true);
        }
        // The records of a pack stored inside this one are records of this file, at the
        // offsets they have here ([`records_of`]), so a name held that way is answered for
        // as well.
        for entry in index
            .entries
            .iter()
            .filter(|entry| entry.kind == PackKind::Pack)
        {
            if let Some(record) = index
                .nested_entries(*entry)?
                .into_iter()
                .find(|inner| inner.kind == kind && inner.hash == hash)
            {
                index.read_payload_into(record, into)?;
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Whether a pack already carries the tail index.
pub fn is_indexed(path: &Path) -> Result<bool> {
    let mut file = File::open(path)?;
    let mut header = [0u8; 5];
    file.read_exact(&mut header)?;
    if &header[..4] != PACK_MAGIC {
        bail!("invalid pack magic");
    }
    Ok(header[4] == PACK_INDEXED_VERSION)
}

#[cfg(test)]
mod tests {
    use super::index::{
        MAX_OPEN_PACK_FILES, PackIndex, PackSet, SET_READS, cached_paths, held_pack_files,
        pack_set_reads, pack_stamp, room_for_set,
    };
    use super::*;
    use tempfile::TempDir;

    fn record(kind: PackKind, payload: &[u8]) -> PackRecord {
        PackRecord {
            kind,
            hash: Hash32::sha256(payload),
            payload: payload.to_vec(),
        }
    }

    fn write_pack(dir: &TempDir, bytes: &[u8]) -> PathBuf {
        let packs = dir.path().join("packs");
        fs::create_dir_all(&packs).unwrap();
        let path = packs.join("test.pack");
        fs::write(&path, bytes).unwrap();
        path
    }

    /// A pack that arrives from another end is checked by its shape before it is
    /// stored: it is a container, so what has to hold is that this build can read
    /// it at all - the magic, the version, and a tail index inside the file.
    #[test]
    fn a_written_pack_checks_out_and_what_is_not_a_pack_does_not() {
        let dir = TempDir::new().unwrap();
        let records = vec![record(PackKind::Commit, b"commit-one")];
        let indexed = encode_indexed(&records);
        let path = write_pack(&dir, &indexed);
        check_file(&path).unwrap();

        let legacy = dir.path().join("packs").join("legacy.pack");
        fs::write(&legacy, encode(&records)).unwrap();
        check_file(&legacy).unwrap();

        let mut truncated = indexed.clone();
        truncated.truncate(indexed.len() - 5);
        fs::write(&path, &truncated).unwrap();
        assert!(check_file(&path).is_err(), "a cut-off index checked out");

        fs::write(&path, b"not a pack at all").unwrap();
        assert!(
            check_file(&path).is_err(),
            "bytes that are no pack checked out"
        );
    }

    /// The two formats hold the same records, so a pack can be published in the format a
    /// repository holds whichever one it arrived in: what is written reads back as the
    /// same record set as the pack it was converted from, and the name that set earns is
    /// the same either way.
    #[test]
    fn a_pack_written_in_the_other_format_holds_the_same_records() {
        let dir = TempDir::new().unwrap();
        let records = vec![
            record(PackKind::Commit, b"commit-one"),
            record(PackKind::Object, b"object-one"),
            record(PackKind::Symbol, b"symbol-one"),
        ];
        let legacy = write_pack(&dir, &encode(&records));
        let indexed = dir.path().join("packs").join("indexed.pack");
        write_in_format(&legacy, File::create(&indexed).unwrap(), true).unwrap();
        check_file(&indexed).unwrap();
        assert!(is_indexed(&indexed).unwrap(), "the pack was not written v2");

        let back = dir.path().join("packs").join("legacy-again.pack");
        write_in_format(&indexed, File::create(&back).unwrap(), false).unwrap();
        check_file(&back).unwrap();
        assert!(!is_indexed(&back).unwrap(), "the pack was not written v1");

        let mut expected: Vec<(PackKind, Hash32)> = records
            .iter()
            .map(|record| (record.kind, record.hash))
            .collect();
        expected.sort_by_key(|entry| (entry.1, entry.0.tag()));
        for path in [&indexed, &back] {
            let bytes = fs::read(path).unwrap();
            let mut written: Vec<(PackKind, Hash32)> = decode(&bytes)
                .unwrap()
                .iter()
                .map(|record| (record.kind, record.hash))
                .collect();
            written.sort_by_key(|entry| (entry.1, entry.0.tag()));
            assert_eq!(
                written,
                expected,
                "{} does not hold the records",
                path.display()
            );
            assert_eq!(
                stored_name(path).unwrap(),
                record_set_name(&records),
                "{} does not earn the name of the set it holds",
                path.display()
            );
        }
    }

    /// What stands on a pack's name is one question with four answers, and every place
    /// that asks it - a transfer, a publication, a collection - asks it here: free, the
    /// records the name spells, another set, or a file nothing can be served from.
    #[test]
    fn what_stands_on_a_name_is_answered_in_one_place() {
        let dir = TempDir::new().unwrap();
        let records = vec![record(PackKind::Commit, b"commit-one")];
        let other = vec![record(PackKind::Commit, b"commit-two")];
        let name = record_set_name(&records);
        let path = dir
            .path()
            .join("packs")
            .join(format!("{}.pack", name.to_hex()));
        fs::create_dir_all(path.parent().unwrap()).unwrap();

        assert_eq!(occupant(&path, name), Occupant::Free);

        // A pack that grew by appending holds this set under the same name, whatever its
        // bytes are.
        fs::write(&path, encode_indexed(&records)).unwrap();
        assert_eq!(occupant(&path, name), Occupant::Earns);
        assert_eq!(
            occupant(&path, record_set_name(&other)),
            Occupant::AnotherSet
        );

        // A name under a file this build cannot read is one nothing can be served from,
        // and that is a different answer from "the name is free".
        fs::write(&path, b"not a pack").unwrap();
        assert_eq!(occupant(&path, name), Occupant::Unreadable);
    }

    /// Writing the record set of a pack again is reading the pack's index and copying the
    /// records it names, one at a time: the pass holds the name of the set and where each
    /// record is, and never the records. A pack whose record section has bytes the record
    /// set does not account for is therefore one a rewrite still handles - it copies the
    /// records the index names, where `decode` would refuse the file whole.
    #[test]
    fn a_pack_is_written_again_from_where_its_records_are() {
        let dir = TempDir::new().unwrap();
        let record = record(PackKind::Object, b"object-one");
        let mut bytes = Vec::new();
        bytes.extend_from_slice(PACK_MAGIC);
        bytes.push(PACK_INDEXED_VERSION);
        bytes.extend_from_slice(&1u32.to_le_bytes());
        let offset = bytes.len() as u64;
        encode_record(&mut bytes, &record);
        // Bytes between the last record and the index: the records do not tile the file.
        bytes.extend_from_slice(b"junk!");
        let index_offset = bytes.len() as u64;
        encode_index_entry(
            &mut bytes,
            IndexEntry {
                kind: record.kind,
                hash: record.hash,
                offset,
            },
        );
        bytes.extend_from_slice(INDEX_FOOTER_MAGIC);
        bytes.push(INDEX_FOOTER_VERSION);
        bytes.extend_from_slice(&index_offset.to_le_bytes());
        bytes.extend_from_slice(&1u32.to_le_bytes());
        let path = write_pack(&dir, &bytes);
        assert!(decode(&bytes).is_err(), "the file holds a record set");

        let listed = records_of(&path).unwrap().expect("the pack is not there");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].0, record.kind);
        assert_eq!(listed[0].1, record.hash);
        let written = dir.path().join("packs").join("written.pack");
        let mut target = File::create(&written).unwrap();
        let mut writer = PackWriter::new(&mut target, true, listed.len()).unwrap();
        for (kind, hash, place) in &listed {
            writer.copy(*kind, *hash, place).unwrap();
        }
        writer.finish().unwrap();
        drop(target);

        let written_bytes = fs::read(&written).unwrap();
        let decoded = decode(&written_bytes).unwrap();
        assert_eq!(decoded.len(), 1);
        assert_eq!(decoded[0].payload, record.payload);
        assert_eq!(stored_name(&written).unwrap(), record_set_name(&[record]));
    }

    /// A pack can hold packs, and what a reader asks for is the records: one stored inside
    /// another is read out into the records it holds, at the offsets they have in the file
    /// that carries it - so listing them does not read them, and copying them out needs no
    /// more than the place they are at.
    #[test]
    fn the_records_of_a_pack_inside_a_pack_are_listed_where_they_are() {
        let dir = TempDir::new().unwrap();
        let inner = vec![
            record(PackKind::Object, b"nested-object"),
            record(PackKind::Symbol, b"nested-symbol"),
        ];
        let inner_bytes = encode_indexed(&inner);
        let outer = vec![PackRecord {
            kind: PackKind::Pack,
            hash: record_set_name(&inner),
            payload: inner_bytes,
        }];
        let path = write_pack(&dir, &encode_indexed(&outer));

        let listed = records_of(&path).unwrap().expect("the pack is not there");
        assert_eq!(
            listed.len(),
            2,
            "a pack that holds a pack was listed as one record"
        );
        let written = dir.path().join("packs").join("written.pack");
        let mut target = File::create(&written).unwrap();
        let mut writer = PackWriter::new(&mut target, true, listed.len()).unwrap();
        for (kind, hash, place) in &listed {
            writer.copy(*kind, *hash, place).unwrap();
        }
        writer.finish().unwrap();
        drop(target);

        assert_eq!(stored_name(&written).unwrap(), record_set_name(&inner));
        let written_records = decode(&fs::read(&written).unwrap()).unwrap();
        for record in &inner {
            let held = written_records
                .iter()
                .find(|held| held.hash == record.hash && held.kind == record.kind)
                .unwrap_or_else(|| {
                    panic!("the record {} was not written out", record.hash.to_hex())
                });
            assert_eq!(held.payload, record.payload);
        }
    }

    /// A loose record is copied into a pack one piece at a time, and it is checked against
    /// its name first: bytes on a name that are not the record there - what a writer killed
    /// halfway leaves - are refused instead of being published under that name.
    #[test]
    fn a_loose_record_that_is_not_its_name_is_not_published_into_a_pack() {
        let dir = TempDir::new().unwrap();
        let object = record(PackKind::Object, b"the object");
        let loose = dir.path().join("loose");
        fs::create_dir_all(&loose).unwrap();
        let path = loose.join(object.hash.to_hex());
        fs::write(&path, b"another object").unwrap();

        let mut target = Vec::new();
        let mut writer = PackWriter::new(&mut target, true, 1).unwrap();
        let place = RecordPlace::Loose { path, skip: 0 };
        let error = writer
            .copy(PackKind::Object, object.hash, &place)
            .expect_err("a loose file that is not its name was published");
        assert!(
            format!("{error:#}").contains("is not the record"),
            "{error:#}"
        );
    }

    /// A loose file handed to the writer as a pack is judged by decoding it, the way
    /// [`crate::store::check_record_content`] judges a pack: bytes that are not a pack are an
    /// error the caller handles, not a panic in the process, and a pack that decodes is
    /// copied as the record it is.
    #[test]
    fn a_loose_pack_is_judged_by_decoding_it() {
        let dir = TempDir::new().unwrap();
        let not_a_pack = dir.path().join("not-a-pack.pack");
        fs::write(&not_a_pack, b"not a pack").unwrap();
        let mut target = Vec::new();
        let mut writer = PackWriter::new(&mut target, true, 1).unwrap();
        let place = RecordPlace::Loose {
            path: not_a_pack,
            skip: 0,
        };
        let error = writer
            .copy(PackKind::Pack, Hash32::ZERO, &place)
            .expect_err("bytes that are not a pack were copied as one");
        assert!(
            format!("{error:#}").contains("does not decode"),
            "{error:#}"
        );

        let inner = write_pack(
            &dir,
            &encode_indexed(&[record(PackKind::Commit, b"commit-one")]),
        );
        let bytes = fs::read(&inner).unwrap();
        let mut target = Vec::new();
        let mut writer = PackWriter::new(&mut target, true, 1).unwrap();
        let place = RecordPlace::Loose {
            path: inner,
            skip: 0,
        };
        writer
            .copy(PackKind::Pack, Hash32::ZERO, &place)
            .expect("a loose pack was not copied as the record it is");
        let written = writer.finish().unwrap();
        let decoded = decode(written).unwrap();
        assert_eq!(decoded.len(), 1);
        assert_eq!(decoded[0].kind, PackKind::Pack);
        assert_eq!(decoded[0].payload, bytes);
    }

    /// Reading the name of a pack a listing named is not an error when the pack is gone: a
    /// repack or a `gc` collected it between the listing and the read, and its records are in
    /// the pack that replaced it. A file this read could not judge is still an error, and one
    /// that was read is a name.
    #[test]
    fn the_name_of_a_pack_that_is_gone_is_no_answer_and_not_an_error() {
        let dir = TempDir::new().unwrap();
        let records = vec![record(PackKind::Commit, b"commit-one")];
        let path = write_pack(&dir, &encode_indexed(&records));
        assert_eq!(
            stored_name_if_there(&path).unwrap(),
            Some(record_set_name(&records))
        );

        // Gone between the listing that named it and this read.
        fs::remove_file(&path).unwrap();
        assert_eq!(stored_name_if_there(&path).unwrap(), None);

        // A file this read cannot judge is not "gone": nothing else holds its records.
        fs::create_dir(&path).unwrap();
        assert!(stored_name_if_there(&path).is_err());
    }

    /// A record inside a pack stored as a record is a record of this repository: the answer
    /// "this repository holds that name", the listing of a kind, and the read of its bytes all
    /// answer for it, the way `records_of` lists it.
    #[test]
    fn a_record_inside_a_stored_pack_is_held_like_the_listing_lists_it() {
        let dir = TempDir::new().unwrap();
        let inner = vec![
            record(PackKind::Object, b"nested-object"),
            record(PackKind::Symbol, b"nested-symbol"),
        ];
        let outer = vec![PackRecord {
            kind: PackKind::Pack,
            hash: record_set_name(&inner),
            payload: encode_indexed(&inner),
        }];
        write_pack(&dir, &encode_indexed(&outer));

        assert!(
            contains(dir.path(), PackKind::Object, inner[0].hash).unwrap(),
            "the repository says it does not hold a record its pack holds"
        );
        assert!(
            hashes(dir.path(), PackKind::Symbol)
                .unwrap()
                .contains(&inner[1].hash),
            "the listing of the symbols leaves out a record the pack holds"
        );
        assert_eq!(
            find(dir.path(), PackKind::Object, inner[0].hash).unwrap(),
            Some(inner[0].payload.clone())
        );
        let mut payload = Vec::new();
        assert!(
            find_into(dir.path(), PackKind::Object, inner[0].hash, &mut |piece| {
                payload.extend_from_slice(piece);
                Ok(true)
            })
            .unwrap()
        );
        assert_eq!(payload, inner[0].payload);

        // A name the outer pack does not hold is a miss, whether or not the pack has a nested
        // pack to look in: the answer is the index, not the expanded listing.
        let absent = record(PackKind::Object, b"not in this pack").hash;
        assert!(!contains(dir.path(), PackKind::Object, absent).unwrap());
    }

    /// A file that could not be read this time is not a file nothing can be served from. The
    /// difference is what stops a permission failure or a file a concurrent pass keeps
    /// changing from authorising a publication to overwrite a pack that may be the only copy
    /// of its records.
    #[test]
    fn a_pack_name_whose_file_cannot_be_read_is_unknown() {
        let dir = TempDir::new().unwrap();
        let name = record_set_name(&[record(PackKind::Commit, b"commit-one")]);
        let packs = dir.path().join("packs");
        fs::create_dir_all(&packs).unwrap();
        let path = packs.join(format!("{}.pack", name.to_hex()));

        // A directory on the name: the file was found, and reading it fails the way a file
        // this process may not read fails - nothing was learned about its records.
        fs::create_dir(&path).unwrap();
        assert_eq!(occupant(&path, name), Occupant::Unknown);

        // Bytes that were read and are not a pack this build reads: those *are* known to
        // hold no name this repository can answer for.
        fs::remove_dir(&path).unwrap();
        fs::write(&path, b"not a pack").unwrap();
        assert_eq!(occupant(&path, name), Occupant::Unreadable);
    }

    /// The reader of one record is the one place where code this crate does not own runs
    /// while a pack is held. A caller that panics there must not make the pack unreadable for
    /// the rest of the process: the lock is taken back the way `crate::listing` takes its own.
    #[test]
    fn a_panic_inside_a_reader_does_not_make_the_pack_unreadable() {
        let dir = TempDir::new().unwrap();
        let records = vec![record(PackKind::Object, b"payload of the record")];
        let path = write_pack(&dir, &encode_indexed(&records));
        let index = pack_index(&path).unwrap().expect("the pack is there");
        let entry = index.entries[0];

        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = index.read_payload_into(entry, &mut |_| -> Result<bool> {
                panic!("the reader failed")
            });
        }));
        assert!(panicked.is_err(), "the reader did not run");

        let mut payload = Vec::new();
        index
            .read_payload_into(entry, &mut |piece| {
                payload.extend_from_slice(piece);
                Ok(true)
            })
            .expect("the pack is unreadable after a reader panicked");
        assert_eq!(payload, records[0].payload);
    }

    /// What a pack is published with is the records it names - the name a reader answers with,
    /// and the name a conversion to the other format writes ([`write_in_format`] writes the
    /// record section, not the index's list of it) - so a pack's index has to name exactly the
    /// records the section holds. An index that names a part of them, or names another record
    /// at an entry's offset, or a header whose count is not how many records there are, is a
    /// pack this repository cannot answer for.
    #[test]
    fn a_pack_whose_index_does_not_name_its_records_is_refused() {
        let dir = TempDir::new().unwrap();
        let records = vec![
            record(PackKind::Symbol, b"the symbol the index names"),
            record(PackKind::Symbol, b"the symbol the index leaves out"),
        ];

        // Two records held, one of them named: what the conversion to another format would
        // carry in as a record nothing checked.
        let path = write_pack(&dir, &pack_with_index(&records, &[(0, 0)]));
        let error = check_records(&path).unwrap_err();
        assert!(
            format!("{error:#}").contains("that its index does not name"),
            "{error:#}"
        );
        // What the refusal is for: the conversion writes the record section, so the record the
        // index leaves out is one that would have been published in this repository.
        let mut converted = Vec::new();
        write_in_format(&path, &mut converted, false).unwrap();
        assert_eq!(
            decode(&converted).unwrap().len(),
            2,
            "the conversion does not write the record section"
        );

        // One entry, named after the first record and pointing at the second.
        let path = write_pack(&dir, &pack_with_index(&records, &[(0, 1)]));
        let error = check_records(&path).unwrap_err();
        assert!(
            format!("{error:#}").contains("is not the record its index names"),
            "{error:#}"
        );

        // Both records named, and the header promising one more.
        let mut bytes = pack_with_index(&records, &[(0, 0), (1, 1)]);
        bytes[5..9].copy_from_slice(&3u32.to_le_bytes());
        let path = write_pack(&dir, &bytes);
        let error = check_records(&path).unwrap_err();
        assert!(
            format!("{error:#}").contains("the pack header says 3 records"),
            "{error:#}"
        );

        // The pack a writer of this build makes is what the check is for: it names every
        // record it holds.
        let path = write_pack(&dir, &encode_indexed(&records));
        check_records(&path).unwrap();
    }

    /// A pack can hold a pack, and the records inside it are records of the repository
    /// ([`records_of`] lists them in its place), so one level down is checked. What is nested
    /// deeper is refused rather than descended: how deep the walk goes would otherwise be a
    /// number the other end picks, and the call stack with it.
    #[test]
    fn a_pack_holding_a_pack_inside_a_pack_is_refused() {
        let dir = TempDir::new().unwrap();
        // One level down is the level a repository reads, and a pack of two records inside a
        // pack is checked record by record.
        let inner_records = vec![
            record(PackKind::Symbol, b"a symbol inside a pack"),
            record(PackKind::Commit, b"a commit inside a pack"),
        ];
        let inner = encode_indexed(&inner_records);
        let one_level = PackRecord {
            kind: PackKind::Pack,
            hash: record_set_name(&inner_records),
            payload: inner,
        };
        let path = write_pack(&dir, &encode_indexed(std::slice::from_ref(&one_level)));
        check_records(&path).unwrap();

        // The same, sixty-four times: what the other end wrote decides how many layers there
        // are, and a pack of 46 bytes holds another one. Each layer is named by the set it
        // holds, so what refuses this is the depth and not the name.
        let mut records = inner_records.clone();
        let mut bytes = encode_indexed(&records);
        for _ in 0..64 {
            let wrapped = PackRecord {
                kind: PackKind::Pack,
                hash: record_set_name(&records),
                payload: bytes,
            };
            records = vec![wrapped];
            bytes = encode_indexed(&records);
        }
        let path = write_pack(&dir, &bytes);
        let error = check_records(&path).unwrap_err();
        assert!(
            format!("{error:#}").contains("a pack inside a pack"),
            "{error:#}"
        );
    }

    /// A container record's name is the record set it holds, not a hash of its bytes. Every
    /// answer out of the index - `contains`, `serves_the_record`, `hashes` - stands on that
    /// name, so a pack arriving named by something else would be published as a set no
    /// record set earned, and be answered as a set two ends disagree about.
    #[test]
    fn a_pack_record_named_by_something_else_than_the_set_it_holds_is_refused() {
        let dir = TempDir::new().unwrap();
        let inner_records = vec![record(PackKind::Symbol, b"a symbol inside a pack")];
        let inner = encode_indexed(&inner_records);

        // The shape the check used to accept: the name is a hash of the bytes.
        let misnamed = PackRecord {
            kind: PackKind::Pack,
            hash: Hash32::sha256(&inner),
            payload: inner.clone(),
        };
        let path = write_pack(&dir, &encode_indexed(std::slice::from_ref(&misnamed)));
        let error = check_records(&path).unwrap_err();
        assert!(
            format!("{error:#}").contains("the record set it holds is"),
            "{error:#}"
        );

        // The same bytes, named by the set they hold, pass.
        let named = PackRecord {
            kind: PackKind::Pack,
            hash: record_set_name(&inner_records),
            payload: inner,
        };
        let path = write_pack(&dir, &encode_indexed(std::slice::from_ref(&named)));
        check_records(&path).unwrap();
    }

    /// A pack another process replaced is the one a lookup sees. This is the writer the
    /// record set's version does not speak for - a binary that does not record a change -
    /// and what catches it is the directory: a publication writes the pack it built into a
    /// temporary file and renames it onto the name, which is a change of the directory the
    /// set is confirmed by, and the pack file itself is never written under the name it
    /// already has.
    #[test]
    fn cache_reloads_when_a_pack_is_replaced_by_another_process() {
        let dir = TempDir::new().unwrap();
        let first = record(PackKind::Commit, b"commit-one");
        let second = record(PackKind::Commit, b"commit-two");
        let path = write_pack(&dir, &encode_indexed(std::slice::from_ref(&first)));
        assert_eq!(
            find(dir.path(), PackKind::Commit, first.hash).unwrap(),
            Some(first.payload.clone())
        );

        // Another process publishes the set that holds both, under the pack's own name.
        let next = dir.path().join("packs").join("next.pack");
        fs::write(&next, encode_indexed(&[first, second.clone()])).unwrap();
        fs::rename(&next, &path).unwrap();
        assert_eq!(
            find(dir.path(), PackKind::Commit, second.hash).unwrap(),
            Some(second.payload)
        );
    }

    /// A change recorded on the record set is what a set is confirmed by, so a lookup reads
    /// the packs again even when the packs directory has not changed: every writer of this
    /// build records its change before the pack it writes lands, and a set kept across that
    /// change would serve a repository state the writer has already left behind.
    #[test]
    fn a_change_recorded_on_the_record_set_is_seen_even_when_the_directory_is_not() {
        let dir = TempDir::new().unwrap();
        let written = record(PackKind::Object, b"object-one");
        write_pack(&dir, &encode_indexed(std::slice::from_ref(&written)));
        let packs = dir.path().join("packs");

        let before = pack_set_reads(&packs);
        assert!(contains(dir.path(), written.kind, written.hash).unwrap());
        assert_eq!(
            pack_set_reads(&packs) - before,
            1,
            "a lookup read the pack directory more than once"
        );

        crate::records::changed(dir.path()).unwrap();
        assert!(contains(dir.path(), written.kind, written.hash).unwrap());
        assert_eq!(
            pack_set_reads(&packs) - before,
            2,
            "a change recorded on the record set did not re-read the packs"
        );
    }

    /// A set read while an operation is changing the record set is served - it names what
    /// was there when it was read - but it is not kept, because the change the operation
    /// records names the record set it is producing and not the one this set was read from.
    /// Once the operation ends, the set of the version it left is kept like any other.
    #[test]
    fn a_set_read_while_the_record_set_is_moving_is_served_but_not_kept() {
        let dir = TempDir::new().unwrap();
        let written = record(PackKind::Object, b"object-one");
        write_pack(&dir, &encode_indexed(std::slice::from_ref(&written)));
        let packs = dir.path().join("packs");

        let operation = crate::records::Operation::new(dir.path());
        operation.open();
        operation.writing(|| Ok(())).unwrap();
        let before = pack_set_reads(&packs);
        for _ in 0..2 {
            assert!(contains(dir.path(), written.kind, written.hash).unwrap());
        }
        assert_eq!(
            pack_set_reads(&packs) - before,
            2,
            "a set read while an operation runs was kept"
        );

        operation.close();
        let before = pack_set_reads(&packs);
        for _ in 0..2 {
            assert!(contains(dir.path(), written.kind, written.hash).unwrap());
        }
        assert_eq!(
            pack_set_reads(&packs) - before,
            1,
            "the set of a record set standing still was not kept"
        );
    }

    /// A count a killed operation left behind is not the answer to "is an operation changing
    /// this record set": the leases are, which is what
    /// [`crate::records::Version::settled`] probes and clears. Read as a live operation, it
    /// would keep the packs of a repository that only ever reads records from being kept at
    /// all - the enumeration of the directory this cache is for, on every record the server
    /// answers - and nothing but a later write of that repository would ever clear it.
    #[test]
    fn a_count_a_killed_operation_left_does_not_keep_the_set_from_being_kept() {
        let dir = TempDir::new().unwrap();
        let written = record(PackKind::Object, b"object-one");
        write_pack(&dir, &encode_indexed(std::slice::from_ref(&written)));
        let packs = dir.path().join("packs");
        crate::records::a_killed_operation_left_its_count(dir.path());

        let before = pack_set_reads(&packs);
        for _ in 0..3 {
            assert!(contains(dir.path(), written.kind, written.hash).unwrap());
        }
        assert_eq!(
            pack_set_reads(&packs) - before,
            1,
            "a count a killed operation left behind kept the set from being kept"
        );
        assert!(
            !crate::records::version(dir.path()).moving(),
            "the count a killed operation left behind was not cleared"
        );
    }

    /// A lookup of one record does not begin with reading the pack directory: a transfer
    /// asks once per name it lists, so the directory is read once for the state it is in,
    /// and what one lookup costs is the directory's stamp and a search in each pack.
    #[test]
    fn a_lookup_reads_the_pack_directory_once() {
        let dir = TempDir::new().unwrap();
        let packs = dir.path().join("packs");
        fs::create_dir_all(&packs).unwrap();
        let records = (0..4)
            .map(|index| record(PackKind::Object, format!("object-{index}").as_bytes()))
            .collect::<Vec<_>>();
        for (index, record) in records.iter().enumerate() {
            let path = packs.join(format!("{index}.pack"));
            fs::write(&path, encode_indexed(std::slice::from_ref(record))).unwrap();
        }
        let missing = Hash32::sha256(b"missing");

        let before = pack_set_reads(&packs);
        for record in &records {
            assert!(contains(dir.path(), record.kind, record.hash).unwrap());
            assert!(
                find(dir.path(), record.kind, record.hash)
                    .unwrap()
                    .is_some()
            );
        }
        assert!(!contains(dir.path(), PackKind::Object, missing).unwrap());
        assert_eq!(hashes(dir.path(), PackKind::Object).unwrap().len(), 4);
        assert_eq!(
            pack_set_reads(&packs) - before,
            1,
            "the pack directory was read once per lookup instead of once for its state"
        );
    }

    /// Naming a pack answers a question about a file that is about to stop being
    /// that path's file - the temporary file a repack publishes, the pack a
    /// transfer staged - and the answer is wanted once. Caching it would leave an
    /// entry, and the file it holds open, keyed by a path nothing asks for again,
    /// and a repack runs after every push.
    #[test]
    fn naming_a_pack_does_not_put_its_path_in_the_cache() {
        let dir = TempDir::new().unwrap();
        let first = record(PackKind::Commit, b"commit-one");
        let path = write_pack(&dir, &encode_indexed(std::slice::from_ref(&first)));
        assert_eq!(
            stored_name(&path).unwrap(),
            record_set_name(std::slice::from_ref(&first))
        );
        let cached = cached_paths();
        assert!(
            !cached.contains(&path),
            "naming a pack cached the path it was read from: {cached:?}"
        );
    }

    /// A path a pack is no longer stored under can never be asked for again, so the
    /// entry it left - and the file that entry holds open - is dropped the next time
    /// the cache takes an index in.
    #[test]
    fn an_entry_for_a_pack_that_is_gone_does_not_stay_in_the_cache() {
        let dir = TempDir::new().unwrap();
        let first = record(PackKind::Commit, b"commit-one");
        let second = record(PackKind::Commit, b"commit-two");
        let packs = dir.path().join("packs");
        fs::create_dir_all(&packs).unwrap();
        let gone = packs.join("gone.pack");
        fs::write(&gone, encode_indexed(std::slice::from_ref(&first))).unwrap();
        find(dir.path(), PackKind::Commit, first.hash).unwrap();
        assert!(cached_paths().contains(&gone), "the pack was never cached");
        fs::remove_file(&gone).unwrap();

        let other = packs.join("other.pack");
        fs::write(&other, encode_indexed(std::slice::from_ref(&second))).unwrap();
        find(dir.path(), PackKind::Commit, second.hash).unwrap();

        let cached = cached_paths();
        assert!(
            !cached.contains(&gone),
            "a pack that is not on disk is still in the cache: {cached:?}"
        );
    }

    /// A set holds a file per pack, so the room this process keeps for them is counted in
    /// files and not in directories: past it, the set read longest ago is given up, and the
    /// files it held are closed with it. A server is root for every repository it stores and
    /// reads each of them more than once, so without this the descriptors it uses would be
    /// the number of repositories an operator put under the root - and `EMFILE` is not one
    /// repository getting slower, it is every lookup of every repository failing.
    #[test]
    fn the_sets_a_process_keeps_are_given_up_by_the_files_they_hold() {
        let mut cache: HashMap<PathBuf, PackSet> = HashMap::new();
        let per_set = crate::repo::MAX_PACKS;
        let mut watched = Vec::new();
        for _ in 0..=MAX_OPEN_PACK_FILES / per_set {
            let dir = TempDir::new().unwrap();
            let packs_dir = dir.path().join("packs");
            fs::create_dir_all(&packs_dir).unwrap();
            let mut packs = Vec::new();
            let mut held = Vec::new();
            for index in 0..per_set {
                let path = packs_dir.join(format!("{index}.pack"));
                fs::write(&path, b"").unwrap();
                let pack = Arc::new(PackIndex {
                    entries: Vec::new(),
                    file: Mutex::new(File::open(&path).unwrap()),
                });
                held.push(Arc::downgrade(&pack));
                packs.push(pack);
            }
            assert!(
                room_for_set(&mut cache, packs.len()),
                "the room refused a set of {per_set} packs"
            );
            cache.insert(
                packs_dir.clone(),
                PackSet {
                    stamp: pack_stamp(&packs_dir).unwrap().unwrap(),
                    version: crate::records::version(dir.path()),
                    packs: Arc::new(packs),
                    read_at: SET_READS.fetch_add(1, Ordering::Relaxed),
                },
            );
            watched.push((dir, packs_dir, held));
        }
        assert!(
            held_pack_files(&cache) <= MAX_OPEN_PACK_FILES,
            "the sets hold {} pack files, more than the {} the room allows",
            held_pack_files(&cache),
            MAX_OPEN_PACK_FILES
        );
        // The set read first is the one given up, and its files went with it: what holds a
        // file open is the index a set holds, so an index nobody holds any more is a file
        // this process has given back.
        let (dir, packs, held) = &watched[0];
        assert!(
            packs.is_dir(),
            "the set given up was not the one oldest read"
        );
        assert!(
            dir.path().is_dir(),
            "the set given up was removed from the disk instead of from the cache"
        );
        assert!(
            held.iter().all(|pack| pack.upgrade().is_none()),
            "the files of the set that was given up are still held open"
        );
        // The set read last is kept: what a process gives up is the repository it is not
        // being asked about.
        let (_, packs, held) = watched.last().unwrap();
        assert!(
            cache.contains_key(packs),
            "the set of the last read is not kept"
        );
        assert!(
            held.iter().all(|pack| pack.upgrade().is_some()),
            "the set of the last read let go of its files"
        );
    }

    /// A repack publishes the packs it built and removes the ones it collected, so
    /// a reader can walk into a pack path that no longer names a file. "The records
    /// are not in that file" is an answer that sends the reader on to whichever pack
    /// replaced it - not a failed read, which is what every request over a listing
    /// or a packed record would otherwise answer with a `500` while a push repacks.
    #[test]
    fn a_pack_that_is_gone_is_an_answer_and_not_a_failed_read() {
        let dir = TempDir::new().unwrap();
        let packs = dir.path().join("packs");
        fs::create_dir_all(&packs).unwrap();
        let kept = record(PackKind::Object, b"object-one");
        let path = packs.join("one.pack");
        fs::write(&path, encode_indexed(std::slice::from_ref(&kept))).unwrap();

        // A serving read, which is what a listing does before a repack runs.
        assert!(contains(dir.path(), PackKind::Object, kept.hash).unwrap());
        assert_eq!(
            hashes(dir.path(), PackKind::Object).unwrap(),
            vec![kept.hash]
        );

        fs::remove_file(&path).unwrap();

        assert!(
            !contains(dir.path(), PackKind::Object, kept.hash).unwrap(),
            "a pack that is gone answered that it holds the record"
        );
        assert_eq!(hashes(dir.path(), PackKind::Object).unwrap(), Vec::new());
        assert_eq!(find(dir.path(), PackKind::Object, kept.hash).unwrap(), None);
        let error = stored_name(&path).expect_err("a path that names no pack");
        assert!(
            format!("{error:#}").contains("no longer there"),
            "the answer does not say what happened: {error:#}"
        );
    }

    #[test]
    fn indexed_pack_round_trips_and_finds_every_record() {
        let records = vec![
            record(PackKind::Object, b"object-one"),
            record(PackKind::Symbol, b"symbol-one"),
            record(PackKind::Commit, b"commit-one"),
        ];
        let bytes = encode_indexed(&records);
        let decoded = decode(&bytes).unwrap();
        assert_eq!(decoded.len(), records.len());
        for (decoded, expected) in decoded.iter().zip(&records) {
            assert_eq!(decoded.kind, expected.kind);
            assert_eq!(decoded.hash, expected.hash);
            assert_eq!(decoded.payload, expected.payload);
        }

        let dir = TempDir::new().unwrap();
        let path = write_pack(&dir, &bytes);
        assert!(is_indexed(&path).unwrap());
        for expected in &records {
            let payload = find(dir.path(), expected.kind, expected.hash)
                .unwrap()
                .expect("packed record");
            assert_eq!(payload, expected.payload);
        }
    }

    /// A caller that has decided a record is not one it will carry - it is larger than one answer
    /// may be, or the process has no room for it - answers `false` to a piece, and the read stops
    /// there: what it costs is the piece it looked at, not the record.
    #[test]
    fn a_read_stops_at_the_piece_a_caller_does_not_want() {
        let dir = TempDir::new().unwrap();
        let record = record(PackKind::Object, &vec![b'x'; 3 * PAYLOAD_PIECE]);
        let path = write_pack(&dir, &encode_indexed(std::slice::from_ref(&record)));

        let mut pieces = 0;
        let mut read = 0;
        let found = find_into(dir.path(), PackKind::Object, record.hash, &mut |piece| {
            pieces += 1;
            read += piece.len();
            Ok(false)
        })
        .unwrap();

        assert!(found, "the record a pack holds was answered as not here");
        assert_eq!(
            pieces, 1,
            "the read went on past the piece that was refused"
        );
        assert_eq!(read, PAYLOAD_PIECE, "a piece was not what was refused");
        assert!(
            path.is_file(),
            "the pack was read from a file that is not there"
        );
    }

    #[test]
    fn contains_finds_packed_records_without_reading_payloads() {
        let record = record(PackKind::Object, b"packed");
        let missing = Hash32::sha256(b"missing");
        let dir = TempDir::new().unwrap();
        write_pack(&dir, &encode_indexed(std::slice::from_ref(&record)));
        assert!(contains(dir.path(), PackKind::Object, record.hash).unwrap());
        assert!(!contains(dir.path(), PackKind::Object, missing).unwrap());
        assert!(!contains(dir.path(), PackKind::Symbol, record.hash).unwrap());
    }

    #[test]
    fn legacy_pack_without_an_index_is_still_readable() {
        let records = vec![record(PackKind::Object, b"legacy")];
        let bytes = encode(&records);
        let dir = TempDir::new().unwrap();
        let path = write_pack(&dir, &bytes);
        assert!(!is_indexed(&path).unwrap());
        assert_eq!(decode(&bytes).unwrap()[0].payload, b"legacy");
        let payload = find(dir.path(), PackKind::Object, records[0].hash)
            .unwrap()
            .expect("legacy record");
        assert_eq!(payload, b"legacy");
    }

    #[test]
    fn binary_search_handles_many_entries() {
        let records = (0..200)
            .map(|index| record(PackKind::Object, format!("value-{index}").as_bytes()))
            .collect::<Vec<_>>();
        let dir = TempDir::new().unwrap();
        write_pack(&dir, &encode_indexed(&records));
        for expected in &records {
            assert_eq!(
                find(dir.path(), expected.kind, expected.hash)
                    .unwrap()
                    .unwrap(),
                expected.payload
            );
        }
    }
}
