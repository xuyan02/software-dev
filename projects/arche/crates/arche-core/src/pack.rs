use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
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
    bytes.extend_from_slice(&(record.payload.len() as u32).to_le_bytes());
    bytes.extend_from_slice(&record.payload);
}

/// Legacy pack without a tail index. Used by the push transport.
pub fn encode(records: &[PackRecord]) -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(PACK_MAGIC);
    bytes.push(PACK_VERSION);
    bytes.extend_from_slice(&(records.len() as u32).to_le_bytes());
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

#[derive(Debug, Clone)]
pub struct RefCommand {
    pub branch: String,
    pub expected: CommitHash,
    pub new: CommitHash,
    pub force: bool,
}

#[derive(Debug, Clone)]
pub struct PushBundle {
    pub records: Vec<PackRecord>,
    pub refs: Vec<RefCommand>,
}

pub fn encode_bundle(bundle: &PushBundle) -> Vec<u8> {
    let pack = encode(&bundle.records);
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"PSH2");
    bytes.push(1);
    bytes.extend_from_slice(&(pack.len() as u32).to_le_bytes());
    bytes.extend_from_slice(&pack);
    bytes.extend_from_slice(&(bundle.refs.len() as u32).to_le_bytes());
    for command in &bundle.refs {
        bytes.extend_from_slice(&(command.branch.len() as u32).to_le_bytes());
        bytes.extend_from_slice(command.branch.as_bytes());
        bytes.extend_from_slice(command.expected.0.as_bytes());
        bytes.extend_from_slice(command.new.0.as_bytes());
        bytes.push(u8::from(command.force));
    }
    bytes
}

pub fn decode_bundle(bytes: &[u8]) -> Result<PushBundle> {
    if bytes.len() < 9 || &bytes[..4] != b"PSH2" {
        bail!("invalid push bundle");
    }
    if bytes[4] != 1 {
        bail!("unsupported push bundle version {}", bytes[4]);
    }
    let pack_len = u32::from_le_bytes(bytes[5..9].try_into().expect("four bytes")) as usize;
    let pack_end = 9usize
        .checked_add(pack_len)
        .context("push bundle size overflow")?;
    let records = decode(bytes.get(9..pack_end).context("push bundle is truncated")?)?;
    let mut position = pack_end;
    let refs_len = read_u32(bytes, &mut position)? as usize;
    // A ref command carries a length prefix, two hashes and the force flag, so a
    // count the remaining bytes cannot hold is rejected before it becomes a
    // capacity; the bundle arrives from a client.
    if refs_len > bytes.len().saturating_sub(position) / 69 {
        bail!(
            "push bundle ref count {refs_len} exceeds the {} bytes that are left",
            bytes.len().saturating_sub(position)
        );
    }
    let mut refs = Vec::with_capacity(refs_len);
    for _ in 0..refs_len {
        let len = read_u32(bytes, &mut position)? as usize;
        let branch = String::from_utf8(
            bytes
                .get(position..position + len)
                .context("push bundle is truncated")?
                .to_vec(),
        )?;
        position += len;
        // A bundle names the branches the receiving side moves to
        // `refs/heads/{branch}`, and it comes from a client: a name holding `..`
        // would be joined as a path out of the refs tree, so it is refused here,
        // where the bundle stops being bytes.
        crate::protocol::validate_branch_name(&branch)
            .with_context(|| format!("push bundle names an invalid branch {branch}"))?;
        let expected = read_hash(bytes, &mut position)?;
        let new = read_hash(bytes, &mut position)?;
        let force = *bytes.get(position).context("push bundle is truncated")? != 0;
        position += 1;
        refs.push(RefCommand {
            branch,
            expected: CommitHash(expected),
            new: CommitHash(new),
            force,
        });
    }
    if position != bytes.len() {
        bail!("push bundle has trailing bytes");
    }
    Ok(PushBundle { records, refs })
}

fn read_u32(bytes: &[u8], position: &mut usize) -> Result<u32> {
    let value = bytes
        .get(*position..*position + 4)
        .context("push bundle is truncated")?;
    *position += 4;
    Ok(u32::from_le_bytes(value.try_into().expect("four bytes")))
}

fn read_hash(bytes: &[u8], position: &mut usize) -> Result<Hash32> {
    let value = bytes
        .get(*position..*position + 32)
        .context("push bundle is truncated")?;
    *position += 32;
    Ok(Hash32::from_bytes(value.try_into().expect("32 bytes")))
}

struct PackIndex {
    /// Sorted by `(hash, kind)`.
    entries: Vec<IndexEntry>,
    file: Mutex<File>,
}

impl PackIndex {
    fn find(&self, kind: PackKind, hash: Hash32) -> Option<IndexEntry> {
        let target = (hash, kind.tag());
        self.entries
            .binary_search_by_key(&target, |entry| entry.key())
            .ok()
            .map(|index| self.entries[index])
    }

    fn read_payload(&self, entry: IndexEntry) -> Result<Vec<u8>> {
        let mut file = self.file.lock().expect("pack index lock poisoned");
        file.seek(SeekFrom::Start(entry.offset))?;
        let mut header = [0u8; 37];
        file.read_exact(&mut header)?;
        let kind = PackKind::from_tag(header[0])?;
        let hash = Hash32::from_bytes(header[1..33].try_into().expect("32 bytes"));
        let size = u32::from_le_bytes(header[33..37].try_into().expect("four bytes")) as usize;
        if kind != entry.kind || hash != entry.hash {
            bail!("pack index points at a different record");
        }
        let mut payload = vec![0u8; size];
        file.read_exact(&mut payload)?;
        Ok(payload)
    }
}

/// Identity of the pack file contents at the time an index was read.
///
/// A pack file is replaced as a whole - a repack publishes a pack and removes the
/// one it collects - so an index belongs to one version of one file. Comparing the
/// stamp is what makes the cache notice a replaced file instead of serving an index
/// of the file it replaced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PackStamp {
    len: u64,
    modified: Option<SystemTime>,
}

/// The identity of the file at `path`, or `None` when there is no such file.
///
/// A pack's path stops naming a file on purpose: a repack publishes the packs it
/// built and removes the ones it collected, and a transfer publishes one by
/// renaming it onto its name. Asking about a pack is therefore a question that can
/// be answered with "that file is not here", which is a different thing from a
/// failed read: what is gone is in whichever pack replaced it, and the reader goes
/// on to that one.
fn pack_stamp(path: &Path) -> Result<Option<PackStamp>> {
    match fs::metadata(path) {
        Ok(metadata) => Ok(Some(PackStamp {
            len: metadata.len(),
            modified: metadata.modified().ok(),
        })),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("read {}", path.display())),
    }
}

static PACK_CACHE: OnceLock<Mutex<HashMap<PathBuf, (PackStamp, Arc<PackIndex>)>>> = OnceLock::new();

/// Scan a legacy pack once, recording record offsets but not payloads.
fn scan_legacy_index(file: &mut File, count: usize) -> Result<Vec<IndexEntry>> {
    let len = file.metadata()?.len();
    // A record occupies at least its 37-byte header, so a count the file cannot
    // hold fails here instead of reserving memory for entries that cannot exist.
    if count as u64 > len.saturating_sub(9) / 37 {
        bail!(
            "pack record count {count} exceeds the {} record bytes",
            len.saturating_sub(9)
        );
    }
    let mut entries = Vec::with_capacity(count);
    let mut offset = 9u64;
    for _ in 0..count {
        file.seek(SeekFrom::Start(offset))?;
        let mut header = [0u8; 37];
        file.read_exact(&mut header)?;
        let kind = PackKind::from_tag(header[0])?;
        let hash = Hash32::from_bytes(header[1..33].try_into().expect("32 bytes"));
        let size = u32::from_le_bytes(header[33..37].try_into().expect("four bytes")) as usize;
        entries.push(IndexEntry { kind, hash, offset });
        offset = offset
            .checked_add(37 + size as u64)
            .context("pack record offset overflow")?;
    }
    if offset != file.metadata()?.len() {
        bail!("pack has trailing bytes");
    }
    entries.sort_by_key(|entry| entry.key());
    Ok(entries)
}

/// Read the sorted tail index without touching record payloads.
fn read_indexed_index(file: &mut File, record_count: usize) -> Result<Vec<IndexEntry>> {
    let len = file.metadata()?.len();
    if len < (9 + INDEX_FOOTER_SIZE) as u64 {
        bail!("indexed pack is too short");
    }
    file.seek(SeekFrom::Start(len - INDEX_FOOTER_SIZE as u64))?;
    let mut footer = [0u8; INDEX_FOOTER_SIZE];
    file.read_exact(&mut footer)?;
    if &footer[..4] != INDEX_FOOTER_MAGIC {
        bail!("invalid pack index footer");
    }
    if footer[4] != INDEX_FOOTER_VERSION {
        bail!("unsupported pack index version {}", footer[4]);
    }
    let index_offset = u64::from_le_bytes(footer[5..13].try_into().expect("eight bytes"));
    let count = u32::from_le_bytes(footer[13..17].try_into().expect("four bytes")) as usize;
    let index_len = count
        .checked_mul(INDEX_ENTRY_SIZE)
        .context("pack index size overflow")?;
    if index_offset < 9
        || index_offset
            .checked_add(index_len as u64)
            .and_then(|end| end.checked_add(INDEX_FOOTER_SIZE as u64))
            != Some(len)
    {
        bail!("pack index bounds are inconsistent");
    }
    if count > record_count {
        bail!("pack index has more entries than records");
    }
    file.seek(SeekFrom::Start(index_offset))?;
    let mut bytes = vec![0u8; index_len];
    file.read_exact(&mut bytes)?;
    let mut entries = Vec::with_capacity(count);
    for entry in bytes.chunks_exact(INDEX_ENTRY_SIZE) {
        let entry = decode_index_entry(entry)?;
        if entry.offset < 9 || entry.offset >= index_offset {
            bail!("pack index entry offset is outside the record section");
        }
        entries.push(entry);
    }
    if entries.windows(2).any(|pair| pair[0].key() > pair[1].key()) {
        bail!("pack index is not sorted");
    }
    Ok(entries)
}

fn load_pack_index(path: &Path) -> Result<PackIndex> {
    let mut file = File::open(path)?;
    let mut header = [0u8; 9];
    file.read_exact(&mut header)?;
    if &header[..4] != PACK_MAGIC {
        bail!("invalid pack magic");
    }
    let count = u32::from_le_bytes(header[5..9].try_into().expect("four bytes")) as usize;
    let entries = match header[4] {
        PACK_VERSION => scan_legacy_index(&mut file, count)?,
        PACK_INDEXED_VERSION => read_indexed_index(&mut file, count)?,
        other => bail!("unsupported pack version {other}"),
    };
    Ok(PackIndex {
        entries,
        file: Mutex::new(file),
    })
}

/// Read the index of `path`, retrying while the file keeps changing under it.
///
/// A pack is read while another process may be replacing it: a repack collects the
/// packs it built and removes them, and a transfer publishes a pack by renaming one
/// onto its name. An index read from a file that changed while it was read is not
/// an answer about either version, so it is read again - within a bound, because a
/// writer that never settles is not a reader's problem to wait out.
///
/// `None` is the answer for a path that stopped naming a file, whether it was
/// already gone when the read began or removed before the read could be confirmed:
/// the records it held are in whichever pack replaced it, so "not in this file" is
/// what the reader is told - a concurrent repack is not a failed read.
fn load_stable_index(path: &Path) -> Result<Option<(PackStamp, PackIndex)>> {
    for _ in 0..4 {
        let Some(stamp) = pack_stamp(path)? else {
            return Ok(None);
        };
        let index = match load_pack_index(path) {
            Ok(index) => index,
            Err(error) => {
                // The writer may have been replacing the index while we read
                // it, or removed the file altogether. Retry only if the file
                // changed; otherwise report it.
                let Some(after) = pack_stamp(path)? else {
                    return Ok(None);
                };
                if after != stamp {
                    continue;
                }
                return Err(error);
            }
        };
        // The read succeeded, but it is only an answer about the file it read: a
        // file that is gone by now has been replaced, and the index of the one it
        // replaced is not something a caller may act on.
        let Some(after) = pack_stamp(path)? else {
            return Ok(None);
        };
        if after != stamp {
            continue;
        }
        return Ok(Some((after, index)));
    }
    bail!("pack kept changing while being read: {}", path.display())
}

/// The index of the pack at `path`, or `None` when that path names no file.
fn pack_index(path: &Path) -> Result<Option<Arc<PackIndex>>> {
    let cache = PACK_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let Some(stamp) = pack_stamp(path)? else {
        return Ok(None);
    };
    {
        let cache = cache.lock().expect("pack cache poisoned");
        if let Some((cached, index)) = cache.get(path)
            && *cached == stamp
        {
            return Ok(Some(Arc::clone(index)));
        }
    }
    let Some((stamp, index)) = load_stable_index(path)? else {
        return Ok(None);
    };
    let index = Arc::new(index);
    let mut cache = cache.lock().expect("pack cache poisoned");
    // An entry is a path, the index read from it and the file that index reads
    // through. Paths move: a repack publishes a pack under the name its records
    // earn, a collection pass replaces the packs it rewrote, and both remove what
    // nothing points at - and a path that is gone is never asked for again.
    // An entry whose file is gone can therefore never be used, while it still holds
    // an open file, so it is dropped here: what the cache keeps is one entry per
    // pack that is there. Callers that move a pack also drop its entry themselves
    // ([`invalidate_pack`]); this is what keeps the ones they cannot cover - a file
    // removed by another process, a path this build renamed itself - from adding
    // up.
    cache.retain(|cached, _| cached.is_file());
    cache.insert(path.to_path_buf(), (stamp, Arc::clone(&index)));
    drop(cache);
    Ok(Some(index))
}

/// Drop the cache entry of `path`, with the open file it holds.
///
/// A pack's path changes when it is published under the name its records earn and a
/// repack replaces the packs it collected. The entry goes where the path stops
/// being the file the index was read from.
pub(crate) fn invalidate_pack(path: &Path) {
    if let Some(cache) = PACK_CACHE.get() {
        cache.lock().expect("pack cache poisoned").remove(path);
    }
}

/// The paths the pack cache holds an index for.
#[cfg(test)]
pub(crate) fn cached_paths() -> Vec<PathBuf> {
    let Some(cache) = PACK_CACHE.get() else {
        return Vec::new();
    };
    cache
        .lock()
        .expect("pack cache poisoned")
        .keys()
        .cloned()
        .collect()
}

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

/// The hashes of every record of `kind` the packs of `dir` hold.
///
/// Records move into packs: a repack collects the loose files and removes them,
/// so a caller that lists what a repository can serve - or asks whether a record
/// is there - cannot stop at the loose files next to the packs.
pub fn hashes(dir: &Path, kind: PackKind) -> Result<Vec<Hash32>> {
    let packs = dir.join("packs");
    if !packs.is_dir() {
        return Ok(Vec::new());
    }
    let mut hashes = Vec::new();
    for entry in fs::read_dir(&packs)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let Some(index) = pack_index(&entry.path())? else {
            // A repack collected this pack between the listing and this read: its
            // records are in the pack that replaced it, which is the next entry.
            continue;
        };
        for record in &index.entries {
            if record.kind == kind {
                hashes.push(record.hash);
            }
        }
    }
    Ok(hashes)
}

pub fn contains(dir: &Path, kind: PackKind, hash: Hash32) -> Result<bool> {
    let packs = dir.join("packs");
    if !packs.is_dir() {
        return Ok(false);
    }
    for entry in fs::read_dir(packs)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let Some(index) = pack_index(&entry.path())? else {
            // Gone between the listing and the read: the records it held are in
            // the pack that replaced it, so this one answers nothing.
            continue;
        };
        if index.find(kind, hash).is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn find(dir: &Path, kind: PackKind, hash: Hash32) -> Result<Option<Vec<u8>>> {
    let packs = dir.join("packs");
    if !packs.is_dir() {
        return Ok(None);
    }
    for entry in fs::read_dir(packs)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let Some(index) = pack_index(&entry.path())? else {
            // Gone between the listing and the read: skip it and look in the pack
            // that replaced it. A name no pack holds any more is `None`, which the
            // caller answers as "not here" instead of failing the request.
            continue;
        };
        if let Some(record) = index.find(kind, hash) {
            return Ok(Some(index.read_payload(record)?));
        }
    }
    Ok(None)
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

    #[test]
    fn cache_reloads_when_pack_is_rewritten_by_another_process() {
        let dir = TempDir::new().unwrap();
        let first = record(PackKind::Commit, b"commit-one");
        let second = record(PackKind::Commit, b"commit-two");
        let path = write_pack(&dir, &encode_indexed(&[first.clone()]));
        assert_eq!(
            find(dir.path(), PackKind::Commit, first.hash).unwrap(),
            Some(first.payload.clone())
        );

        // Simulate the server rewriting the tail index in place. This does not
        // call invalidate_pack, so the cache must notice the file stamp change.
        fs::write(&path, encode_indexed(&[first, second.clone()])).unwrap();
        assert_eq!(
            find(dir.path(), PackKind::Commit, second.hash).unwrap(),
            Some(second.payload)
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

    #[test]
    fn contains_finds_packed_records_without_reading_payloads() {
        let record = record(PackKind::Object, b"packed");
        let missing = Hash32::sha256(b"missing");
        let dir = TempDir::new().unwrap();
        write_pack(&dir, &encode_indexed(&[record.clone()]));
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

#[cfg(test)]
mod bundle_tests {
    use super::*;

    fn bundle_naming(branch: &str) -> Vec<u8> {
        encode_bundle(&PushBundle {
            records: Vec::new(),
            refs: vec![RefCommand {
                branch: branch.to_owned(),
                expected: CommitHash::ZERO,
                new: CommitHash(Hash32::sha256(b"tip")),
                force: false,
            }],
        })
    }

    #[test]
    fn a_bundle_round_trips_its_ref_commands() {
        let decoded = decode_bundle(&bundle_naming("feature/x")).unwrap();
        assert_eq!(decoded.refs.len(), 1);
        assert_eq!(decoded.refs[0].branch, "feature/x");
    }

    /// A bundle's branch names become `refs/heads/{branch}` in the receiving
    /// repository and the bundle comes from a client, so a name that would leave
    /// the refs tree is refused where the bytes are decoded.
    #[test]
    fn a_bundle_naming_a_branch_outside_the_refs_tree_is_refused() {
        let error = decode_bundle(&bundle_naming("../../../HEAD"))
            .expect_err("traversal through the refs tree");
        assert!(format!("{error:#}").contains("invalid branch name"));
    }
}
