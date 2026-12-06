use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};

use crate::commit::Commit;
use crate::data::{InputObject, OutputObject};
use crate::hash::{CommitHash, Hash32, ObjectHash, SymbolHash};
use crate::object::{Object, ObjectKind};
use crate::pack::PackKind;
use crate::records::Operation;
use crate::util::{fanout_path, list_files, write_atomic};

/// Magic of a loose object file. Pack readers do not add one per object.
pub(crate) const LOOSE_MAGIC: &[u8; 4] = b"DSO2";

/// Whether the record `hash` of `kind` is already stored in the record tree at `root`.
///
/// The loose file is only half of that answer: a record tree's ordinary state is the packed
/// one - every push, fetch and clone ends in a repack, which moves the loose files of the
/// three trees into a pack - so the files under `objects/`, `symbols/` and `commits/` are
/// empty for a repository that has been through a transfer. A writer that asks the loose
/// path alone answers "not here" for a record the repository holds, and re-publishes it: a
/// second copy beside the pack until the next repack, an fsync per record, and a change of
/// the record set's version each time, which drops every listing a client may be reading.
/// The pack is therefore asked as well - the same judgement
/// [`Repository::has_record`](crate::repo::Repository::has_record) makes, and the
/// read paths already fall back to the pack the same way.
///
/// What it answers is whether the name is taken, and not whether the record under it can be
/// served: a file that names a record without being it takes the name as well
/// ([`Repository::serves_record`](crate::repo::Repository::serves_record) is that judgement,
/// [`holds_the_record`] the same one for a caller that already has the bytes, and
/// [`check_record_content`] the one every arrival asks).
pub(crate) fn stored_record(root: &Path, kind: PackKind, hash: Hash32) -> Result<bool> {
    if fanout_path(root, hash).is_file() {
        return Ok(true);
    }
    let base = root.parent().context("record tree has no parent")?;
    crate::pack::contains(base, kind, hash)
}

/// How much of a record file is read at a time when it is checked in pieces
/// ([`serves_the_record`], [`holds_the_record`]): a record is bounded by the transfer limit, and a
/// check that read the whole of one into a buffer of its own would cost a copy of it per name.
const CHECK_BUFFER_BYTES: usize = 64 * 1024;

/// Whether the record tree at `root` serves the record `kind` stores under `hash`: the loose file
/// under that name when its bytes are the record the name spells, and otherwise the pack that holds
/// the name.
///
/// A pack answers out of its index, and that is an answer about the records because a pack is
/// published with every record of it checked against the name the index gives it
/// ([`crate::pack::check_records`]): what stands under a name a pack's index lists is the record
/// that name spells, not just the offset it is listed at.
///
/// This is the one judgement of "this repository can serve that record", and the callers differ only
/// in what they already hold: a writer that has the bytes in hand asks [`holds_the_record`] - the same
/// answer, without hashing a record it already has - and a reader that was told a name asks this one
/// ([`Repository::serves_record`](crate::repo::Repository::serves_record)). [`stored_record`] is the
/// weaker question "is the name taken", which is not the same thing: a loose file is written under its
/// final name, so a writer killed halfway, a copy interrupted and a file an older version wrote all
/// leave bytes on a name that are not the record there.
///
/// The loose file is read through the handle this check opens, and never opened a second time by its
/// path: a repack or a collection pass moves a record into a pack and unlinks the loose file, and a
/// second open would turn that ordinary state - "no loose file here, ask the pack" - into a failed
/// read, which a fetch asking about every name a listing gives would fail on. A symbol is held whole,
/// because its name is the hash of its text; the other two are hashed in pieces, so the check costs
/// one read of the record and not a copy of it.
pub(crate) fn serves_the_record(root: &Path, kind: PackKind, hash: Hash32) -> Result<bool> {
    let path = fanout_path(root, hash);
    match the_loose_file_answers(&path, kind, hash)? {
        Some(answer) => Ok(answer),
        None => {
            let base = root.parent().context("record tree has no parent")?;
            crate::pack::contains(base, kind, hash)
        }
    }
}

/// Whether the loose record `file` holds, at `path`, is the record `kind` stores under `hash`.
///
/// This is [`serves_the_record`] for a caller that has the one loose record open - a pass
/// copying it into a pack ([`crate::pack::PackWriter`]) - and it answers for the handle it was
/// given, not for the path again: the record can be unlinked while a pass moves it into a pack,
/// and the bytes of the file that was opened are still the bytes to copy. The check is one read
/// of the record and not a copy of it: an object and a commit are hashed a piece at a time,
/// while a symbol is held whole because its name is the hash of its text.
pub(crate) fn the_open_loose_record_serves(
    file: &mut fs::File,
    path: &Path,
    kind: PackKind,
    hash: Hash32,
) -> Result<bool> {
    the_open_loose_file_answers(file, path, kind, hash)
}

/// What the loose file at `path` says about the record `kind` stores under `hash`.
///
/// `None` is "there is no loose file there", `Some(true)` that the file is the record, and
/// `Some(false)` that bytes stand on the name which are not it.
fn the_loose_file_answers(path: &Path, kind: PackKind, hash: Hash32) -> Result<Option<bool>> {
    // A pack is stored under the name of the record set it holds and never in the fanout layout of a
    // record tree, so a pack name is judged by whether the file earns it
    // ([`crate::pack::occupant`]).
    if kind == PackKind::Pack {
        return match crate::pack::occupant(path, hash) {
            crate::pack::Occupant::Free => Ok(None),
            crate::pack::Occupant::Earns => Ok(Some(true)),
            // A file that is there and is not this record set does not serve it, and neither
            // does one this read could not judge ([`crate::pack::Occupant::Unknown`]): only a
            // file whose records earn this name is an answer that it is served.
            crate::pack::Occupant::AnotherSet
            | crate::pack::Occupant::Unreadable
            | crate::pack::Occupant::Unknown => Ok(Some(false)),
        };
    }
    let mut file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
    };
    Ok(Some(the_open_loose_file_answers(
        &mut file, path, kind, hash,
    )?))
}

/// [`the_loose_file_answers`] for a record the caller already has open.
fn the_open_loose_file_answers(
    file: &mut fs::File,
    path: &Path,
    kind: PackKind,
    hash: Hash32,
) -> Result<bool> {
    let answers = match kind {
        // A symbol's name is the hash of its text, so the text is read as text: bytes that are not
        // text are not the record the name stands for. The text comes out of the file this check
        // opened, not out of a second open of the path: a record that a pass moves into a pack
        // between the two is a record the pack holds, not a read that failed.
        PackKind::Symbol => match text_of_the_file(file, path)? {
            Some(text) => crate::symbol::SymbolStore::hash(&text).0 == hash,
            None => return Ok(false),
        },
        PackKind::Commit => sha256_of_the_rest(file, Sha256::new())? == hash,
        // An object's name is the hash of the kind, the version and the fields the record holds, in
        // the order [`object_record_name`] hashes them: the header is read first so the hash it is
        // checked against is the same one, in pieces and without the copy that function makes.
        PackKind::Object => {
            let mut header = [0u8; 6];
            if let Err(error) = file.read_exact(&mut header) {
                if error.kind() == std::io::ErrorKind::UnexpectedEof {
                    // Shorter than a record's header: not a record, whatever its name.
                    return Ok(false);
                }
                return Err(error).with_context(|| format!("read {}", path.display()));
            }
            if &header[..4] != LOOSE_MAGIC || ObjectKind::from_tag(header[5]).is_err() {
                return Ok(false);
            }
            let mut hasher = Sha256::new();
            hasher.update([header[5], header[4]]);
            sha256_of_the_rest(file, hasher)? == hash
        }
        // Handled above, before the file is opened: a pack is not a record of a record tree.
        PackKind::Pack => unreachable!("a pack is judged by the name it earns"),
    };
    Ok(answers)
}

/// The whole text of `file`, or `None` when its bytes are not text.
///
/// The handle is the one the caller opened, and it is what the text comes out of: the record can be
/// unlinked while a pass moves it into a pack, and the bytes of the file that was opened are still
/// the answer to "is this loose file the record" even then.
fn text_of_the_file(file: &mut fs::File, path: &Path) -> Result<Option<String>> {
    let mut text = String::new();
    match file.read_to_string(&mut text) {
        Ok(_) => Ok(Some(text)),
        // Bytes that are not text are not a record a symbol name stands for.
        Err(error) if error.kind() == std::io::ErrorKind::InvalidData => Ok(None),
        Err(error) => Err(error).with_context(|| format!("read {}", path.display())),
    }
}

/// The SHA-256 of what is left in `file`, read in pieces into `hasher`.
fn sha256_of_the_rest(file: &mut fs::File, mut hasher: Sha256) -> Result<Hash32> {
    let mut buffer = [0u8; CHECK_BUFFER_BYTES];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(Hash32::from_bytes(hasher.finalize().into()))
}

/// Check that `bytes` are the record `kind` stores under `hash`.
///
/// The record trees are content addressed, so the bytes of a record and the name
/// it is stored under have to agree. A record can arrive from another end - a
/// push bundle, a fetch from a server, a stdio transfer - and storing one whose
/// content its name does not describe replaces whatever this repository already
/// serves under that name with bytes nothing can read; the name is the only thing
/// that points at a record, so the damage shows up as "this object cannot be
/// decoded" with no trace of where it came from.
///
/// A pack is the one kind whose file name is not a hash of its current bytes - a pack a
/// version appended to keeps the name of the set it grew from, and a repack writes the
/// records of a set it already holds - so for a pack the check is that it is a pack at
/// all ([`crate::pack::check_file`]).
///
/// It is asked wherever "this repository holds that name" has to be "this repository can serve
/// that record": by the publication of an arrival ([`crate::repo::Repository::publish_incoming`],
/// [`crate::repo::Repository::adopt_record`]), by the check a ref update makes of the history it
/// names ([`crate::repo::Repository::verify_record`]), and it is what a transfer deciding whether it
/// already has a record was told about asks without the bytes in hand
/// ([`serves_the_record`](crate::repo::Repository::serves_record), which a fetch over the network
/// asks about every record a listing names).
pub fn check_record_content(kind: PackKind, hash: Hash32, bytes: &[u8]) -> Result<()> {
    match kind {
        PackKind::Object => {
            if object_record_name(bytes)?.0 != hash {
                bail!(
                    "object {} is not the content its name is the hash of",
                    hash.to_hex()
                );
            }
        }
        PackKind::Symbol => {
            let text = std::str::from_utf8(bytes).context("symbol is not UTF-8")?;
            if crate::symbol::SymbolStore::hash(text).0 != hash {
                bail!(
                    "symbol {} is not the text its name is the hash of",
                    hash.to_hex()
                );
            }
        }
        PackKind::Commit => {
            if Hash32::sha256(bytes) != hash {
                bail!(
                    "commit {} is not the content its name is the hash of",
                    hash.to_hex()
                );
            }
        }
        PackKind::Pack => {
            crate::pack::decode(bytes)
                .with_context(|| format!("pack {} does not decode", hash.to_hex()))?;
        }
    }
    Ok(())
}

/// Whether what the store holds under `hash` is these bytes: the record its name stands for, in
/// whichever of the two forms the record tree keeps it.
///
/// [`stored_record`] answers whether the name is taken, which is all a reader asking "is a record
/// of that name stored here" needs; a writer that would skip its work on that answer has to ask
/// more, because a name is taken by whatever file stands on it. A loose file is written under its
/// final name, so a writer killed halfway, a copy interrupted and a file an older version wrote can
/// all leave bytes that name a record they are not - and such a record cannot be read, is refused by
/// the history that names it ([`crate::repo::Repository::verify_record`]), and is kept by a
/// collection pass, because a live record names it. Writing the record is the one step that puts it
/// right ([`crate::repo::Repository::adopt_record`] repairs the same state when a checked copy
/// arrives from another end), so "the name is here" is not what makes a write a no-op: these bytes
/// are.
pub(crate) fn holds_the_record(
    root: &Path,
    kind: PackKind,
    hash: Hash32,
    bytes: &[u8],
) -> Result<bool> {
    let path = fanout_path(root, hash);
    match the_loose_file_is(&path, bytes)? {
        Some(answer) => Ok(answer),
        // A record a pack holds is a record the pack earns: the format of a record set is checked
        // whole when the pack is published ([`crate::pack::check_file`]), so there is no partly
        // written file to read here - either the set is in the pack or the name is not held there.
        None => {
            let base = root.parent().context("record tree has no parent")?;
            crate::pack::contains(base, kind, hash)
        }
    }
}

/// Whether the loose file at `path` is exactly `bytes`: `None` when there is no loose file there.
///
/// The bytes are already in hand ([`holds_the_record`]), so this compares them with the file instead of
/// reading the file into a second buffer of its own - the length first, then in pieces.
fn the_loose_file_is(path: &Path, bytes: &[u8]) -> Result<Option<bool>> {
    let mut file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
    };
    let length = file
        .metadata()
        .with_context(|| format!("read {}", path.display()))?
        .len();
    if length != bytes.len() as u64 {
        return Ok(Some(false));
    }
    let mut buffer = [0u8; CHECK_BUFFER_BYTES];
    let mut rest = bytes;
    while !rest.is_empty() {
        let take = rest.len().min(buffer.len());
        file.read_exact(&mut buffer[..take])
            .with_context(|| format!("read {}", path.display()))?;
        if buffer[..take] != rest[..take] {
            return Ok(Some(false));
        }
        rest = &rest[take..];
    }
    Ok(Some(true))
}

/// Storage for design objects and symbols.
pub trait Store {
    fn open_object(&self, hash: ObjectHash) -> Result<Box<dyn InputObject>>;

    fn create_object(&self, version: u8, kind: ObjectKind) -> Result<Box<dyn OutputObject + '_>>;

    fn read_symbol(&self, hash: SymbolHash) -> Result<String>;

    /// Return the symbol hash, or `SymbolHash::ZERO` when the text is absent.
    fn find_symbol(&self, text: &str) -> Result<SymbolHash>;

    fn intern_symbol(&self, text: &str) -> Result<SymbolHash>;
}

/// The name a loose object record's content hashes to.
///
/// A loose record is [`LOOSE_MAGIC`], the record version, the object kind and the
/// fields its codec writes; an object's name is the hash of the kind, the version
/// and those same fields. So a record is named after its content whichever record
/// version wrote it, and a name can be checked against the bytes it is stored
/// under.
///
/// That check is what keeps the record trees content addressed: a record that
/// arrives from another end is only stored once it hashes to the name it came in
/// under, so a transfer cannot replace a record this repository already serves
/// with bytes under the same name that no reader can open.
pub fn object_record_name(record: &[u8]) -> Result<ObjectHash> {
    if record.len() < 6 {
        bail!("object record is too short");
    }
    if &record[..4] != LOOSE_MAGIC {
        bail!("invalid loose object magic");
    }
    ObjectKind::from_tag(record[5])?;
    // The hash is taken over the kind, the version and the fields, while the record
    // stores the version before the kind - the same bytes in the order the codecs
    // write them, with the magic left out. Hashed in place: a record can be large,
    // and checking it must not cost a copy of it.
    let mut hasher = Sha256::new();
    hasher.update([record[5], record[4]]);
    hasher.update(&record[6..]);
    Ok(ObjectHash(Hash32::from_bytes(hasher.finalize().into())))
}

struct LooseInputObject {
    bytes: Vec<u8>,
    position: usize,
    version: u8,
    kind: ObjectKind,
}

impl LooseInputObject {
    fn from_record(bytes: Vec<u8>) -> Result<Self> {
        if bytes.len() < 6 {
            bail!("object record is too short");
        }
        if &bytes[..4] != LOOSE_MAGIC {
            bail!("invalid loose object magic");
        }
        let version = bytes[4];
        let kind = ObjectKind::from_tag(bytes[5])?;
        Ok(Self {
            bytes,
            position: 6,
            version,
            kind,
        })
    }

    fn from_payload(bytes: Vec<u8>) -> Result<Self> {
        if bytes.len() < 2 {
            bail!("packed object record is too short");
        }
        let version = bytes[0];
        let kind = ObjectKind::from_tag(bytes[1])?;
        Ok(Self {
            bytes,
            position: 2,
            version,
            kind,
        })
    }

    fn take(&mut self, len: usize) -> Result<&[u8]> {
        let end = self
            .position
            .checked_add(len)
            .context("object record length overflow")?;
        let bytes = self
            .bytes
            .get(self.position..end)
            .context("unexpected end of object record")?;
        self.position = end;
        Ok(bytes)
    }
}

impl InputObject for LooseInputObject {
    fn version(&self) -> u8 {
        self.version
    }

    fn kind(&self) -> ObjectKind {
        self.kind
    }

    fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.position)
    }

    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(
            self.take(2)?.try_into().expect("two bytes"),
        ))
    }

    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(
            self.take(4)?.try_into().expect("four bytes"),
        ))
    }

    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(
            self.take(8)?.try_into().expect("eight bytes"),
        ))
    }

    fn u128(&mut self) -> Result<u128> {
        Ok(u128::from_le_bytes(
            self.take(16)?.try_into().expect("sixteen bytes"),
        ))
    }

    fn i8(&mut self) -> Result<i8> {
        Ok(self.u8()? as i8)
    }

    fn i16(&mut self) -> Result<i16> {
        Ok(i16::from_le_bytes(
            self.take(2)?.try_into().expect("two bytes"),
        ))
    }

    fn i32(&mut self) -> Result<i32> {
        Ok(i32::from_le_bytes(
            self.take(4)?.try_into().expect("four bytes"),
        ))
    }

    fn i64(&mut self) -> Result<i64> {
        Ok(i64::from_le_bytes(
            self.take(8)?.try_into().expect("eight bytes"),
        ))
    }

    fn i128(&mut self) -> Result<i128> {
        Ok(i128::from_le_bytes(
            self.take(16)?.try_into().expect("sixteen bytes"),
        ))
    }

    fn f32(&mut self) -> Result<f32> {
        Ok(f32::from_le_bytes(
            self.take(4)?.try_into().expect("four bytes"),
        ))
    }

    fn f64(&mut self) -> Result<f64> {
        Ok(f64::from_le_bytes(
            self.take(8)?.try_into().expect("eight bytes"),
        ))
    }

    fn hash(&mut self) -> Result<Hash32> {
        Ok(Hash32::from_bytes(
            self.take(32)?.try_into().expect("thirty-two bytes"),
        ))
    }

    fn object(&mut self) -> Result<ObjectHash> {
        Ok(ObjectHash(self.hash()?))
    }

    fn symbol(&mut self) -> Result<SymbolHash> {
        Ok(SymbolHash(self.hash()?))
    }

    fn text(&mut self) -> Result<String> {
        let len = self.u32()? as usize;
        let bytes = self.take(len)?;
        Ok(std::str::from_utf8(bytes)?.to_owned())
    }

    fn objects(&mut self) -> Result<Vec<ObjectHash>> {
        let count = self.bounded_count(32)?;
        let mut values = Vec::with_capacity(count);
        for _ in 0..count {
            values.push(self.object()?);
        }
        Ok(values)
    }

    fn symbols(&mut self) -> Result<Vec<SymbolHash>> {
        let count = self.bounded_count(32)?;
        let mut values = Vec::with_capacity(count);
        for _ in 0..count {
            values.push(self.symbol()?);
        }
        Ok(values)
    }

    fn finish(&self) -> Result<()> {
        if self.position != self.bytes.len() {
            bail!("trailing bytes in object record");
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct LooseObjectStore {
    root: PathBuf,
    tmp: PathBuf,
    /// The record set this store writes into, and the change each write of it makes:
    /// see [`crate::records::Operation`].
    records: Arc<Operation>,
}

impl LooseObjectStore {
    pub fn new(root: PathBuf, tmp: PathBuf, records: Arc<Operation>) -> Self {
        Self { root, tmp, records }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn open(&self, hash: ObjectHash) -> Result<Box<dyn InputObject>> {
        let path = fanout_path(&self.root, hash.0);
        match fs::read(&path) {
            Ok(bytes) => Ok(Box::new(LooseInputObject::from_record(bytes)?)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let base = self.root.parent().context("object store has no parent")?;
                let payload = crate::pack::find(base, crate::pack::PackKind::Object, hash.0)?
                    .with_context(|| format!("object {} not found", hash.to_hex()))?;
                Ok(Box::new(LooseInputObject::from_payload(payload)?))
            }
            Err(error) => Err(error).with_context(|| format!("read object {}", hash.to_hex())),
        }
    }

    pub fn create(&self, version: u8, kind: ObjectKind) -> Box<dyn OutputObject + '_> {
        Box::new(LooseOutputObject {
            objects: self,
            version,
            kind,
            bytes: Vec::new(),
        })
    }

    pub fn all(&self, store: &dyn Store) -> Result<Vec<(ObjectHash, Object)>> {
        let mut objects = Vec::new();
        for path in list_files(&self.root)? {
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default();
            let Ok(hash) = ObjectHash::from_hex(name) else {
                continue;
            };
            let object = Object::load(store, hash)
                .with_context(|| format!("decode object file {}", path.display()))?;
            objects.push((hash, object));
        }
        objects.sort_by_key(|(hash, _)| *hash);
        Ok(objects)
    }

    fn write_record(&self, hash: ObjectHash, bytes: &[u8]) -> Result<()> {
        let path = fanout_path(&self.root, hash.0);
        // A record is content addressed, so a name the repository already holds these bytes under -
        // loose or in a pack - is a write of nothing: what publishing it would cost is a second fsync
        // of the same bytes, a loose copy beside the pack it is in, and a change of the version every
        // listing is keyed on, which is what makes re-saving an unchanged object
        // ([`crate::object::repo::Repository::save_object`]) a no-op here.
        //
        // The bytes are what is asked, and not the name ([`holds_the_record`]): a file that names
        // this object without being it is a record this repository cannot serve, and this write is
        // the one step that repairs it.
        if holds_the_record(&self.root, PackKind::Object, hash.0, bytes)? {
            return Ok(());
        }
        // A record the store gains is a change of the record set a listing is computed
        // from ([`crate::records`]): the directory it lands in already existed in most
        // cases, so nothing else about the repository says so. The operation the write
        // belongs to records one change for all of its records.
        self.records
            .writing(|| write_atomic(&path, bytes, &self.tmp))
    }
}

struct LooseOutputObject<'a> {
    objects: &'a LooseObjectStore,
    version: u8,
    kind: ObjectKind,
    bytes: Vec<u8>,
}

impl OutputObject for LooseOutputObject<'_> {
    fn version(&self) -> u8 {
        self.version
    }

    fn kind(&self) -> ObjectKind {
        self.kind
    }

    fn u8(&mut self, value: u8) {
        self.bytes.push(value);
    }

    fn u16(&mut self, value: u16) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    fn u32(&mut self, value: u32) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    fn u64(&mut self, value: u64) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    fn u128(&mut self, value: u128) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    fn i8(&mut self, value: i8) {
        self.u8(value as u8);
    }

    fn i16(&mut self, value: i16) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    fn i32(&mut self, value: i32) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    fn i64(&mut self, value: i64) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    fn i128(&mut self, value: i128) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    fn f32(&mut self, value: f32) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    fn f64(&mut self, value: f64) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    fn hash(&mut self, value: Hash32) {
        self.bytes.extend_from_slice(value.as_bytes());
    }

    fn object(&mut self, value: ObjectHash) {
        self.hash(value.0);
    }

    fn symbol(&mut self, value: SymbolHash) {
        self.hash(value.0);
    }

    fn text(&mut self, value: &str) {
        self.u32(value.len() as u32);
        self.bytes.extend_from_slice(value.as_bytes());
    }

    fn objects(&mut self, values: &[ObjectHash]) {
        self.u32(values.len() as u32);
        for value in values {
            self.object(*value);
        }
    }

    fn symbols(&mut self, values: &[SymbolHash]) {
        self.u32(values.len() as u32);
        for value in values {
            self.symbol(*value);
        }
    }

    fn commit(self: Box<Self>) -> Result<ObjectHash> {
        let mut record = Vec::with_capacity(6 + self.bytes.len());
        record.extend_from_slice(LOOSE_MAGIC);
        record.push(self.version);
        record.push(self.kind.tag());
        record.extend_from_slice(&self.bytes);
        // The name is the hash of the bytes that were just written, not an answer handed in
        // by the codec: a record is content addressed, and a second name computation beside
        // the field list of `save` is a way for the two to disagree without any error.
        let hash = object_record_name(&record)?;
        self.objects.write_record(hash, &record)?;
        Ok(hash)
    }
}

#[derive(Debug, Clone)]
pub struct CommitStore {
    root: PathBuf,
    tmp: PathBuf,
    /// The record set this store writes into: see [`LooseObjectStore`].
    records: Arc<Operation>,
}

impl CommitStore {
    pub fn new(root: PathBuf, tmp: PathBuf, records: Arc<Operation>) -> Self {
        Self { root, tmp, records }
    }

    pub fn write(&self, commit: &Commit) -> Result<CommitHash> {
        let bytes = commit.encode();
        let hash = CommitHash(Hash32::sha256(&bytes));
        let path = fanout_path(&self.root, hash.0);
        // A commit is content addressed like every other record: a name the repository already
        // holds these bytes under - loose or in a pack - is a write of nothing, and rewriting it
        // would be a change of the record set that publishes nothing. A commit the store gains is
        // one a listing has to see, and the operation that writes it records that once for all of
        // its records ([`crate::records::Operation`]).
        //
        // The bytes are what is asked, and not the name ([`holds_the_record`]): a file that names
        // this commit without being it is a commit no ref update can accept, and this write is the
        // one step that repairs it.
        if !holds_the_record(&self.root, PackKind::Commit, hash.0, &bytes)? {
            self.records
                .writing(|| write_atomic(&path, &bytes, &self.tmp))?;
        }
        Ok(hash)
    }

    pub fn read(&self, hash: CommitHash) -> Result<Commit> {
        let path = fanout_path(&self.root, hash.0);
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let base = self.root.parent().context("commit store has no parent")?;
                crate::pack::find(base, crate::pack::PackKind::Commit, hash.0)?
                    .with_context(|| format!("commit {} not found", hash.to_hex()))?
            }
            Err(error) => {
                return Err(error).with_context(|| format!("read commit {}", hash.to_hex()));
            }
        };
        let commit =
            Commit::decode(&bytes).with_context(|| format!("decode commit {}", hash.to_hex()))?;
        Ok(commit)
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    fn record_with_count(count: u32) -> LooseInputObject {
        let mut record = LOOSE_MAGIC.to_vec();
        record.push(1);
        record.push(ObjectKind::Root.tag());
        record.extend_from_slice(&count.to_le_bytes());
        record.extend_from_slice(Hash32::sha256(b"only").as_bytes());
        LooseInputObject::from_record(record).unwrap()
    }

    /// The answer about a loose file is read through the handle the check opened. A repack or a
    /// collection pass moves a record into a pack and unlinks the loose file, and a check that
    /// opened the path a second time would report that ordinary state - the record is in the pack
    /// now - as a read that failed.
    #[test]
    fn a_loose_file_answers_through_the_handle_it_was_opened_with() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("symbol");
        fs::write(&path, "fornax:demo").unwrap();
        let mut file = fs::File::open(&path).unwrap();
        fs::remove_file(&path).unwrap();
        assert_eq!(
            text_of_the_file(&mut file, &path).unwrap().as_deref(),
            Some("fornax:demo")
        );
    }

    /// An object record is content that arrives from other repositories, so a count it
    /// cannot hold has to fail the read instead of reserving memory for
    /// elements that cannot exist.
    #[test]
    fn object_list_rejects_a_count_beyond_the_remaining_bytes() {
        let mut input = record_with_count(u32::MAX);
        let error = input.objects().unwrap_err();
        assert!(error.to_string().contains("exceeds"), "{error}");
    }

    #[test]
    fn symbol_list_rejects_a_count_beyond_the_remaining_bytes() {
        let mut input = record_with_count(u32::MAX);
        let error = input.symbols().unwrap_err();
        assert!(error.to_string().contains("exceeds"), "{error}");
    }

    #[test]
    fn object_list_reads_a_count_that_fits() {
        let mut input = record_with_count(1);
        assert_eq!(
            input.objects().unwrap(),
            vec![ObjectHash(Hash32::sha256(b"only"))]
        );
    }

    /// A packed record is a record the store holds. After a repack the tree of loose files
    /// is empty and the pack is the whole of the store, so a write of a record the pack
    /// carries publishes nothing: no loose copy beside the pack, no fsync of it, and no
    /// change of the version every listing is keyed on.
    #[test]
    fn a_commit_a_pack_holds_is_not_written_again() {
        let temp = TempDir::new().unwrap();
        let dir = temp.path().join("repository");
        fs::create_dir_all(dir.join("commits")).unwrap();
        fs::create_dir_all(dir.join("packs")).unwrap();

        let commit = Commit {
            parent: None,
            root: ObjectHash(Hash32::sha256(b"root")),
            message: "packed".to_owned(),
            author: "tester".to_owned(),
            timestamp: 7,
            objects: Vec::new(),
        };
        let bytes = commit.encode();
        let hash = CommitHash(Hash32::sha256(&bytes));
        let packed = [crate::pack::PackRecord {
            kind: PackKind::Commit,
            hash: hash.0,
            payload: bytes,
        }];
        fs::write(
            dir.join("packs").join("packed.pack"),
            crate::pack::encode_indexed(&packed),
        )
        .unwrap();
        assert!(
            crate::pack::contains(&dir, PackKind::Commit, hash.0).unwrap(),
            "the pack does not carry the commit this case is about"
        );

        let records = Arc::new(Operation::new(&dir));
        let store = CommitStore::new(dir.join("commits"), dir.join("tmp"), records);
        assert_eq!(store.write(&commit).unwrap(), hash);
        assert!(
            !fanout_path(&dir.join("commits"), hash.0).is_file(),
            "a commit the pack holds was written again as a loose file"
        );
        assert_eq!(
            crate::records::version(&dir).changes(),
            0,
            "a commit the pack holds was published as a change of the record set"
        );
    }
}
