use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::{Context, Result, bail};

use crate::codec::{Reader, Writer};
use crate::hash::{Hash32, ObjectHash, SymbolHash};
use crate::util::{FileLock, lock_file, lock_path, try_lock_file, write_atomic};

/// Magic of a current snapshot file: the first four bytes of every table written by
/// [`Snapshot::encode`]. A file whose first bytes are `LEGACY_SNAPSHOT_MAGIC` instead is
/// still read, and told apart from this format by that magic ([`Snapshot::decode`]).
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

/// One snapshot table: an ordered, qname-unique table of `(qname, object hash)` entries.
///
/// A snapshot is the object table of a commit - the `objects` a [`crate::commit::Commit`]
/// carries a copy of - and the `worktree` table a source sync keeps. It is a table and not a
/// set:
/// [`Self::entries`] returns the entries in qname order, and that order is the order they are
/// encoded in, so two snapshots with the same entries always have the same bytes.
///
/// [`Self::from_entries`] sorts what it is given and drops every entry after the first with
/// the same qname, silently: the caller's `Vec` order and any duplicates do not survive the
/// construction, which is why the result is always the canonical table for those entries.
/// [`Self::decode`] applies the same rule to the entries it reads.
///
/// The encoded form is `magic + version + generation + count + entries`, where the generation
/// is a digest of the entry table ([`SnapshotGeneration`]); [`Self::decode`] also accepts the
/// earlier format, which had a different magic and no generation stamp
/// (`LEGACY_SNAPSHOT_MAGIC`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Snapshot {
    entries: Vec<(SymbolHash, ObjectHash)>,
}

impl Snapshot {
    /// A table built from `entries`: sorted by qname, with duplicate qnames dropped.
    ///
    /// The caller's order is not kept and a later duplicate of a qname replaces nothing -
    /// the first entry for a qname is the one that stays. Use [`Self::insert`] to set an
    /// entry in an existing table.
    pub fn from_entries(mut entries: Vec<(SymbolHash, ObjectHash)>) -> Self {
        entries.sort_by_key(|(qname, _)| *qname);
        entries.dedup_by_key(|(qname, _)| *qname);
        Self { entries }
    }

    /// The entries in qname order - the order [`Self::encode`] writes them in.
    pub fn entries(&self) -> &[(SymbolHash, ObjectHash)] {
        &self.entries
    }

    /// The object hash stored for `qname`, or `None` when the table has no such entry.
    pub fn get(&self, qname: SymbolHash) -> Option<ObjectHash> {
        self.entries
            .binary_search_by_key(&qname, |(qname, _)| *qname)
            .ok()
            .map(|index| self.entries[index].1)
    }

    /// Set the entry for `qname`, replacing the hash if the table already has one; the
    /// qname order of the table is kept.
    pub fn insert(&mut self, qname: SymbolHash, hash: ObjectHash) {
        match self
            .entries
            .binary_search_by_key(&qname, |(qname, _)| *qname)
        {
            Ok(index) => self.entries[index].1 = hash,
            Err(index) => self.entries.insert(index, (qname, hash)),
        }
    }

    /// Remove the entry for `qname` and answer the hash it held, or `None` when there was
    /// no such entry.
    pub fn remove(&mut self, qname: SymbolHash) -> Option<ObjectHash> {
        match self
            .entries
            .binary_search_by_key(&qname, |(qname, _)| *qname)
        {
            Ok(index) => Some(self.entries.remove(index).1),
            Err(_) => None,
        }
    }

    /// Whether the table has no entries.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The bytes of this table: magic, format version, generation stamp, entry count and
    /// the entries in qname order.
    pub fn encode(&self) -> Vec<u8> {
        let entries = self.encode_entries();
        let mut writer = Writer::new();
        writer.raw(SNAPSHOT_MAGIC);
        writer.u8(SNAPSHOT_VERSION);
        writer.u64(SnapshotGeneration::of(&entries).0);
        writer.raw(&entries);
        writer.finish()
    }

    /// Read a table back, in either format this build can read.
    ///
    /// A file written before the generation stamp existed is accepted as it is; a current
    /// file is checked for the magic and the version. Whatever was read is put through
    /// [`Self::from_entries`], so the result is always sorted and qname-unique.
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

/// A snapshot table being edited, with the file's publish lock held until the
/// edit is published or dropped.
///
/// A snapshot table is one file that a writer republishes as a whole, while one
/// repository operation changes several entries at once: the object it creates,
/// the container that lists it and the owner that points at that container.
/// Unless a writer's whole read-modify-write is one critical section, two
/// operations on the same table interleave into a half-applied result - the
/// later publish overwrites the earlier one's container, the earlier one's new
/// entry stays behind unreferenced and `gc` collects the objects it points at.
///
/// [`SnapshotCache::edit`] therefore takes the lock and reads the table inside
/// it, so the table an edit starts from is still the table it publishes on top
/// of, and a writer that starts later reads the earlier writer's entries instead
/// of replacing them. The critical section is one repository operation, not one
/// file system call: writers of one table queue for the duration of an operation,
/// which is what a table that only whole-file rewrites can support, and readers
/// never queue at all.
///
/// Reads and edits go through [`Deref`]/[`DerefMut`] to the editable table, so an
/// editor keeps using it like a [`Snapshot`]; the table the edit read is only
/// compared against, to skip a publish that would change nothing.
///
/// The lock lives as long as the edit, so a caller publishes or drops an edit
/// before it opens another one of the same file: waiting for a lock the same call
/// stack already holds would not return.
#[derive(Debug)]
pub struct SnapshotEdit {
    /// The file the lock covers, and the one [`SnapshotCache::update`] writes.
    path: PathBuf,
    /// The table as it was on disk when the edit started, read under the lock.
    read: Snapshot,
    /// The table this editor builds; the one [`SnapshotCache::update`] publishes.
    edited: Snapshot,
    /// Held until the edit is published or dropped.
    _lock: FileLock,
}

impl SnapshotEdit {
    /// An edit of the table stored at `path`, which the caller has locked.
    fn new(path: &Path, table: Snapshot, lock: FileLock) -> Self {
        Self {
            path: path.to_path_buf(),
            edited: table.clone(),
            read: table,
            _lock: lock,
        }
    }
}

impl Deref for SnapshotEdit {
    type Target = Snapshot;

    fn deref(&self) -> &Snapshot {
        &self.edited
    }
}

impl DerefMut for SnapshotEdit {
    fn deref_mut(&mut self) -> &mut Snapshot {
        &mut self.edited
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
pub(crate) enum SnapshotStamp {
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

/// The table currently stored at `path`; a missing file is an empty table.
///
/// An editor reads the table through this instead of the cache, so the table an
/// edit starts from is the one on disk at the moment it takes the publish lock.
fn read_snapshot(path: &Path) -> Result<Snapshot> {
    let Some(file) = SnapshotFile::open(path)? else {
        return Ok(Snapshot::default());
    };
    Snapshot::decode(&file.read_all()?)
        .with_context(|| format!("decode snapshot {}", path.display()))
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
/// Every publish runs under a lock next to the file, and that lock is what a
/// writer holds for its whole read-modify-write: [`SnapshotCache::edit`] takes it
/// before reading the table and [`SnapshotCache::update`] publishes under it, so
/// two operations on the same table cannot interleave at all. That is the unit
/// the repository needs, because one operation changes several entries at once -
/// a new object, the container that lists it, the owner that points at that
/// container - and an interleaved publish would apply half of it. The read side
/// only republishes bytes that are still on disk while it holds the lock, so a
/// write that lands in between makes the read drop the upgrade instead of
/// replacing the write's content. [`SnapshotCache::write`] replaces the whole
/// table, for the writers that own it, like adopting a commit, and takes the
/// same lock. The lock is an operating-system lock, so it ends with the handle
/// that holds it even when that handle's process is killed, and a leftover lock
/// file never keeps a later publish out.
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
pub(crate) type SnapshotEntry = (SnapshotStamp, Arc<Snapshot>);

/// Cached decodes, shared by every clone of a [`SnapshotCache`].
pub(crate) type SharedSnapshotEntries = Arc<Mutex<HashMap<SnapshotName, SnapshotEntry>>>;

impl SnapshotCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// The entries this cache decodes into, for a second handle of the same tables.
    ///
    /// A generation is a digest of the encoded entries ([`SnapshotGeneration`]), so
    /// two handles may share these entries even when they reached the file through
    /// different [`Repository`](crate::repo::Repository) instances: a cached decode
    /// is used only while the generation in the file is the one it was decoded under.
    pub(crate) fn shared(&self) -> SharedSnapshotEntries {
        Arc::clone(&self.entries)
    }

    /// A cache over entries another handle decoded into.
    pub(crate) fn over(entries: SharedSnapshotEntries) -> Self {
        Self { entries }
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

    /// Replace the table at `path` with `snapshot` and drop the decode this
    /// write supersedes.
    ///
    /// This is for writers that mean to replace the whole table, like adopting a
    /// commit that already lists every object; writers that read the table and
    /// change parts of it publish through [`SnapshotCache::update`] instead, or
    /// they would replace the entries another writer published in between.
    pub fn write(
        &self,
        name: SnapshotName,
        path: &Path,
        tmp: &Path,
        snapshot: &Snapshot,
    ) -> Result<()> {
        // The lock is what keeps a concurrent read's upgrade from replacing this
        // content with the older table that read decoded. A publish waits for the
        // holder instead of failing: the critical section is one other handle's
        // operation, and the kernel frees the lock when that handle's process
        // ends.
        let published = lock_file(&lock_path(path))
            .and_then(|_lock| write_atomic(path, &snapshot.encode(), tmp));
        // Never serve a decode that predates this write.
        self.invalidate(name);
        published
    }

    /// The table at `path` copied for editing, with the file's publish lock held
    /// until the returned edit is published or dropped.
    ///
    /// The lock and the read happen before the caller changes anything, so the
    /// entries an operation writes together are published as one unit and no
    /// other writer can insert, change or drop an entry in between: a second
    /// writer reads the table with the first one's entries already in it. That
    /// is what the table needs, because entries are not rebuilt by later writes
    /// and `gc` deletes objects no snapshot points at.
    pub fn edit(&self, path: &Path) -> Result<SnapshotEdit> {
        let lock = lock_file(&lock_path(path))?;
        // Read inside the lock: the table this edit publishes on top of has to be
        // the table that is on disk, not a copy another writer can move.
        Ok(SnapshotEdit::new(path, read_snapshot(path)?, lock))
    }

    /// Publish the table `edit` built, into the file the edit has locked since it
    /// read the table.
    ///
    /// Because the lock covered the edit, the file still holds the table the edit
    /// read: publishing the edited table replaces exactly the entries the
    /// operation changed and leaves every other entry as it is. An edit that
    /// changed nothing is not written at all. The edit and the publish cannot
    /// disagree about the file, so a table is never written under another table's
    /// lock.
    ///
    /// `prepare` sees the edited table before it is encoded, for the writer's own
    /// invariants (the repository normalises worktree references), because those
    /// have to hold for the table that is actually published.
    pub fn update(
        &self,
        name: SnapshotName,
        tmp: &Path,
        edit: &SnapshotEdit,
        prepare: impl FnOnce(&Snapshot) -> Result<Snapshot>,
    ) -> Result<()> {
        let published = prepare(&edit.edited).and_then(|prepared| {
            if prepared == edit.read {
                // The file already holds what this edit would publish.
                return Ok(());
            }
            write_atomic(&edit.path, &prepared.encode(), tmp)
        });
        // Never serve a decode that predates this update.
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
    use std::cell::RefCell;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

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

    /// Publish the edited table unchanged, for the tests that have no invariant
    /// of their own to enforce.
    fn keep(edited: &Snapshot) -> Result<Snapshot> {
        Ok(edited.clone())
    }

    /// Entry of a table under construction, with content nobody else uses.
    fn entry(qname: &str, body: &str) -> (SymbolHash, ObjectHash) {
        (
            SymbolHash::of(qname),
            ObjectHash(Hash32::sha256(body.as_bytes())),
        )
    }

    /// An edit reads the table that is on disk when it takes the publish lock, so
    /// a writer that starts after another one published starts from that writer's
    /// table and publishes on top of it instead of replacing its entries.
    #[test]
    fn an_edit_starts_from_the_table_that_is_on_disk() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("worktree");
        let cache = SnapshotCache::new();
        let base = snapshot_of(&["technical"]);
        fs::write(&path, base.encode()).unwrap();
        let (mine, mine_hash) = entry("requirement/story/mine", "mine");
        let (theirs, theirs_hash) = entry("requirement/story/theirs", "theirs");
        let technical = SymbolHash::of("technical");

        let mut first = cache.edit(&path).unwrap();
        first.insert(mine, mine_hash);
        cache
            .update(SnapshotName::Worktree, temp.path(), &first, keep)
            .unwrap();
        drop(first);

        let mut second = cache.edit(&path).unwrap();
        assert_eq!(
            second.get(mine),
            Some(mine_hash),
            "the edit started from a table that is no longer on disk"
        );
        second.insert(theirs, theirs_hash);
        cache
            .update(SnapshotName::Worktree, temp.path(), &second, keep)
            .unwrap();
        drop(second);

        let published = read_snapshot(&path).unwrap();
        assert_eq!(published.get(mine), Some(mine_hash));
        assert_eq!(published.get(theirs), Some(theirs_hash));
        assert_eq!(published.get(technical), base.get(technical));
    }

    /// The edit holds the file's publish lock for its whole read-modify-write, so
    /// another writer waits for it and then reads the table with its entries,
    /// instead of reading the table while it is being changed.
    #[test]
    fn an_edit_waits_for_the_writer_that_holds_the_table() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("worktree");
        let cache = SnapshotCache::new();
        let base = snapshot_of(&["technical"]);
        fs::write(&path, base.encode()).unwrap();
        let (mine, mine_hash) = entry("requirement/story/mine", "mine");
        let (theirs, theirs_hash) = entry("requirement/story/theirs", "theirs");

        let mut first = cache.edit(&path).unwrap();
        first.insert(mine, mine_hash);

        let acquired = Arc::new(AtomicBool::new(false));
        let (started, attempted) = mpsc::channel();
        let second = {
            let path = path.clone();
            let tmp = temp.path().to_path_buf();
            let acquired = Arc::clone(&acquired);
            thread::spawn(move || {
                let cache = SnapshotCache::new();
                started.send(()).unwrap();
                let mut edit = cache.edit(&path).unwrap();
                acquired.store(true, Ordering::SeqCst);
                let seen = edit.get(mine);
                edit.insert(theirs, theirs_hash);
                cache
                    .update(SnapshotName::Worktree, &tmp, &edit, keep)
                    .unwrap();
                seen
            })
        };
        attempted.recv().unwrap();
        thread::sleep(Duration::from_millis(100));
        assert!(
            !acquired.load(Ordering::SeqCst),
            "an edit was handed out while another writer held the table"
        );

        cache
            .update(SnapshotName::Worktree, temp.path(), &first, keep)
            .unwrap();
        drop(first);

        assert_eq!(
            second.join().unwrap(),
            Some(mine_hash),
            "the waiting edit did not see the entry the earlier writer published"
        );
        let published = read_snapshot(&path).unwrap();
        assert_eq!(published.get(mine), Some(mine_hash));
        assert_eq!(published.get(theirs), Some(theirs_hash));
    }

    /// A whole-table write and an edit publish under the same lock, and the write waits for
    /// the edit that holds it: without the lock the write lands in the middle of the edit's
    /// read-modify-write, and the edit's publish overwrites it (or the write replaces the
    /// entries the edit added) - the interleaving the lock exists to prevent. The case is the
    /// mirror of [`an_edit_waits_for_the_writer_that_holds_the_table`]: there an edit waits for
    /// a writer, here a writer waits for an edit.
    #[test]
    fn a_write_waits_for_the_edit_that_holds_the_table() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("worktree");
        let cache = SnapshotCache::new();
        fs::write(&path, snapshot_of(&["technical"]).encode()).unwrap();
        let (mine, mine_hash) = entry("requirement/story/mine", "mine");
        let replacement = snapshot_of(&["replacement"]);

        let mut edit = cache.edit(&path).unwrap();
        edit.insert(mine, mine_hash);

        let written = Arc::new(AtomicBool::new(false));
        let (started, attempted) = mpsc::channel();
        let writer = {
            let path = path.clone();
            let tmp = temp.path().to_path_buf();
            let replacement = replacement.clone();
            let written = Arc::clone(&written);
            thread::spawn(move || {
                let cache = SnapshotCache::new();
                started.send(()).unwrap();
                cache
                    .write(SnapshotName::Worktree, &path, &tmp, &replacement)
                    .unwrap();
                written.store(true, Ordering::SeqCst);
            })
        };
        attempted.recv().unwrap();
        thread::sleep(Duration::from_millis(100));
        assert!(
            !written.load(Ordering::SeqCst),
            "a whole-table write published while an edit held the table"
        );

        cache
            .update(SnapshotName::Worktree, temp.path(), &edit, keep)
            .unwrap();
        drop(edit);
        writer.join().unwrap();

        // The write landed last, so its table is the one the file holds - and the next edit
        // reads that table, not the one the earlier edit published.
        assert_eq!(read_snapshot(&path).unwrap(), replacement);
        let after = cache.edit(&path).unwrap();
        assert_eq!(after.get(mine), None);
    }

    /// The writer's own preparation step runs on the table the edit built, so the
    /// invariant it enforces (the repository normalises references) holds for the
    /// table that is published.
    #[test]
    fn update_prepares_the_edited_table() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("worktree");
        let cache = SnapshotCache::new();
        let base = snapshot_of(&["technical"]);
        fs::write(&path, base.encode()).unwrap();
        let (mine, mine_hash) = entry("requirement/story/mine", "mine");
        let technical = SymbolHash::of("technical");

        let mut edit = cache.edit(&path).unwrap();
        edit.insert(mine, mine_hash);
        let prepared = RefCell::new(None);
        cache
            .update(SnapshotName::Worktree, temp.path(), &edit, |edited| {
                *prepared.borrow_mut() = Some(edited.clone());
                Ok(edited.clone())
            })
            .unwrap();

        let prepared = prepared.into_inner().expect("prepared once");
        assert_eq!(prepared.get(mine), Some(mine_hash));
        assert_eq!(prepared.get(technical), base.get(technical));
    }

    /// An edit that changed nothing leaves the file alone.
    #[test]
    fn update_leaves_a_file_that_already_holds_the_edit_alone() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("worktree");
        let cache = SnapshotCache::new();
        let published = snapshot_of(&["technical", "requirement"]);
        fs::write(&path, published.encode()).unwrap();
        let before = fs::read(&path).unwrap();

        let edit = cache.edit(&path).unwrap();
        cache
            .update(SnapshotName::Worktree, temp.path(), &edit, keep)
            .unwrap();

        assert_eq!(fs::read(&path).unwrap(), before);
    }
}
