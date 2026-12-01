use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::{Context, Result, bail};

use crate::codec::{Reader, Writer};
use crate::hash::{Hash32, ObjectHash, SymbolHash};
use crate::util::{lock_file, lock_path, try_lock_file, write_atomic};

pub const SNAPSHOT_MAGIC: &[u8; 4] = b"IDX3";
/// Magic of the format written before snapshots carried a generation stamp.
const LEGACY_SNAPSHOT_MAGIC: &[u8; 4] = b"IDX2";
const SNAPSHOT_VERSION: u8 = 3;
const LEGACY_SNAPSHOT_VERSION: u8 = 2;
/// Size of the fixed prefix of an encoded snapshot: magic, format version and
/// [`SnapshotGeneration`]. Readers that cache a decode only need these bytes to
/// find out whether their decode is still current.
pub const SNAPSHOT_HEADER_LEN: usize = 4 + 1 + 8;
/// Bytes one entry of the encoded table occupies.
const SNAPSHOT_ENTRY_LEN: usize = 32 + 32;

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
        // The snapshot file is repository content, so the count is checked
        // against the bytes that are left before it becomes a capacity.
        let count = reader.bounded_count(SNAPSHOT_ENTRY_LEN)?;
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

/// The snapshot files a repository keeps.
///
/// The set is closed, so the cache cannot be asked for a file that does not
/// exist and a misspelt name is a compile error instead of a silent empty
/// snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SnapshotName {
    Index,
    Worktree,
}

impl SnapshotName {
    pub fn file_name(self) -> &'static str {
        match self {
            Self::Index => "index",
            Self::Worktree => "worktree",
        }
    }
}

/// Content identity of a snapshot file, used to validate a cached decode.
///
/// The stamp is the [`SnapshotGeneration`] taken from the file header, not file
/// system metadata: it changes exactly when the encoded content changes, no
/// matter which handle or process wrote the file and regardless of modification
/// time granularity or inode reuse. A cached decode therefore cannot go stale
/// silently, and the check costs one fixed-size read instead of a full read plus
/// decode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SnapshotStamp {
    /// Written with a generation header.
    Stamped(SnapshotGeneration),
    /// Written before the header carried a generation. Its content cannot be
    /// identified without decoding it, so it is never cached; [`SnapshotCache::read`]
    /// republishes such a file in the current format, so the stamp is only
    /// needed until that first read.
    Unstamped,
}

impl SnapshotStamp {
    /// Stamp of the header `bytes` starts with.
    fn of(bytes: &[u8]) -> Result<Self> {
        let header = &bytes[..bytes.len().min(SNAPSHOT_HEADER_LEN)];
        generation(header).map(|generation| generation.map_or(Self::Unstamped, Self::Stamped))
    }

    /// Whether a decode cached under `cached` still describes this content.
    fn matches(self, cached: Self) -> bool {
        match (self, cached) {
            (Self::Stamped(current), Self::Stamped(cached)) => current == cached,
            _ => false,
        }
    }

    fn cacheable(self) -> bool {
        matches!(self, Self::Stamped(_))
    }
}

/// Snapshot file held open across the cache check.
///
/// The stamp that validates a cache entry and the bytes that get decoded come
/// from the same open file, so a rewrite that lands between the two reads cannot
/// pair one version's stamp with another version's entries. [`write_atomic`]
/// publishes through `rename`, so a rewrite replaces the directory entry while
/// this handle keeps reading the version it was opened on.
struct SnapshotFile {
    path: PathBuf,
    handle: fs::File,
    header: [u8; SNAPSHOT_HEADER_LEN],
    header_len: usize,
}

impl SnapshotFile {
    /// Open `path` and read the fixed-size header the stamp is taken from;
    /// `None` when the file does not exist.
    fn open(path: &Path) -> Result<Option<Self>> {
        let mut handle = match fs::File::open(path) {
            Ok(handle) => handle,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(error).with_context(|| format!("open snapshot {}", path.display()));
            }
        };
        let mut header = [0u8; SNAPSHOT_HEADER_LEN];
        let header_len = fill(&mut handle, &mut header)
            .with_context(|| format!("read snapshot header {}", path.display()))?;
        Ok(Some(Self {
            path: path.to_path_buf(),
            handle,
            header,
            header_len,
        }))
    }

    fn stamp(&self) -> Result<SnapshotStamp> {
        SnapshotStamp::of(&self.header[..self.header_len])
            .with_context(|| format!("read snapshot header {}", self.path.display()))
    }

    /// Whole file content, continuing from the header already read.
    fn read_all(mut self) -> Result<Vec<u8>> {
        let mut bytes = Vec::with_capacity(self.header_len);
        bytes.extend_from_slice(&self.header[..self.header_len]);
        self.handle
            .read_to_end(&mut bytes)
            .with_context(|| format!("read snapshot {}", self.path.display()))?;
        Ok(bytes)
    }
}

/// Read into `buffer` until it is full or the file ends; returns the length.
fn fill(handle: &mut impl Read, buffer: &mut [u8]) -> std::io::Result<usize> {
    let mut filled = 0;
    while filled < buffer.len() {
        match handle.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(read) => filled += read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(filled)
}

/// The snapshot files of one repository, with one shared decode per file.
///
/// The cache owns the pairing the hot paths depend on: the stamp stored next to
/// an entry always describes that entry's snapshot content, because both are
/// taken from one open [`SnapshotFile`] and a lookup validates the stamp before
/// handing the decode out. A writer that lands between two reads can therefore
/// only cause a later re-decode (its generation no longer matches the entry),
/// never a decode served under the wrong stamp.
///
/// It is also the only writer: [`SnapshotCache::write`] publishes the file and
/// drops the decode it superseded, so invalidation is an operation of the cache
/// rather than a step each writer has to remember. [`SnapshotCache::read`]
/// republishes what it decoded when the file still predates the generation
/// header, so a handle that never writes also stops decoding.
///
/// Both publishes are serialised by a lock next to the file, so the read side
/// only ever republishes bytes that are still on disk while it holds that lock:
/// a write that lands in between makes the read drop the upgrade instead of
/// replacing the write's content. Writes keep the repository's "last publisher
/// wins" semantics among themselves. The lock is an operating-system lock, so it
/// ends with the handle that holds it even when that handle's process is killed,
/// and a leftover lock file never keeps a later publish out.
///
/// Caching is an accelerator: a miss, a failed upgrade, a lock held elsewhere or
/// a poisoned cache mutex all fall back to decoding the file, never to an error.
///
/// Clones of a [`Repository`](crate::repo::Repository) share the entries, so a
/// rewrite through one handle also drops what the others would otherwise keep
/// serving.
#[derive(Debug, Clone, Default)]
pub struct SnapshotCache {
    entries: SharedSnapshotEntries,
}

/// One cached decode together with the stamp it was read under.
type SnapshotEntry = (SnapshotStamp, Arc<Snapshot>);

/// Cached decodes, shared by every clone of a [`SnapshotCache`].
type SharedSnapshotEntries = Arc<Mutex<HashMap<SnapshotName, SnapshotEntry>>>;

impl SnapshotCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Decoded snapshot at `path`, shared with every other read-only caller.
    ///
    /// A missing file is an empty snapshot. A file written before the header
    /// carried a generation is republished in the current format after being
    /// decoded, so a repository that is only ever read converges to a cacheable
    /// file instead of decoding the same table on every lookup; failing to
    /// republish (read-only checkout, full disk, another handle writing right
    /// now) only costs that optimisation.
    pub fn read(&self, name: SnapshotName, path: &Path, tmp: &Path) -> Result<Arc<Snapshot>> {
        let Some(file) = SnapshotFile::open(path)? else {
            return Ok(Arc::new(Snapshot::default()));
        };
        // Validate the cache against the header of the very file the body is
        // read from, so the stamp and the decoded entries always belong
        // together even when another handle rewrites the file right now.
        let stamp = file.stamp()?;
        if let Some(snapshot) = self.get(name, stamp) {
            return Ok(snapshot);
        }
        let bytes = file.read_all()?;
        let snapshot = Arc::new(
            Snapshot::decode(&bytes)
                .with_context(|| format!("decode snapshot {}", path.display()))?,
        );
        let stamp = if stamp.cacheable() {
            stamp
        } else {
            // `bytes` are the legacy content of this decode; the upgrade only
            // republishes them if the file still holds exactly them.
            self.upgrade(path, tmp, &bytes, &snapshot)
        };
        self.put(name, stamp, Arc::clone(&snapshot));
        Ok(snapshot)
    }

    /// Republish a legacy file in the current format and return the stamp of the
    /// content that was published; `Unstamped` when the file was left alone,
    /// which keeps this decode out of the cache.
    ///
    /// A read may only republish what it read: the file holds `read` and nothing
    /// has published since, because entries that another handle inserted are not
    /// rebuilt by a later write and `gc` deletes objects no snapshot points at.
    /// Taking the file's lock for the check and the rename makes that a
    /// comparison the writer cannot slip into: [`SnapshotCache::write`] holds the
    /// same lock while it publishes, so a writer either lands before this check
    /// (which then fails and the upgrade is dropped) or after this rename. Every
    /// writer in this crate publishes under that lock, so the comparison holds
    /// for any mix of handles and processes running this code.
    ///
    /// The lock is taken without waiting, because republishing is optional: a
    /// read that meets a writer drops the upgrade instead of queueing behind it,
    /// so a slow publish never turns a lookup into a stall.
    fn upgrade(&self, path: &Path, tmp: &Path, read: &[u8], snapshot: &Snapshot) -> SnapshotStamp {
        let Ok(Some(_lock)) = try_lock_file(&lock_path(path)) else {
            return SnapshotStamp::Unstamped;
        };
        if fs::read(path).ok().as_deref() != Some(read) {
            return SnapshotStamp::Unstamped;
        }
        // The decoded entries are the whole content of the bytes just compared,
        // so the republish only changes the format, not what the file means.
        let encoded = snapshot.encode();
        if write_atomic(path, &encoded, tmp).is_err() {
            return SnapshotStamp::Unstamped;
        }
        SnapshotStamp::of(&encoded).expect("an encoded snapshot carries a generation")
    }

    /// Publish `snapshot` at `path` and drop the decode this write supersedes.
    pub fn write(
        &self,
        name: SnapshotName,
        path: &Path,
        tmp: &Path,
        snapshot: &Snapshot,
    ) -> Result<()> {
        // The lock is what keeps a concurrent read's upgrade from replacing this
        // content with the older table that read decoded. A publish waits for the
        // holder instead of failing: the critical section is only as long as the
        // other handle's file system work, and the kernel frees it when that
        // handle's process ends.
        let published = lock_file(&lock_path(path))
            .and_then(|_lock| write_atomic(path, &snapshot.encode(), tmp));
        // Never serve a decode that predates this write.
        self.invalidate(name);
        published
    }

    /// Cached decode of `name` that is still valid for `stamp`.
    fn get(&self, name: SnapshotName, stamp: SnapshotStamp) -> Option<Arc<Snapshot>> {
        self.entries()
            .get(&name)
            .filter(|(cached, _)| stamp.matches(*cached))
            .map(|(_, snapshot)| Arc::clone(snapshot))
    }

    fn put(&self, name: SnapshotName, stamp: SnapshotStamp, snapshot: Arc<Snapshot>) {
        if stamp.cacheable() {
            self.entries().insert(name, (stamp, snapshot));
        }
    }

    fn invalidate(&self, name: SnapshotName) {
        self.entries().remove(&name);
    }

    /// A poisoned lock only means some thread panicked while holding it; the map
    /// is still usable and the cache must not turn a read into a failure.
    fn entries(&self) -> MutexGuard<'_, HashMap<SnapshotName, SnapshotEntry>> {
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl FromIterator<(SymbolHash, ObjectHash)> for Snapshot {
    fn from_iter<T: IntoIterator<Item = (SymbolHash, ObjectHash)>>(iter: T) -> Self {
        Self::from_entries(iter.into_iter().collect())
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    fn snapshot_of(bodies: &[&str]) -> Snapshot {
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

    /// Stamp of an existing snapshot file, read through the same path the cache
    /// uses.
    fn stamp_of(path: &Path) -> SnapshotStamp {
        SnapshotFile::open(path)
            .unwrap()
            .expect("snapshot file exists")
            .stamp()
            .unwrap()
    }

    /// Bytes of a snapshot in the format written before the header carried a
    /// generation.
    fn legacy_bytes(snapshot: &Snapshot) -> Vec<u8> {
        let mut bytes = LEGACY_SNAPSHOT_MAGIC.to_vec();
        bytes.push(LEGACY_SNAPSHOT_VERSION);
        bytes.extend_from_slice(&snapshot.encode_entries());
        bytes
    }

    #[test]
    fn snapshot_round_trip() {
        let snapshot = snapshot_of(&["technical", "requirement"]);
        assert_eq!(Snapshot::decode(&snapshot.encode()).unwrap(), snapshot);
    }

    #[test]
    fn generation_matches_the_encoded_content() {
        let encoded = snapshot_of(&["technical", "requirement"]).encode();
        let stamped = generation(&encoded[..SNAPSHOT_HEADER_LEN]).unwrap();
        assert!(stamped.is_some());
        assert_eq!(stamped, generation(&encoded).unwrap());
    }

    #[test]
    fn generation_changes_with_the_content() {
        let first = snapshot_of(&["technical"]).encode();
        let second = snapshot_of(&["requirement"]).encode();
        assert_ne!(
            generation(&first[..SNAPSHOT_HEADER_LEN]).unwrap(),
            generation(&second[..SNAPSHOT_HEADER_LEN]).unwrap()
        );
    }

    #[test]
    fn legacy_snapshot_decodes_without_a_generation() {
        let legacy = legacy_bytes(&snapshot_of(&["technical"]));

        assert_eq!(
            Snapshot::decode(&legacy).unwrap(),
            snapshot_of(&["technical"])
        );
        assert_eq!(generation(&legacy[..SNAPSHOT_HEADER_LEN]).unwrap(), None);
    }

    /// A count that the remaining bytes cannot hold is rejected before it
    /// becomes a capacity, so a corrupted file fails the read instead of
    /// reserving memory for entries that cannot exist.
    #[test]
    fn snapshot_decode_rejects_a_count_beyond_the_remaining_bytes() {
        let mut bytes = SNAPSHOT_MAGIC.to_vec();
        bytes.push(SNAPSHOT_VERSION);
        bytes.extend_from_slice(&0u64.to_le_bytes());
        bytes.extend_from_slice(&u32::MAX.to_le_bytes());
        bytes.extend_from_slice(&[0u8; SNAPSHOT_ENTRY_LEN]);

        let error = Snapshot::decode(&bytes).unwrap_err();
        assert!(error.to_string().contains("exceeds"), "{error}");
    }

    /// The stamp is the content generation, so it identifies equal content even
    /// when the files differ in everything the file system reports.
    #[test]
    fn snapshot_stamp_tracks_the_content() {
        let temp = TempDir::new().unwrap();
        let snapshot = snapshot_of(&["root"]);
        let first = temp.path().join("first");
        let second = temp.path().join("second");
        fs::write(&first, snapshot.encode()).unwrap();
        fs::write(&second, snapshot.encode()).unwrap();
        let stamp = stamp_of(&first);
        assert_eq!(stamp, stamp_of(&second));

        fs::write(&first, snapshot_of(&["technical"]).encode()).unwrap();
        assert_ne!(stamp, stamp_of(&first));
    }

    /// A snapshot written before the header carried a generation cannot be
    /// identified cheaply, so it never enters the cache.
    #[test]
    fn snapshot_stamp_does_not_cache_legacy_files() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("legacy");
        fs::write(&path, legacy_bytes(&Snapshot::default())).unwrap();

        let stamp = stamp_of(&path);
        assert_eq!(stamp, SnapshotStamp::Unstamped);
        assert!(!stamp.cacheable());
    }

    /// A rewrite that lands between the header read and the body read must not
    /// pair one version's stamp with another version's entries.
    #[test]
    fn snapshot_stamp_and_body_come_from_the_same_open_file() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("worktree");
        let original = snapshot_of(&["technical"]);
        let replacement = snapshot_of(&["requirement"]);
        fs::write(&path, original.encode()).unwrap();

        let file = SnapshotFile::open(&path).unwrap().unwrap();
        // Another handle publishes new content after this one read its header,
        // exactly like `SnapshotCache::write` does while a reader is in
        // progress.
        write_atomic(&path, &replacement.encode(), temp.path()).unwrap();

        let stamp = file.stamp().unwrap();
        let bytes = file.read_all().unwrap();
        assert_eq!(Snapshot::decode(&bytes).unwrap(), original);
        assert_eq!(stamp, SnapshotStamp::of(&original.encode()).unwrap());
        assert_ne!(stamp, SnapshotStamp::of(&replacement.encode()).unwrap());
    }

    /// A read-only workload has to converge too: the first read of a legacy
    /// file republishes it in the current format, so the next read is a cache
    /// hit instead of another decode.
    #[test]
    fn snapshot_read_upgrades_a_legacy_file() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("index");
        let snapshot = snapshot_of(&["technical", "requirement"]);
        fs::write(&path, legacy_bytes(&snapshot)).unwrap();
        let cache = SnapshotCache::new();

        let first = cache.read(SnapshotName::Index, &path, temp.path()).unwrap();
        assert_eq!(first.as_ref(), &snapshot);
        assert_eq!(
            stamp_of(&path),
            SnapshotStamp::of(&snapshot.encode()).unwrap()
        );
        assert_eq!(
            Snapshot::decode(&fs::read(&path).unwrap()).unwrap(),
            snapshot
        );

        let second = cache.read(SnapshotName::Index, &path, temp.path()).unwrap();
        assert!(Arc::ptr_eq(&first, &second));
        assert!(
            try_lock_file(&lock_path(&path)).unwrap().is_some(),
            "the upgrade released its lock"
        );
    }

    /// A read must never queue behind a publish: the upgrade it would perform is
    /// optional, so it drops it and decodes, instead of waiting for a writer that
    /// may be busy with a slow disk.
    #[test]
    fn upgrade_drops_the_republish_while_a_writer_holds_the_lock() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("index");
        let cache = SnapshotCache::new();
        let legacy = snapshot_of(&["technical"]);
        fs::write(&path, legacy_bytes(&legacy)).unwrap();
        let read = fs::read(&path).unwrap();
        let decoded = Snapshot::decode(&read).unwrap();

        let writer = lock_file(&lock_path(&path)).unwrap();
        assert_eq!(
            cache.upgrade(&path, temp.path(), &read, &decoded),
            SnapshotStamp::Unstamped
        );
        assert_eq!(fs::read(&path).unwrap(), read, "the file was left alone");

        drop(writer);
        assert_eq!(
            cache.upgrade(&path, temp.path(), &read, &decoded),
            SnapshotStamp::of(&legacy.encode()).unwrap()
        );
    }

    /// A read may only republish the bytes it decoded: entries another handle
    /// inserted in between are not rebuilt by a later write, and `gc` deletes
    /// objects no snapshot points at, so replacing them would lose them for good.
    #[test]
    fn upgrade_keeps_a_snapshot_published_while_the_read_was_in_progress() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("worktree");
        let cache = SnapshotCache::new();
        let legacy = snapshot_of(&["technical"]);
        fs::write(&path, legacy_bytes(&legacy)).unwrap();

        // A reader reads and decodes the legacy content ...
        let read = fs::read(&path).unwrap();
        let decoded = Snapshot::decode(&read).unwrap();
        assert_eq!(decoded, legacy);

        // ... and another handle publishes an object of its own before that
        // reader gets to republish anything.
        let inserted = snapshot_of(&["technical", "requirement"]);
        cache
            .write(SnapshotName::Worktree, &path, temp.path(), &inserted)
            .unwrap();

        assert_eq!(
            cache.upgrade(&path, temp.path(), &read, &decoded),
            SnapshotStamp::Unstamped
        );
        assert_eq!(
            Snapshot::decode(&fs::read(&path).unwrap()).unwrap(),
            inserted
        );
    }

    /// Rolling the file back to earlier content must serve the entries of that
    /// content, not the decode the cache still holds for the newer one.
    #[test]
    fn snapshot_cache_serves_the_content_it_reads() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("worktree");
        let cache = SnapshotCache::new();
        let original = snapshot_of(&["technical"]);
        fs::write(&path, original.encode()).unwrap();
        assert_eq!(
            cache
                .read(SnapshotName::Worktree, &path, temp.path())
                .unwrap()
                .as_ref(),
            &original
        );

        let newer = snapshot_of(&["technical", "requirement"]);
        cache
            .write(SnapshotName::Worktree, &path, temp.path(), &newer)
            .unwrap();
        assert_eq!(
            cache
                .read(SnapshotName::Worktree, &path, temp.path())
                .unwrap()
                .as_ref(),
            &newer
        );

        // The generation of the earlier content reappears, but the cache entry
        // is the newer decode.
        write_atomic(&path, &original.encode(), temp.path()).unwrap();
        assert_eq!(
            cache
                .read(SnapshotName::Worktree, &path, temp.path())
                .unwrap()
                .as_ref(),
            &original
        );
    }
}
