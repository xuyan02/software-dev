//! The pack index a lookup reads through, and the process-wide sets of them.
//!
//! A pack is found by its tail index, and a lookup of one record walks the packs
//! of its directory: what is kept here is that walk - the index of each pack, kept
//! while its file is open, and the set of packs a directory held when it was read,
//! bounded by the open files the process may hold.

use super::*;

pub(super) struct PackIndex {
    /// Sorted by `(hash, kind)`.
    pub(super) entries: Vec<IndexEntry>,
    pub(super) file: Mutex<File>,
}

impl PackIndex {
    pub(super) fn find(&self, kind: PackKind, hash: Hash32) -> Option<IndexEntry> {
        let target = (hash, kind.tag());
        self.entries
            .binary_search_by_key(&target, |entry| entry.key())
            .ok()
            .map(|index| self.entries[index])
    }

    /// The records of the pack stored as the record `entry` names, taken to `into` a piece at
    /// a time.
    ///
    /// A record is read into the answer of one request, and a record can be a record set -
    /// a pack a listing named ([`crate::repo::Repository::record_bytes`]) - so what a piece
    /// is decides how much of the process one request holds at a time: the whole payload is
    /// never a `Vec` of its own here, and a caller that stops asking for pieces
    /// ([`find_into`]) stops the read instead of walking bytes it will not carry.
    /// The lock covers one piece of the record at a time: the caller's `into` runs outside
    /// it. That is what keeps a slow consumer - `arche serve` writing a response, say - from
    /// holding this pack's file against every other reader while it answers, and what keeps a
    /// panic in the caller from poisoning a lock this pack is then read through for the rest
    /// of the process: [`PackIndex::locked`] recovers a poisoned lock the way
    /// `crate::listing` recovers its own, because a panic elsewhere is not a reason to make a
    /// pack unreadable.
    pub(super) fn read_payload_into(
        &self,
        entry: IndexEntry,
        into: &mut dyn FnMut(&[u8]) -> Result<bool>,
    ) -> Result<()> {
        let (start, end) = {
            let mut file = self.locked();
            record_region(&mut file, entry)?
        };
        let mut piece = vec![0u8; PAYLOAD_PIECE];
        let mut position = start;
        while position < end {
            let take =
                usize::try_from((end - position).min(PAYLOAD_PIECE as u64)).expect("piece fits");
            {
                let mut file = self.locked();
                file.seek(SeekFrom::Start(position))?;
                file.read_exact(&mut piece[..take])?;
            }
            position += take as u64;
            if !into(&piece[..take])? {
                return Ok(());
            }
        }
        Ok(())
    }

    /// The pack's file, taking a poisoned lock back: a caller that panicked inside
    /// [`PackIndex::read_payload_into`] poisoned the lock without leaving the file in a state
    /// a reader cannot use, so the next reader reads on.
    fn locked(&self) -> std::sync::MutexGuard<'_, File> {
        self.file
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The records of the pack stored as the record `entry` names, with the offsets they
    /// have in this file.
    ///
    /// A pack can hold packs: a record of kind [`PackKind::Pack`] is the bytes of a whole
    /// pack that arrived from another end, and the records inside it are what a reader
    /// asks for by name. So they are listed here as records of this file, at the offset
    /// each one has in it - reading them, if a caller wants their bytes, is a seek away.
    pub(super) fn nested_entries(&self, entry: IndexEntry) -> Result<Vec<IndexEntry>> {
        let mut file = self.locked();
        let (start, end) = record_region(&mut file, entry)?;
        region_entries(&mut file, start, end)
    }
}

/// Where the payload of the record at `entry` is: the record's 37-byte header, which has to
/// be the record the index points at, then its bytes.
pub(super) fn record_region(file: &mut File, entry: IndexEntry) -> Result<(u64, u64)> {
    file.seek(SeekFrom::Start(entry.offset))?;
    let mut header = [0u8; 37];
    file.read_exact(&mut header)?;
    let kind = PackKind::from_tag(header[0])?;
    let hash = Hash32::from_bytes(header[1..33].try_into().expect("32 bytes"));
    if kind != entry.kind || hash != entry.hash {
        bail!("pack index points at a different record");
    }
    let size = u32::from_le_bytes(header[33..37].try_into().expect("four bytes")) as u64;
    let start = entry.offset + 37;
    let end = start
        .checked_add(size)
        .context("pack record offset overflow")?;
    Ok((start, end))
}

/// Identity of the pack file contents at the time an index was read.
///
/// A pack file is replaced as a whole - a repack publishes a pack and removes the
/// one it collects - so an index belongs to one version of one file. Comparing the
/// stamp is what makes the cache notice a replaced file instead of serving an index
/// of the file it replaced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PackStamp {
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
pub(super) fn pack_stamp(path: &Path) -> Result<Option<PackStamp>> {
    match fs::metadata(path) {
        Ok(metadata) => Ok(Some(PackStamp {
            len: metadata.len(),
            modified: metadata.modified().ok(),
        })),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("read {}", path.display())),
    }
}

/// The index of one pack, kept while something else still holds it.
///
/// An index holds the file it reads through, and open files are what a process runs out of:
/// `EMFILE` does not make one repository slower, it makes every lookup of every repository
/// fail. So an entry here keeps no file open of its own: it is a path, the stamp of the file
/// the index was read from, and a reference that holds nothing alive. What the process holds
/// open is what the sets below are holding ([`PACK_SETS`]), and that is where the bound is
/// ([`MAX_OPEN_PACK_FILES`]); a pack no set holds any more takes its open file with it when
/// the last holder drops the index, and the entry that named it dies with the next
/// insertion - which is also what keeps the paths a long running process has read from
/// adding up.
///
/// What the entry is for is the other direction: a set that is read again - its record set
/// changed, its directory moved, it was given up for the room and is being read back - reuses
/// the index of every pack whose file did not change in between, instead of parsing the
/// index of a record set that may hold a record per entry.
static PACK_CACHE: OnceLock<PackCache> = OnceLock::new();

/// The cache itself: a path, the stamp of the file's index, and the index while something
/// holds it ([`PACK_CACHE`]).
type PackCache = Mutex<HashMap<PathBuf, (PackStamp, Weak<PackIndex>)>>;

/// Scan a legacy pack once, recording record offsets but not payloads.
///
/// The pack occupies `start..end` of `file`: a pack is a file of its own, or a record
/// inside another one ([`PackKind::Pack`]), and the offsets recorded are the ones the
/// records have in `file` - so a record can be read back from wherever its pack is stored.
fn scan_legacy_index(
    file: &mut File,
    start: u64,
    end: u64,
    count: usize,
) -> Result<Vec<IndexEntry>> {
    // A record occupies at least its 37-byte header, so a count the region cannot
    // hold fails here instead of reserving memory for entries that cannot exist.
    if count as u64 > end.saturating_sub(start) / 37 {
        bail!(
            "pack record count {count} exceeds the {} record bytes",
            end.saturating_sub(start)
        );
    }
    let mut entries = Vec::with_capacity(count);
    let mut offset = start;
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
    if offset != end {
        bail!("pack has trailing bytes");
    }
    entries.sort_by_key(|entry| entry.key());
    Ok(entries)
}

/// Read the sorted tail index without touching record payloads.
///
/// The index belongs to the pack in `start..end` of `file`; what the footer and the entries
/// hold are offsets inside that pack, and what is recorded here are the offsets in `file`.
/// Returned with the index is where the record section it follows ends (the index offset in
/// `file`), which is what a walk of the records stops at.
fn read_indexed_index(
    file: &mut File,
    start: u64,
    end: u64,
    record_count: usize,
) -> Result<(u64, Vec<IndexEntry>)> {
    if end.saturating_sub(start) < (9 + INDEX_FOOTER_SIZE) as u64 {
        bail!("indexed pack is too short");
    }
    file.seek(SeekFrom::Start(end - INDEX_FOOTER_SIZE as u64))?;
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
        || start
            .checked_add(index_offset)
            .and_then(|begin| begin.checked_add(index_len as u64))
            .and_then(|index_end| index_end.checked_add(INDEX_FOOTER_SIZE as u64))
            != Some(end)
    {
        bail!("pack index bounds are inconsistent");
    }
    if count > record_count {
        bail!("pack index has more entries than records");
    }
    file.seek(SeekFrom::Start(start + index_offset))?;
    let mut bytes = vec![0u8; index_len];
    file.read_exact(&mut bytes)?;
    let mut entries = Vec::with_capacity(count);
    for entry in bytes.chunks_exact(INDEX_ENTRY_SIZE) {
        let entry = decode_index_entry(entry)?;
        if entry.offset < 9 || entry.offset >= index_offset {
            bail!("pack index entry offset is outside the record section");
        }
        entries.push(IndexEntry {
            offset: start + entry.offset,
            ..entry
        });
    }
    if entries.windows(2).any(|pair| pair[0].key() > pair[1].key()) {
        bail!("pack index is not sorted");
    }
    Ok((start + index_offset, entries))
}

/// The records of the pack in `start..end` of `file`, with the offsets they have there.
fn region_entries(file: &mut File, start: u64, end: u64) -> Result<Vec<IndexEntry>> {
    Ok(pack_region(file, start, end)?.entries)
}

/// What the pack in `start..end` of `file` says about its own records: where its record
/// section ends, how many records its header promises, and what its index names.
///
/// A v1 pack has no index, so what it names is what its record headers say
/// ([`scan_legacy_index`]); a v2 pack's index is a claim of its own, and whether it names the
/// records the section holds is a question [`check_records`] answers.
pub(super) struct PackRegion {
    /// Where the records end: the index offset of a v2 pack, the end of the region for a v1
    /// one.
    pub(super) records_end: u64,
    /// How many records the header promises.
    pub(super) count: usize,
    /// What the index names; for a v1 pack, the records the section holds.
    pub(super) entries: Vec<IndexEntry>,
}

pub(super) fn pack_region(file: &mut File, start: u64, end: u64) -> Result<PackRegion> {
    if end.saturating_sub(start) < 9 {
        bail!("pack is too short");
    }
    file.seek(SeekFrom::Start(start))?;
    let mut header = [0u8; 9];
    file.read_exact(&mut header)
        .context("read the pack header")?;
    if &header[..4] != PACK_MAGIC {
        bail!("invalid pack magic");
    }
    let count = u32::from_le_bytes(header[5..9].try_into().expect("four bytes")) as usize;
    let (records_end, entries) = match header[4] {
        PACK_VERSION => (end, scan_legacy_index(file, start + 9, end, count)?),
        PACK_INDEXED_VERSION => read_indexed_index(file, start, end, count)?,
        other => bail!("unsupported pack version {other}"),
    };
    Ok(PackRegion {
        records_end,
        count,
        entries,
    })
}

fn load_pack_index(path: &Path) -> Result<PackIndex> {
    let mut file = File::open(path)?;
    let len = file
        .metadata()
        .with_context(|| format!("read {}", path.display()))?
        .len();
    let entries = region_entries(&mut file, 0, len)?;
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
pub(super) fn load_stable_index(path: &Path) -> Result<Option<(PackStamp, PackIndex)>> {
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
    Err(anyhow::Error::new(KeptChanging {
        path: path.to_path_buf(),
    }))
}

/// The one failure of reading a pack's index that says nothing about the file's contents: it
/// kept changing while it was read, and no version of it was ever read whole.
///
/// The distinction matters to [`super::occupant`] and to a caller walking a listing of packs:
/// a file that changed under the read is one a concurrent repack or `name_pack` is replacing,
/// and its records are in whichever pack replaced it - not a file nothing can be served from,
/// and not a reason to fail a transfer. [`the_read_failed`] tells the other failures apart.
#[derive(Debug)]
pub(super) struct KeptChanging {
    path: PathBuf,
}

impl std::fmt::Display for KeptChanging {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "pack kept changing while being read: {}",
            self.path.display()
        )
    }
}

impl std::error::Error for KeptChanging {}

/// Whether a failed read of a pack's index failed to read the file at all.
///
/// An index that was read and does not describe a pack of this build - a magic, a version or
/// a bounds check that failed, or a record section that ends in the middle of a header - is a
/// file nothing can be served from ([`super::Occupant::Unreadable`]). What this answers for is
/// the other class: the file could not be opened or read (a permission, the process out of
/// file handles), or it kept changing under the read ([`KeptChanging`]). Nothing is known
/// about the records under such a file, so a publication must not take its name.
pub(super) fn the_read_failed(error: &anyhow::Error) -> bool {
    if error.downcast_ref::<KeptChanging>().is_some() {
        return true;
    }
    match error.root_cause().downcast_ref::<std::io::Error>() {
        // A truncated file is a shape this build can judge: what is there is not a whole pack.
        Some(io) => !matches!(
            io.kind(),
            std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::InvalidData
        ),
        None => false,
    }
}

/// The index of the pack at `path`, or `None` when that path names no file.
pub(super) fn pack_index(path: &Path) -> Result<Option<Arc<PackIndex>>> {
    let cache = PACK_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let Some(stamp) = pack_stamp(path)? else {
        return Ok(None);
    };
    {
        let cache = cache.lock().expect("pack cache poisoned");
        if let Some((cached, index)) = cache.get(path)
            && *cached == stamp
            && let Some(index) = index.upgrade()
        {
            return Ok(Some(index));
        }
    }
    let Some((stamp, index)) = load_stable_index(path)? else {
        return Ok(None);
    };
    let index = Arc::new(index);
    let mut cache = cache.lock().expect("pack cache poisoned");
    // An entry is a path, the stamp of the file the index was read from, and a reference
    // that holds nothing alive: what keeps a file open is a set holding the index
    // ([`PACK_SETS`]), so an entry whose index nobody holds is an entry that cannot be used
    // and whose file is already closed. It is dropped here, which is what keeps the paths a
    // long running process has read from adding up while it serves more repositories than it
    // keeps sets for. Callers that move a pack also drop its entry themselves
    // ([`invalidate_pack`]).
    cache.retain(|_, (_, cached)| cached.strong_count() > 0);
    cache.insert(path.to_path_buf(), (stamp, Arc::downgrade(&index)));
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
    // The set of packs the directory holds changed with it, so the entry that answers for
    // that directory goes too. What a reader of this process is shown is the set a lookup
    // reads back, and a pack this process moved or removed is one it does not have to ask
    // about: the record set's version says a set was changed ([`crate::records`]), and a
    // pass that renames a pack records no change - only its own directory's stamp moves.
    if let Some(packs) = path.parent() {
        forget_pack_set(packs);
    }
}

/// The paths the pack cache holds an index for, as a test reads it: the entries whose index
/// something still holds - the ones whose file is open.
#[cfg(test)]
pub(crate) fn cached_paths() -> Vec<PathBuf> {
    let Some(cache) = PACK_CACHE.get() else {
        return Vec::new();
    };
    cache
        .lock()
        .expect("pack cache poisoned")
        .iter()
        .filter(|(_, (_, cached))| cached.strong_count() > 0)
        .map(|(path, _)| path.clone())
        .collect()
}

/// The packs stored in one directory, and the state it was in when they were read.
///
/// Two states, because neither of them is enough on its own: the record set's version
/// ([`crate::records`]) is what every writer of this build moves when a pack arrives, is
/// replaced or goes, and the directory's stamp is what a writer that records no version
/// still changes.
pub(super) struct PackSet {
    pub(super) stamp: PackStamp,
    pub(super) version: crate::records::Version,
    pub(super) packs: Arc<Vec<Arc<PackIndex>>>,
    /// When this set was read, in the order the sets of this process were read: what says
    /// which one is given up first when the room below is needed.
    pub(super) read_at: usize,
}

/// The pack sets this process has read, one per directory of packs.
///
/// A lookup of one record walks the packs of its repository ([`hashes`], [`contains`],
/// [`find`]), and a transfer asks once per name it lists - so the walk may not begin with
/// reading the directory. What is cached here is the set of packs itself, and not only the
/// index of each one ([`PACK_CACHE`]): a lookup is then one read of the record set's
/// version and a binary search in each pack it holds, and the number of packs a lookup
/// searches is what [`crate::repo::MAX_PACKS`] bounds.
///
/// The record set's version is what says whether the set is still the one stored, because
/// every way a pack appears, is replaced or goes is part of an operation on the record set:
/// a publication and a collection pass record their change before the pack they write lands,
/// and a set read before a change is therefore never kept for the version after it. That is
/// the signal a set cannot be served stale across, and it is the one every writer of this
/// build moves.
///
/// The directory's stamp is compared as well. It is the weaker of the two - a size and a
/// modification time, and a filesystem's clock may put two changes in one tick - but it is
/// what a writer that records no version still moves: a pack put into the directory by
/// something this build did not run (an older binary, a collection pass of another version)
/// changes the directory the same way a publication does, and a rename onto a name that is
/// already there ([`crate::repo::Repository::publish_pack`], which is allowed to replace a
/// file that holds this very record set) is a change of the directory and not only of the
/// file. A writer that rewrote a pack in place would leave this cache holding an index of
/// the file it was before, which is why there is none: [`invalidate_pack`] is also what the
/// pass that moves or removes a pack calls, and it drops the entry of the directory it
/// changed.
///
/// A set holds the files its indices are open on, and `arche serve` answers for every
/// repository under its root: what a set costs belongs to the repository that was read and
/// not to the request that asked for it, so past the room of [`MAX_OPEN_PACK_FILES`] the
/// set read longest ago is given up ([`room_for_set`]).
static PACK_SETS: OnceLock<Mutex<HashMap<PathBuf, PackSet>>> = OnceLock::new();

fn pack_sets() -> &'static Mutex<HashMap<PathBuf, PackSet>> {
    PACK_SETS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// How many pack files this process keeps open through the sets above.
///
/// A set holds an index per pack, and an index holds the file it reads through, so what a
/// cache of sets costs is open files - and open files are what a process runs out of first:
/// `EMFILE` does not make one repository slower, it makes [`pack_index`] fail and every
/// lookup of every repository answer with an error, which on a server is every `GET
/// files/<record>` and every fetch. A count of sets is therefore not the bound: `64` sets of
/// [`crate::repo::MAX_PACKS`] packs is `2048` files, past the usual limit on its own, and it
/// grows with the repositories a server is root for rather than with what it is asked. This
/// is the count that is kept - one set can hold up to [`crate::repo::MAX_PACKS`] packs, so
/// the room is that many repositories' worth of a full set - and it is counted over what the
/// sets hold, so a repository whose packs directory holds more than this is answered without
/// being kept ([`room_for_set`]).
///
/// A set that is given up takes its indices with it, and an index is what holds the file
/// open: the file goes when the last holder drops it, which is also what the entries of
/// [`PACK_CACHE`] are (a reference that holds nothing alive). A set is an answer that can
/// always be read from the directory again, so what is given up is time, never an answer.
pub(super) const MAX_OPEN_PACK_FILES: usize = 256;

/// The order the sets of this process were last read in, for [`room_for_set`].
pub(super) static SET_READS: AtomicUsize = AtomicUsize::new(0);

/// Make room for a set of `packs` files, or answer `false` when it is more than the whole
/// room ([`MAX_OPEN_PACK_FILES`]) - a set that large cannot be kept without giving up every
/// other repository's.
///
/// What goes first is a set whose directory is gone: nothing asks for it again, and its
/// packs are files this process would hold open for a repository no request can reach. The
/// rest is given up oldest read first, so what a server keeps is the repositories it is
/// being asked about, whatever the size of the root.
pub(super) fn room_for_set(cache: &mut HashMap<PathBuf, PackSet>, packs: usize) -> bool {
    if packs > MAX_OPEN_PACK_FILES {
        return false;
    }
    while held_pack_files(cache) + packs > MAX_OPEN_PACK_FILES {
        let before = cache.len();
        cache.retain(|packs, _| packs.is_dir());
        if cache.len() != before {
            continue;
        }
        let oldest = cache
            .iter()
            .min_by_key(|(_, set)| set.read_at)
            .map(|(packs, _)| packs.clone());
        let Some(oldest) = oldest else {
            break;
        };
        cache.remove(&oldest);
    }
    true
}

/// How many pack files the sets of this process are holding open.
pub(super) fn held_pack_files(cache: &HashMap<PathBuf, PackSet>) -> usize {
    cache.values().map(|set| set.packs.len()).sum()
}

/// The packs of the `packs` directory of `dir`, read from it when they changed since they
/// were read.
///
/// `dir` is the directory of the record set the packs hold - the directory of the
/// repository - and not the packs directory itself: what confirms the set is the record
/// set's version, which is the file beside `packs` ([`crate::records::version`]).
pub(super) fn pack_set(dir: &Path) -> Result<Arc<Vec<Arc<PackIndex>>>> {
    let packs = dir.join("packs");
    let version = crate::records::version(dir);
    let Some(stamp) = pack_stamp(&packs)? else {
        // No directory of packs: this repository holds no pack at all, and a set left
        // for this path from when it did has nothing to answer with.
        forget_pack_set(&packs);
        return Ok(Arc::new(Vec::new()));
    };
    let cache = pack_sets();
    {
        let cache = cache.lock().expect("pack set cache poisoned");
        if let Some(set) = cache.get(&packs)
            && set.stamp == stamp
            && set.version == version
        {
            return Ok(Arc::clone(&set.packs));
        }
    }
    // The version and the stamp are taken before the directory is read, so a pack that
    // arrives while it is being read leaves a state that is not the one the next lookup
    // finds: the set a lookup answers from is one that did not change while it was read.
    let mut read = Vec::new();
    for entry in fs::read_dir(&packs)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        // A pack the pass collected between the listing and this read is `None`: its
        // records are in the pack that replaced it, which is the next entry.
        if let Some(index) = pack_index(&entry.path())? {
            read.push(index);
        }
    }
    #[cfg(test)]
    count_pack_set_read(&packs);
    let set = Arc::new(read);
    // A set read while the record set was moving is one that may hold what the operation
    // is publishing and may not, so it is served - what it names is what was there - but it
    // is not kept: the change the operation records names the record set it is producing,
    // not the one this set was read from. [`crate::listing`] drops an answer computed
    // while an operation runs for the same reason.
    //
    // The question is asked the way a listing asks it, through
    // [`crate::records::Version::settled`] and not through the count
    // [`crate::records::Version::moving`]
    // reads: a writer killed between counting itself and giving the count back leaves a
    // count that no operation holds, and one this repository's next write would only clear
    // if the repository wrote again. Read as "an operation is running" it would keep the
    // packs of a repository that only ever reads records from being kept at all - the
    // enumeration of `packs` this cache exists to spare, on every lookup - and no future
    // write of that repository is guaranteed to come.
    //
    // `settled` writes the version again when it clears such a count, so the version kept
    // is the one read after it: the one read into `after` still names the count that is
    // gone, and a set stored under it would be read again for nothing. A change recorded
    // in between - an operation that started - is one this set was not read at, and it is
    // not kept either.
    let after = crate::records::version(dir);
    let kept_for = (after == version && after.settled(dir))
        .then(|| crate::records::version(dir))
        .filter(|kept| kept.same_records_as(after) && !kept.moving());
    let mut cache = cache.lock().expect("pack set cache poisoned");
    // Whatever is stored for this directory is the set of a state that is not this one.
    cache.remove(&packs);
    if let Some(version) = kept_for
        && room_for_set(&mut cache, set.len())
    {
        cache.insert(
            packs,
            PackSet {
                stamp,
                version,
                packs: Arc::clone(&set),
                read_at: SET_READS.fetch_add(1, Ordering::Relaxed),
            },
        );
    }
    Ok(set)
}

/// Drop the set cached for `packs`, if one is.
fn forget_pack_set(packs: &Path) {
    if let Some(cache) = PACK_SETS.get() {
        cache.lock().expect("pack set cache poisoned").remove(packs);
    }
}

/// Ask the packs of `dir` for an answer, one pack at a time, until one has it.
pub(super) fn ask_the_packs_of<T>(
    dir: &Path,
    ask: impl Fn(&PackIndex) -> Result<Option<T>>,
) -> Result<Option<T>> {
    for index in pack_set(dir)?.iter() {
        if let Some(answer) = ask(index)? {
            return Ok(Some(answer));
        }
    }
    Ok(None)
}

/// How many times each directory of packs has been read, for the test that a lookup does
/// not begin with one.
#[cfg(test)]
pub(super) fn pack_set_reads(packs: &Path) -> usize {
    reads_of_pack_sets()
        .lock()
        .expect("pack set reads poisoned")
        .get(packs)
        .copied()
        .unwrap_or(0)
}

#[cfg(test)]
pub(super) fn count_pack_set_read(packs: &Path) {
    *reads_of_pack_sets()
        .lock()
        .expect("pack set reads poisoned")
        .entry(packs.to_path_buf())
        .or_default() += 1;
}

#[cfg(test)]
fn reads_of_pack_sets() -> &'static Mutex<HashMap<PathBuf, usize>> {
    static READS: OnceLock<Mutex<HashMap<PathBuf, usize>>> = OnceLock::new();
    READS.get_or_init(|| Mutex::new(HashMap::new()))
}
