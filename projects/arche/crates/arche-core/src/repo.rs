use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::{self, File};
use std::io::Read;
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde_json::Value;

/// The read-only source Git checkout this repository can carry.
///
/// A subsystem of its own - it runs `git`, manages the worktree and turns a Git
/// tree into objects - kept out of this file so the repository's own rules (records,
/// snapshots, refs, collection) can be read without it. It is declared here, as a
/// child of this module, because it writes objects through the store and reads the
/// object fields the object graph keeps private.
mod source_git;

use crate::ancestry::{Ancestry, ChainError, Repeat};
use crate::comment::{Comment, CommentFilter, CommentStore};
use crate::commit::Commit;
use crate::data::{InputObject, OutputObject};
use crate::hash::{CommitHash, GitCommit, Hash32, ObjectHash, SymbolHash};
use crate::listing::relative_record;
use crate::object::{
    Concept, ConceptDirectory, DocumentList, DocumentMermaid, DocumentParagraphList,
    InteractionDialogData, InteractionElement, InteractionElementCommon, InteractionElementData,
    InteractionElementKind, InteractionFlow, InteractionFlowDirectory, InteractionFlowRoot,
    InteractionRoot, InteractionSystem, InteractionSystemRoot, InteractionTooltipData, Object,
    ObjectKind, ObjectList, ParagraphList, RequirementFunction, RequirementModule, RequirementRoot,
    RequirementStory, RequirementSystem, RequirementUser, Root, TechnicalClass, TechnicalEnum,
    TechnicalFunction, TechnicalInterface, TechnicalLayer, TechnicalMethod, TechnicalMixin,
    TechnicalNamespace, TechnicalRoot, TechnicalStruct, TechnicalSystem, Topic, TopicList,
};
use crate::pack::PackKind;
use crate::property::{PropertyAccess, PropertyValue, ValueKind};
use crate::protocol::{
    read_ref_file, read_ref_file_if_present, refs_under, valid_record_path, valid_ref_name,
    validate_branch_name, write_head_file, write_ref_file,
};
use crate::records;
use crate::refs::StringRefList;
use crate::snapshot::{SharedSnapshotEntries, Snapshot, SnapshotCache, SnapshotEdit, SnapshotName};
use crate::source::SourceSpan;
use crate::store::{CommitStore, LooseObjectStore, Store, check_record_content};
use crate::symbol::SymbolStore;
use crate::util::{FileLock, Lease, list_files, lock_file, lock_path, write_atomic};

/// The kind of session a staging area in `incoming/` belongs to.
///
/// Both prefixes and the rules that decide whether an area still has an owner live
/// with the lock and the lease they are made of ([`crate::maintenance`]); they are
/// named here because a caller of this crate reaches them through the repository's
/// module, as it always has.
pub use crate::maintenance::{PUSH_SESSION_PREFIX, TRANSFER_SESSION_PREFIX};

/// How many pack files a repository may hold before a repack folds them into one.
///
/// What a transfer publishes is a pack of its own (see
/// [`Repository::pack_arrivals`]), so without a bound every push, fetch and clone would
/// leave one more file behind, and every lookup - which asks each pack in turn - would
/// read one more index per file. Folding the set back into a single pack costs a write
/// of the whole record set, so it is done once every `MAX_PACKS` passes rather than on
/// each of them: the write side of a push then costs about its own difference plus, once
/// in a while, the record set it was added to. The limit is where a push's share of that
/// fold stays an order of magnitude under the set itself while the walk a lookup makes
/// stays a handful of binary searches.
pub const MAX_PACKS: usize = 32;

/// How much of a loose record is read at a time.
///
/// A record is answered by a request, and what one request holds of it while it reads is this
/// piece and the answer it is building - never the whole file on top of the answer, which for
/// a record a listing named as a pack is a record set ([`Repository::read_record`]).
const LOOSE_PIECE: usize = 64 * 1024;

/// Which format a repacking pass writes its pack in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Format {
    /// The indexed v2 pack, which a current server and client read: what
    /// `arche repack` asks for.
    Indexed,
    /// The legacy v1 pack, which a server binary that cannot read the indexed one
    /// still reads: what `arche repack --legacy` asks for.
    Legacy,
    /// The format the packs already there are in. What a transport asks for, because
    /// the format belongs to the repository and not to the pass: `arche repack
    /// --legacy` prepares a whole repository for a server that cannot read the
    /// indexed pack, and a push or fetch that wrote the arrival in the current format
    /// would take that preparation away again - while the peer is told the transfer
    /// succeeded and nothing says the repository is no longer one that server can
    /// read ([`Repository::gc`] keeps the format of the packs it rewrites for the
    /// same reason).
    Unchanged,
}

/// What a repacking pass is asked to do with the packs it finds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Packing {
    /// Publish what is loose as a pack of its own, and leave the packs already there
    /// alone. What a transport asks for once it has moved records in: its cost is
    /// the size of what arrived, not the size of the repository.
    Arrivals,
    /// Fold every pack and every loose record into one pack, in the format the pass
    /// asks for. What `arche repack` asks for, and what a repository whose pack set
    /// grew past [`MAX_PACKS`], or whose format has to change, is given.
    OnePack,
}

/// One staged record, as publishing it takes it.
///
/// The file that arrived is published under the name its content earns; a pack that
/// arrived in the other format is written again in the repository's while it is
/// published, so what a repository holds is one format ([`crate::pack::write_in_format`]).
struct Landing {
    /// The staged file.
    path: PathBuf,
    /// The name under the record trees it lands under.
    target: PathBuf,
    /// Whether `path` has to be written again in the repository's pack format instead of
    /// being renamed as it arrived.
    convert: bool,
}

/// How many commits one walk of a history may visit.
///
/// A parent chain is a straight line, so the commits a single request can make a
/// server read is bounded by how deep the history it walks is - and the other end
/// controls what it uploads. The limit keeps every walk bounded regardless of what
/// that other end sent, and every walk treats reaching it as a refusal, because
/// what each of them answers is a statement about a whole chain:
/// [`Repository::is_ancestor`], [`Repository::common_ancestor`] and
/// [`Repository::log`] refuse it, and so does [`Repository::check_ref_target`] - an
/// update that would leave part of its history unchecked is refused rather than
/// accepted, since a ref may only move onto what this repository can serve. The
/// client's own chain check, which decides whether a branch needs a transfer,
/// answers the same way and is bounded by the same number.
///
/// The number counts one chain, never the commits a repository holds: a repository
/// with many branches has as many commits as their histories add up to, and a bound
/// over that total refuses a pass in a repository that is simply long-lived.
pub const MAX_ANCESTRY_DEPTH: usize = 100_000;

/// Turn a walk's refusal into the answer a ref update gives.
///
/// A ref may only move onto a history this repository can serve, so a chain that
/// loops or is longer than [`MAX_ANCESTRY_DEPTH`] is refused with the ref and the
/// commit it was asked to name - the same failure [`Repository::check_ref_target`]
/// documents - rather than the generic wording of the walk itself.
fn ref_target_refusal(name: &str, new: CommitHash, error: anyhow::Error) -> anyhow::Error {
    match error.downcast_ref::<ChainError>() {
        Some(ChainError::Loop(hash)) => anyhow::anyhow!(
            "ref {name} names commit {} whose history loops back to {}",
            new.to_hex(),
            hash.to_hex()
        ),
        Some(ChainError::Depth) => anyhow::anyhow!(
            "ref {name} names commit {} whose history is deeper than {MAX_ANCESTRY_DEPTH} commits and does not reach the commit the update was based on",
            new.to_hex()
        ),
        None => error,
    }
}

/// The records one ref check has already read back.
///
/// Object and symbol records are addressed by the hash of their content, so a name
/// that showed up once is the same record wherever it appears: a walk over a
/// history checks each of them once, however many commits share it. See
/// [`Repository::verify_record`].
#[derive(Default)]
struct VerifiedRecords {
    objects: HashSet<Hash32>,
    symbols: HashSet<Hash32>,
}

impl VerifiedRecords {
    /// Remember that `hash` of `kind` is checked; `false` when it already was.
    fn insert(&mut self, kind: PackKind, hash: Hash32) -> bool {
        match kind {
            PackKind::Object => self.objects.insert(hash),
            PackKind::Symbol => self.symbols.insert(hash),
            // A commit is read on the walk itself, and a pack is not a record of a
            // snapshot; neither is a snapshot record that repeats.
            PackKind::Commit | PackKind::Pack => true,
        }
    }
}

/// Where the chain of served commits goes from one name
/// ([`Repository::served_commits`]).
enum ServedStep {
    /// This repository does not serve this commit: its record is missing, cut short, or not
    /// the commit its own name spells. Nothing here may say where the chain goes from it,
    /// because the only thing that would say so - the record - is not this commit's.
    NotServed,
    /// This commit is served, and this is where its record says the chain goes (`None` at the
    /// root of the chain).
    Served(Option<CommitHash>),
}

/// Where a new code type goes: the object list it is appended to and the fields that name it in
/// its record. A struct and not a tuple because two of the five fields have the same type and
/// the rest read alike at a call site: swapped positions would compile and only show up as a
/// type in the wrong list or a child under the wrong owner.
struct CodeTypeOwner {
    /// qname of the object that owns the list: the parent, or the namespace when the type has
    /// no parent.
    owner_qname: String,
    /// The list field of the owner's record the new type is appended to.
    field: &'static str,
    /// SymbolHash of the parent object; `SymbolHash::ZERO` when the owner is a namespace.
    parent: SymbolHash,
    /// SymbolHash of the namespace object; `SymbolHash::ZERO` when the owner is a parent.
    namespace: SymbolHash,
    /// The qname the new type's object is stored and listed under.
    qname_text: String,
}

/// What a caller hands to [`Repository::write_snapshot`].
///
/// A snapshot file is one table, and the two ways of producing a new one have to
/// stay distinguishable at the call site: an [`SnapshotEdit`] is the table a
/// read-modify-write built under the file's publish lock, while a plain
/// [`Snapshot`] replaces the file.
enum SnapshotPublish<'a> {
    Replace(&'a Snapshot),
    Update(&'a SnapshotEdit),
}

impl<'a> From<&'a Snapshot> for SnapshotPublish<'a> {
    fn from(snapshot: &'a Snapshot) -> Self {
        Self::Replace(snapshot)
    }
}

impl<'a> From<&'a SnapshotEdit> for SnapshotPublish<'a> {
    fn from(edit: &'a SnapshotEdit) -> Self {
        Self::Update(edit)
    }
}

/// One snapshot table opened for editing by one repository operation.
///
/// The edit is the operation: it holds the table's publish lock ([`SnapshotEdit`])
/// and the operation's own guard ([`WriteGuard`]) from the moment it starts changing
/// things until it publishes the table. Both are needed: the table lock makes the
/// entries of one operation reach the file together, and the guard covers what the table
/// cannot - the objects, commits and records the operation saved *before* it publishes the
/// entries that point at them, which `gc` would otherwise collect as unreferenced, and the
/// one change of the record set those objects make.
///
/// The table is read and written through [`Deref`]/[`DerefMut`], so an operation
/// keeps using its edit like a [`Snapshot`]; publishing it goes through
/// [`Repository::write_snapshot`], which is the last step of the operation.
struct RepositoryEdit {
    edit: SnapshotEdit,
    /// Held until the edit is published or dropped, see [`Repository::write_guard`].
    _write: WriteGuard,
}

impl Deref for RepositoryEdit {
    type Target = Snapshot;

    fn deref(&self) -> &Snapshot {
        &self.edit
    }
}

impl DerefMut for RepositoryEdit {
    fn deref_mut(&mut self) -> &mut Snapshot {
        &mut self.edit
    }
}

impl<'a> From<&'a RepositoryEdit> for SnapshotPublish<'a> {
    fn from(opened: &'a RepositoryEdit) -> Self {
        Self::Update(&opened.edit)
    }
}

fn is_assignable(object: &Object) -> bool {
    matches!(
        object,
        Object::TechnicalClass(_)
            | Object::TechnicalStruct(_)
            | Object::TechnicalEnum(_)
            | Object::TechnicalInterface(_)
            | Object::TechnicalFunction(_)
            | Object::TechnicalMixin(_)
    )
}

fn requires_design(object: &Object) -> bool {
    matches!(
        object,
        Object::TechnicalSystem(_)
            | Object::TechnicalModule(_)
            | Object::TechnicalLayer(_)
            | Object::TechnicalDirectory(_)
            | Object::TechnicalFile(_)
            | Object::TechnicalNamespace(_)
            | Object::TechnicalClass(_)
            | Object::TechnicalStruct(_)
            | Object::TechnicalEnum(_)
            | Object::TechnicalInterface(_)
            | Object::TechnicalMixin(_)
            | Object::TechnicalFunction(_)
            | Object::TechnicalMethod(_)
    )
}

/// The fixed objects that make up the interaction space skeleton.
struct InteractionSkeleton {
    system_qname: SymbolHash,
    system_hash: ObjectHash,
    flow_qname: SymbolHash,
    flow_hash: ObjectHash,
    interaction_qname: SymbolHash,
    interaction_hash: ObjectHash,
}

/// Where each record of a pass is, by name.
///
/// A pass that rewrites the record set - folding the packs, or keeping part of them - needs
/// the set and not the records: what it holds per record is where its bytes are, and it
/// reads them one at a time while it writes the pack that holds them
/// ([`crate::pack::PackWriter`]). So the cost of such a pass is the name of the record set
/// and its index, rather than the bytes the set is made of.
type RecordPlaces = HashMap<(PackKind, Hash32), crate::pack::RecordPlace>;

pub const ARCHE_DIR: &str = ".arche";

/// The branch a repository is bootstrapped on: `refs/heads/{DEFAULT_BRANCH}` is what
/// [`Repository::init`] points `HEAD` at, and what the server protects by default.
///
/// It is named here as well because it is the answer to a question that is asked outside
/// this crate: a clone that is not told which branch to build around builds around this one
/// when the other end has it.
pub const DEFAULT_BRANCH: &str = "main";

static WORKTREE_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone)]
pub struct Repository {
    root: PathBuf,
    dir: PathBuf,
    tmp: PathBuf,
    source_url: Option<String>,
    remote_url: Option<String>,
    symbols: SymbolStore,
    objects: LooseObjectStore,
    commits: CommitStore,
    /// The change each operation makes to the record set these stores write into.
    ///
    /// Every operation of this repository records one change through it, before its first
    /// record lands and with the record set's lease held until it ends, so a listing
    /// computed before the operation is stale from its first record and one computed in
    /// between is not kept: see [`crate::records::Operation`] and [`WriteGuard`].
    records: Arc<records::Operation>,
    comments: CommentStore,
    /// Decoded snapshot files, keyed by the file they came from.
    ///
    /// Every qname lookup, listing and validation pass used to read and decode
    /// the snapshot file again, so resolving `n` references in a repository
    /// with `n` objects cost quadratic I/O and decoding. The cache lives in
    /// [`crate::snapshot`], next to the file format it validates against.
    snapshots: SnapshotCache,
    /// The use of the `.arche` this value works in, held until the last clone of this value is
    /// dropped.
    ///
    /// A command that opens a repository is a somebody in the evidence a clone's rerun reads before
    /// it takes a directory back, and the two leases do not say so: this is what keeps a rerun from
    /// emptying the directory a running command is working in
    /// ([`crate::util::UseOfADirectory`]). Nothing a build makes has one - an initialisation
    /// and a clone hold their own leases for as long as they build - so it is `None` there.
    _use_of_the_directory: Option<Arc<crate::util::UseOfADirectory>>,
}

/// The `.arche` an initialisation was asked for is already there.
///
/// This is the one failure of [`Repository::init_with_source`] that belongs to the request
/// rather than to the machine it ran on: a directory that already holds a repository, a
/// claim another initialisation is filling right now, and a `.arche` that is not a directory
/// at all are all `Ok(None)` from [`Repository::init_claiming`], and to a caller they are the
/// same answer - this name is taken and this call may not fill it.
///
/// It is a type because a caller that answers requests has to tell that answer apart from
/// the rest: `arche serve` answers `POST /repos` from it, and "the name is taken" is the
/// request's answer (`409 Conflict`) while a directory that cannot be created, a skeleton
/// that cannot be written or a claim that cannot be asked about are the server's (`500`) -
/// the same split `ProtectedBranch` and `TooManySessions` give the push and session routes.
/// The message is the one `arche init` has always printed, so nothing a caller reads changes.
#[derive(Debug)]
pub struct AlreadyExists {
    /// The `.arche` directory the caller asked for.
    dir: PathBuf,
}

impl AlreadyExists {
    /// The `.arche` directory the request could not have.
    pub fn dir(&self) -> &Path {
        &self.dir
    }
}

impl std::fmt::Display for AlreadyExists {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{} already exists", self.dir.display())
    }
}

impl std::error::Error for AlreadyExists {}

/// There is no repository at the path this call was given.
///
/// It is the one failure of [`Repository::open`] that is the caller's rather than this
/// machine's: the `.arche` is not there at all - a name that names no repository, the remote
/// of a client that spelled it wrong - or it is the claim a killed `arche init` / `arche
/// clone` left, which the next run of that command fills. Both are answered as "no repository
/// under this name" by a caller that serves requests: there is nothing of this repository to
/// read, and the client's next step is to look at the name it used, or to run the
/// initialisation again.
///
/// It is a type because a caller that answers requests has to tell that answer apart from the
/// rest: a `.arche` that is there and cannot be read - a journal that cannot be replayed, a
/// table that cannot be written, a directory the process may not use - is this server failing
/// to do what the request asked for (`500`), while "this name names no repository" is the
/// request's own answer (`404`, the status a name no record is stored under gets). The split is
/// by type, not by message, like [`AlreadyExists`], so that a configured remote that points at
/// a misspelt repository is not reported as a broken server.
#[derive(Debug)]
pub struct NoSuchRepository {
    /// The root the caller asked about.
    root: PathBuf,
    /// Whether the directory is the claim of an initialisation that never finished, which
    /// the message says because the client's next step is to run it again.
    unfinished: bool,
}

impl NoSuchRepository {
    /// The root the caller asked about.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Whether the `.arche` there is an initialisation that never finished.
    pub fn is_unfinished_initialisation(&self) -> bool {
        self.unfinished
    }
}

impl std::fmt::Display for NoSuchRepository {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.unfinished {
            write!(
                formatter,
                "{} holds an initialisation that never finished; run arche init or arche clone \
                 there again",
                self.root.display()
            )
        } else {
            write!(
                formatter,
                "{} is not an Arche repository",
                self.root.display()
            )
        }
    }
}

impl std::error::Error for NoSuchRepository {}

/// How a documented field of a design object is represented.
///
/// This is the vocabulary of the field table in this module (`doc_field_kind`): a caller that
/// reads or writes one documented field asks which kind it is, and then uses the matching
/// representation. Every kind but [`DocFieldKind::TopicList`] is a child document object: the
/// owner keeps the hash of that object in the field, and the document object carries the
/// content. A topic list is written inline on the owner and has no document object at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocFieldKind {
    /// One text block: the field is an `ObjectHash` pointing at a `DocumentText` child (for
    /// example `position`), created by `set_document_text`. It is not scalar text on the owner.
    Text,
    /// An ordered list of text items: the field points at a `DocumentList` whose items are
    /// `DocumentText` children.
    List,
    /// An ordered list of document blocks: the field points at a `DocumentParagraphList` whose
    /// items are text paragraphs (`DocumentText`) and the `DocumentTopic`, `DocumentCode`,
    /// `DocumentHtml` and `DocumentImage` blocks (for example `narrative`; an older record can
    /// still hold a `DocumentList` as an item).
    ParagraphList,
    /// An inline `TopicList` on the object itself: titled sections, each with a paragraph body
    /// and an optional image (for example `usage`). It has no document container, which is why
    /// this kind cannot be written through the document-container path.
    TopicList,
    /// A `DocumentMermaid` diagram. No field of the current table has this kind; the variant is
    /// part of the vocabulary the table is written in.
    Mermaid,
}

#[derive(Debug, Clone, Copy)]
enum ListField {
    Users,
    Stories,
    Systems,
    Modules,
    Functions,
}

impl ListField {
    fn name(self) -> &'static str {
        match self {
            Self::Users => "user",
            Self::Stories => "story",
            Self::Systems => "system",
            Self::Modules => "modules",
            Self::Functions => "functions",
        }
    }

    fn get(self, object: &Object) -> Result<ObjectHash> {
        Ok(match (self, object) {
            (Self::Users, Object::RequirementRoot(value)) => value.user,
            (Self::Stories, Object::RequirementRoot(value)) => value.story,
            (Self::Systems, Object::RequirementRoot(value)) => value.system,
            (Self::Modules, Object::RequirementSystem(value)) => value.modules,
            (Self::Functions, Object::RequirementModule(value)) => value.functions,
            (_, other) => bail!("{} has no {} list", other.kind().name(), self.name()),
        })
    }

    fn set(self, object: &mut Object, value: ObjectHash) -> Result<()> {
        match (self, object) {
            (Self::Users, Object::RequirementRoot(object)) => object.user = value,
            (Self::Stories, Object::RequirementRoot(object)) => object.story = value,
            (Self::Systems, Object::RequirementRoot(object)) => object.system = value,
            (Self::Modules, Object::RequirementSystem(object)) => object.modules = value,
            (Self::Functions, Object::RequirementModule(object)) => object.functions = value,
            (_, other) => bail!("{} has no {} list", other.kind().name(), self.name()),
        }
        Ok(())
    }
}

/// The kind of record a record path names, and the hash that name spells.
///
/// Every record tree is content addressed and every record name is a hash: an object, symbol
/// or commit is stored under the hash of its content, and a pack under the name of the
/// record set it holds - which is not the hash of the file's bytes, see
/// [`crate::pack::record_set_name`]. The name is the only thing that points at a record, so
/// the pair is what a record that arrives from another end is checked against before it is
/// stored under it.
fn record_path_name(relative: &str) -> Result<(PackKind, Hash32)> {
    let kind = if relative.starts_with("objects/") {
        PackKind::Object
    } else if relative.starts_with("symbols/") {
        PackKind::Symbol
    } else if relative.starts_with("commits/") {
        PackKind::Commit
    } else if relative.starts_with("packs/") {
        PackKind::Pack
    } else {
        bail!("{relative} is not a record path");
    };
    let name = relative.rsplit('/').next().unwrap_or(relative);
    let name = match kind {
        PackKind::Pack => name
            .strip_suffix(".pack")
            .with_context(|| format!("record {relative} is not a pack path"))?,
        _ => name,
    };
    let hash = Hash32::from_hex(name)
        .with_context(|| format!("record {relative} is not named after a hash"))?;
    Ok((kind, hash))
}

/// Whether the file at `path` starts with `magic`.
///
/// A loose object record carries the magic and a pack entry holds the same bytes without
/// it, so this is what tells a fold of the loose records which payload to write - and it is
/// the four bytes that are read, not the record.
fn record_starts_with(path: &Path, magic: &[u8; 4]) -> bool {
    use std::io::Read;
    let Ok(mut file) = fs::File::open(path) else {
        return false;
    };
    let mut start = [0u8; 4];
    file.read_exact(&mut start).is_ok_and(|()| &start == magic)
}

fn clean_zero_items(object: &mut Object) {
    match object {
        Object::ObjectList(value) => value.items.retain(|item| !item.is_zero()),
        Object::DocumentList(value) => value.items.retain(|item| !item.is_zero()),
        Object::DocumentParagraphList(value) => value.items.retain(|item| !item.is_zero()),
        _ => {}
    }
}

/// Field-wise merge of three versions of the Root object. Returns `None` when
/// both sides changed the same field to different values.
fn merge_root(base: &Object, local: &Object, upstream: &Object) -> Result<Option<Object>> {
    if !matches!(local, Object::Root(_)) || !matches!(upstream, Object::Root(_)) {
        return Ok(None);
    }
    let mut merged = local.clone();
    for spec in local.properties() {
        let base_value = base.get_property(&spec.name).ok();
        let local_value = local.get_property(&spec.name).ok();
        let upstream_value = upstream.get_property(&spec.name).ok();
        let value = if local_value == upstream_value {
            local_value
        } else if local_value == base_value {
            upstream_value
        } else if upstream_value == base_value {
            local_value
        } else {
            return Ok(None);
        };
        if let Some(value) = value
            && merged.get_property(&spec.name).ok().as_ref() != Some(&value)
        {
            merged
                .set_property(&spec.name, value)
                .map_err(|error| anyhow::anyhow!("merge root.{}: {error}", spec.name))?;
        }
    }
    Ok(Some(merged))
}

fn object_list_field(object: &Object, field: &str) -> Result<ObjectHash> {
    Ok(match (object, field) {
        (Object::TechnicalRoot(value), "file") => value.file,
        (Object::TechnicalRoot(value), "namespace") => value.namespace,
        (Object::TechnicalRoot(value), "system") => value.system,
        (Object::TechnicalSystem(value), "members") => value.members,
        (Object::TechnicalSystem(value), "modules") => value.modules,
        (Object::TechnicalSystem(value), "layers") => value.layers,
        (Object::TechnicalSystem(value), "constants") => value.constants,
        (Object::TechnicalSystem(value), "variables") => value.variables,
        (Object::TechnicalModule(value), "members") => value.members,
        (Object::TechnicalModule(value), "constants") => value.constants,
        (Object::TechnicalModule(value), "variables") => value.variables,
        (Object::TechnicalNamespace(value), "children") => value.children,
        (Object::TechnicalNamespace(value), "entities") => value.entities,
        (Object::TechnicalNamespace(value), "constants") => value.constants,
        (Object::TechnicalNamespace(value), "variables") => value.variables,
        (Object::TechnicalDirectory(value), "children") => value.children,
        (Object::TechnicalFile(value), "entities") => value.entities,
        (Object::TechnicalClass(value), "method") => value.method,
        (Object::TechnicalClass(value), "types") => value.types,
        (Object::TechnicalClass(value), "parts") => value.parts,
        (Object::TechnicalClass(value), "constants") => value.constants,
        (Object::TechnicalClass(value), "members") => value.members,
        (Object::TechnicalClass(value), "properties") => value.properties,
        (Object::TechnicalStruct(value), "method") => value.method,
        (Object::TechnicalStruct(value), "types") => value.types,
        (Object::TechnicalStruct(value), "constants") => value.constants,
        (Object::TechnicalStruct(value), "members") => value.members,
        (Object::TechnicalEnum(value), "values") => value.values,
        (Object::TechnicalInterface(value), "methods") => value.methods,
        (Object::TechnicalMethod(value), "arguments") => value.arguments,
        (Object::TechnicalFunction(value), "arguments") => value.arguments,
        (Object::TechnicalMixin(value), "methods") => value.methods,
        (Object::TechnicalMixin(value), "types") => value.types,
        (Object::TechnicalPart(value), "members") => value.members,
        (Object::TechnicalPart(value), "methods") => value.methods,
        (Object::TechnicalPart(value), "types") => value.types,
        (Object::ConceptDirectory(value), "directories") => value.directories,
        (Object::ConceptDirectory(value), "concepts") => value.concepts,
        (Object::RequirementRoot(value), "user") => value.user,
        (Object::RequirementRoot(value), "story") => value.story,
        (Object::RequirementRoot(value), "system") => value.system,
        (Object::RequirementSystem(value), "modules") => value.modules,
        (Object::RequirementModule(value), "functions") => value.functions,
        _ => bail!("{} has no list field {field}", object.kind().name()),
    })
}

fn set_object_list_field(object: &mut Object, field: &str, value: ObjectHash) -> Result<()> {
    match (object, field) {
        (Object::TechnicalRoot(object), "file") => object.file = value,
        (Object::TechnicalRoot(object), "namespace") => object.namespace = value,
        (Object::TechnicalRoot(object), "system") => object.system = value,
        (Object::TechnicalSystem(object), "members") => object.members = value,
        (Object::TechnicalSystem(object), "modules") => object.modules = value,
        (Object::TechnicalSystem(object), "layers") => object.layers = value,
        (Object::TechnicalSystem(object), "constants") => object.constants = value,
        (Object::TechnicalSystem(object), "variables") => object.variables = value,
        (Object::TechnicalModule(object), "members") => object.members = value,
        (Object::TechnicalModule(object), "constants") => object.constants = value,
        (Object::TechnicalModule(object), "variables") => object.variables = value,
        (Object::TechnicalNamespace(object), "children") => object.children = value,
        (Object::TechnicalNamespace(object), "entities") => object.entities = value,
        (Object::TechnicalNamespace(object), "constants") => object.constants = value,
        (Object::TechnicalNamespace(object), "variables") => object.variables = value,
        (Object::TechnicalDirectory(object), "children") => object.children = value,
        (Object::TechnicalFile(object), "entities") => object.entities = value,
        (Object::TechnicalClass(object), "method") => object.method = value,
        (Object::TechnicalClass(object), "types") => object.types = value,
        (Object::TechnicalClass(object), "parts") => object.parts = value,
        (Object::TechnicalClass(object), "constants") => object.constants = value,
        (Object::TechnicalClass(object), "members") => object.members = value,
        (Object::TechnicalClass(object), "properties") => object.properties = value,
        (Object::TechnicalStruct(object), "method") => object.method = value,
        (Object::TechnicalStruct(object), "types") => object.types = value,
        (Object::TechnicalStruct(object), "constants") => object.constants = value,
        (Object::TechnicalStruct(object), "members") => object.members = value,
        (Object::TechnicalEnum(object), "values") => object.values = value,
        (Object::TechnicalInterface(object), "methods") => object.methods = value,
        (Object::TechnicalMethod(object), "arguments") => object.arguments = value,
        (Object::TechnicalFunction(object), "arguments") => object.arguments = value,
        (Object::TechnicalMixin(object), "methods") => object.methods = value,
        (Object::TechnicalMixin(object), "types") => object.types = value,
        (Object::TechnicalPart(object), "members") => object.members = value,
        (Object::TechnicalPart(object), "methods") => object.methods = value,
        (Object::TechnicalPart(object), "types") => object.types = value,
        (Object::ConceptDirectory(object), "directories") => object.directories = value,
        (Object::ConceptDirectory(object), "concepts") => object.concepts = value,
        (Object::RequirementRoot(object), "user") => object.user = value,
        (Object::RequirementRoot(object), "story") => object.story = value,
        (Object::RequirementRoot(object), "system") => object.system = value,
        (Object::RequirementSystem(object), "modules") => object.modules = value,
        (Object::RequirementModule(object), "functions") => object.functions = value,
        _ => bail!("object has no list field {field}"),
    }
    Ok(())
}

fn normalize_doc_field<'a>(object: &Object, field: &'a str) -> &'a str {
    if matches!(object, Object::RequirementStory(_)) && matches!(field, "description" | "journey") {
        "narrative"
    } else if matches!(object, Object::InteractionElement(_)) && field == "ui-mockups" {
        "ui_mockups"
    } else {
        field
    }
}

fn doc_field_kind(object: &Object, field: &str) -> Result<DocFieldKind> {
    let kind = match object {
        Object::TechnicalSystem(_) => match field {
            "position" => DocFieldKind::Text,
            "responsibilities"
            | "non_responsibilities"
            | "features"
            | "non_features"
            | "invariants"
            | "constraints"
            | "design_principles"
            | "external_dependencies" => DocFieldKind::List,
            "usage" | "design_points" => DocFieldKind::TopicList,
            _ => bail!("{} has no field {field}", object.kind().name()),
        },
        Object::TechnicalModule(_) => match field {
            "position" => DocFieldKind::Text,
            "responsibilities"
            | "non_responsibilities"
            | "features"
            | "non_features"
            | "invariants"
            | "constraints"
            | "design_principles" => DocFieldKind::List,
            "usage" | "design_points" => DocFieldKind::TopicList,
            _ => bail!("{} has no field {field}", object.kind().name()),
        },
        Object::TechnicalDirectory(_)
        | Object::TechnicalFile(_)
        | Object::TechnicalLayer(_)
        | Object::TechnicalNamespace(_) => match field {
            "position" => DocFieldKind::Text,
            _ => bail!("{} has no field {field}", object.kind().name()),
        },
        Object::TechnicalClass(_) => match field {
            "position" => DocFieldKind::Text,
            "responsibilities"
            | "non_responsibilities"
            | "features"
            | "non_features"
            | "invariants"
            | "constraints"
            | "design_principles" => DocFieldKind::List,
            "usage" | "design_points" => DocFieldKind::TopicList,
            _ => bail!("TechnicalClass has no field {field}"),
        },
        Object::TechnicalStruct(_) => match field {
            "position" => DocFieldKind::Text,
            "invariants" => DocFieldKind::List,
            _ => bail!("TechnicalStruct has no field {field}"),
        },
        Object::TechnicalEnum(_) | Object::TechnicalEnumValue(_) => match field {
            "position" => DocFieldKind::Text,
            _ => bail!("{} has no field {field}", object.kind().name()),
        },
        Object::TechnicalInterface(_) | Object::TechnicalMixin(_) => match field {
            "position" => DocFieldKind::Text,
            "responsibilities"
            | "non_responsibilities"
            | "features"
            | "non_features"
            | "invariants" => DocFieldKind::List,
            "usage" | "design_points" => DocFieldKind::TopicList,
            _ => bail!("{} has no field {field}", object.kind().name()),
        },
        Object::TechnicalMethod(_) => match field {
            "position" => DocFieldKind::Text,
            "usage" | "design_points" => DocFieldKind::TopicList,
            _ => bail!("{} has no field {field}", object.kind().name()),
        },
        Object::TechnicalFunction(_) => match field {
            "position" => DocFieldKind::Text,
            "usage" | "design_points" => DocFieldKind::TopicList,
            _ => bail!("{} has no field {field}", object.kind().name()),
        },
        Object::TechnicalPart(_) => bail!("TechnicalPart has no document fields"),
        Object::RequirementUser(_) => match field {
            "situations" | "hobbies" | "needs" => DocFieldKind::List,
            _ => bail!("RequirementUser has no field {field}"),
        },
        Object::RequirementStory(_) => match field {
            "preconditions" | "requirement" => DocFieldKind::List,
            "narrative" | "description" | "journey" => DocFieldKind::ParagraphList,
            _ => bail!("RequirementStory has no field {field}"),
        },
        Object::RequirementSystem(_) => match field {
            "position" | "app_form" => DocFieldKind::Text,
            _ => bail!("RequirementSystem has no field {field}"),
        },
        Object::RequirementModule(_) => match field {
            "position" => DocFieldKind::Text,
            _ => bail!("RequirementModule has no field {field}"),
        },
        Object::RequirementFunction(_) => match field {
            "position" => DocFieldKind::Text,
            "preconditions" | "inputs" | "outputs" | "effects" => DocFieldKind::List,
            _ => bail!("RequirementFunction has no field {field}"),
        },
        Object::InteractionElement(_) => match field {
            "ui_mockups" => DocFieldKind::TopicList,
            _ => bail!("InteractionElement has no field {field}"),
        },
        Object::DocumentTopic(_) => match field {
            "body" => DocFieldKind::ParagraphList,
            _ => bail!("DocumentTopic has no field {field}"),
        },
        Object::Concept(_) => match field {
            "explanation" => DocFieldKind::ParagraphList,
            _ => bail!("Concept has no field {field}"),
        },
        Object::ProjectDocument(_) => match field {
            "document" => DocFieldKind::ParagraphList,
            _ => bail!("ProjectDocument has no field {field}"),
        },
        _ => bail!("{} has no document fields", object.kind().name()),
    };
    Ok(kind)
}

fn set_doc_field(object: &mut Object, field: &str, value: ObjectHash) -> Result<()> {
    match object {
        Object::TechnicalSystem(object) => match field {
            "position" => object.position = value,
            _ => bail!("TechnicalSystem has no field {field}"),
        },
        Object::TechnicalDirectory(object) => match field {
            "position" => object.position = value,
            _ => bail!("TechnicalDirectory has no field {field}"),
        },
        Object::TechnicalFile(object) => match field {
            "position" => object.position = value,
            _ => bail!("TechnicalFile has no field {field}"),
        },
        Object::TechnicalLayer(object) => match field {
            "position" => object.position = value,
            _ => bail!("TechnicalLayer has no field {field}"),
        },
        Object::TechnicalNamespace(object) => match field {
            "position" => object.position = value,
            _ => bail!("TechnicalNamespace has no field {field}"),
        },
        Object::TechnicalClass(object) => match field {
            "position" => object.position = value,
            _ => bail!("TechnicalClass has no field {field}"),
        },
        Object::TechnicalStruct(object) => match field {
            "position" => object.position = value,
            _ => bail!("TechnicalStruct has no field {field}"),
        },
        Object::TechnicalEnum(object) => match field {
            "position" => object.position = value,
            _ => bail!("TechnicalEnum has no field {field}"),
        },
        Object::TechnicalInterface(object) => match field {
            "position" => object.position = value,
            _ => bail!("TechnicalInterface has no field {field}"),
        },
        Object::TechnicalMixin(object) => match field {
            "position" => object.position = value,
            _ => bail!("TechnicalMixin has no field {field}"),
        },
        Object::TechnicalMethod(object) => match field {
            "position" => object.position = value,
            _ => bail!("TechnicalMethod has no field {field}"),
        },
        Object::TechnicalFunction(object) => match field {
            "position" => object.position = value,
            _ => bail!("TechnicalFunction has no field {field}"),
        },
        Object::TechnicalPart(_) => bail!("TechnicalPart has no document fields"),
        Object::TechnicalModule(object) => match field {
            "position" => object.position = value,
            _ => bail!("TechnicalModule has no field {field}"),
        },
        Object::RequirementStory(object) => match field {
            "narrative" | "description" | "journey" => object.narrative = value,
            _ => bail!("RequirementStory has no field {field}"),
        },
        Object::RequirementSystem(object) => match field {
            "position" => object.position = value,
            "app_form" => object.app_form = value,
            _ => bail!("RequirementSystem has no field {field}"),
        },
        Object::RequirementModule(object) => match field {
            "position" => object.position = value,
            _ => bail!("RequirementModule has no field {field}"),
        },
        Object::RequirementFunction(object) => match field {
            "position" => object.position = value,
            _ => bail!("RequirementFunction has no field {field}"),
        },
        Object::DocumentTopic(object) => match field {
            "body" => object.body = value,
            _ => bail!("DocumentTopic has no field {field}"),
        },
        Object::ProjectDocument(object) => match field {
            "document" => object.document = value,
            _ => bail!("ProjectDocument has no field {field}"),
        },
        other => bail!("{} has no document fields", other.kind().name()),
    }
    Ok(())
}

/// The interaction system a qname belongs to, when it is one of the space's qnames.
///
/// Interaction objects are addressed as `interaction/system/<system>/...`, so the first
/// segment after `system` names the system every element of one design belongs to. A
/// reference between two objects of the space has to stay inside one system; comparing
/// this prefix is what says whether it does.
pub(crate) fn interaction_system_of(qname: &str) -> Option<&str> {
    qname
        .strip_prefix("interaction/system/")
        .and_then(|rest| rest.split('/').next())
        .filter(|system| !system.is_empty())
}

/// The `requirement/system/<name>` a qname lives under, if any.
///
/// A Flow lives at `interaction/flow/...`, so `interaction_system_of` answers
/// nothing for it: the system a Flow belongs to is the one realising its
/// function's requirement system.
pub(crate) fn requirement_system_of(qname: &str) -> Option<String> {
    let rest = qname.strip_prefix("requirement/system/")?;
    let name = rest.split('/').next()?;
    (!name.is_empty()).then(|| format!("requirement/system/{name}"))
}

pub fn interaction_element_required(kind: &str) -> Option<&'static [&'static str]> {
    Some(match kind {
        "button" | "link" | "badge" => &["text"],
        "text" => &["content"],
        "image" | "avatar" => &[],
        "progress" => &["value_description"],
        "chart" => &["chart_type", "data_description"],
        "divider" => &[],
        "text-input" | "number-input" | "password-input" | "textarea" | "checkbox" | "switch"
        | "file-upload" | "rich-text-editor" | "code-editor" => &["label"],
        "select" | "combobox" | "radio-group" => &["label", "options_description"],
        "date-picker" | "date-range-picker" | "time-picker" => &["label", "format"],
        "slider" => &["label", "min", "max"],
        "table" => &["columns", "data_description"],
        "list" => &["data_description", "item_description"],
        "tree" => &["data_description", "node_description"],
        "pagination" => &["page_size"],
        "page" | "panel" | "dialog" | "menu" | "notification" | "tooltip" => &[],
        "command" => &[],
        "mode" => &["prompt_text"],
        _ => return None,
    })
}

/// One design field of an object. Older versions store the value as a child
/// document object; current versions store lists inline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DocFieldValue {
    Ref(ObjectHash),
    Texts(Vec<String>),
    Paragraphs(ParagraphList),
    Topics(TopicList),
}

impl DocFieldValue {
    pub fn is_empty(&self) -> bool {
        match self {
            Self::Ref(hash) => hash.is_zero(),
            Self::Texts(values) => values.is_empty(),
            Self::Paragraphs(value) => value.is_empty(),
            Self::Topics(value) => value.is_empty(),
        }
    }
}

pub fn doc_fields(object: &Object) -> Vec<(&'static str, DocFieldValue)> {
    fn ref_field(value: ObjectHash) -> DocFieldValue {
        DocFieldValue::Ref(value)
    }
    fn texts_field(value: &[String]) -> DocFieldValue {
        DocFieldValue::Texts(value.to_vec())
    }
    fn topics_field(value: &TopicList) -> DocFieldValue {
        DocFieldValue::Topics(value.clone())
    }
    match object {
        Object::TechnicalSystem(value) => vec![
            ("position", ref_field(value.position)),
            ("responsibilities", texts_field(&value.responsibilities)),
            (
                "non_responsibilities",
                texts_field(&value.non_responsibilities),
            ),
            ("features", texts_field(&value.features)),
            ("non_features", texts_field(&value.non_features)),
            ("invariants", texts_field(&value.invariants)),
            ("constraints", texts_field(&value.constraints)),
            ("design_principles", texts_field(&value.design_principles)),
            (
                "external_dependencies",
                texts_field(&value.external_dependencies),
            ),
            ("usage", topics_field(&value.usage)),
            ("design_points", topics_field(&value.design_points)),
        ],
        Object::TechnicalDirectory(value) => vec![("position", ref_field(value.position))],
        Object::TechnicalFile(value) => vec![("position", ref_field(value.position))],
        Object::TechnicalLayer(value) => vec![("position", ref_field(value.position))],
        Object::TechnicalNamespace(value) => vec![("position", ref_field(value.position))],
        Object::TechnicalClass(value) => vec![
            ("position", ref_field(value.position)),
            ("responsibilities", texts_field(&value.responsibilities)),
            (
                "non_responsibilities",
                texts_field(&value.non_responsibilities),
            ),
            ("features", texts_field(&value.features)),
            ("non_features", texts_field(&value.non_features)),
            ("invariants", texts_field(&value.invariants)),
            ("constraints", texts_field(&value.constraints)),
            ("design_principles", texts_field(&value.design_principles)),
            ("usage", topics_field(&value.usage)),
            ("design_points", topics_field(&value.design_points)),
        ],
        Object::TechnicalStruct(value) => vec![
            ("position", ref_field(value.position)),
            ("invariants", texts_field(&value.invariants)),
        ],
        Object::TechnicalEnum(value) => vec![("position", ref_field(value.position))],
        Object::TechnicalInterface(value) => vec![
            ("position", ref_field(value.position)),
            ("responsibilities", texts_field(&value.responsibilities)),
            (
                "non_responsibilities",
                texts_field(&value.non_responsibilities),
            ),
            ("features", texts_field(&value.features)),
            ("non_features", texts_field(&value.non_features)),
            ("invariants", texts_field(&value.invariants)),
            ("usage", topics_field(&value.usage)),
            ("design_points", topics_field(&value.design_points)),
        ],
        Object::TechnicalMixin(value) => vec![
            ("position", ref_field(value.position)),
            ("responsibilities", texts_field(&value.responsibilities)),
            (
                "non_responsibilities",
                texts_field(&value.non_responsibilities),
            ),
            ("features", texts_field(&value.features)),
            ("non_features", texts_field(&value.non_features)),
            ("invariants", texts_field(&value.invariants)),
            ("usage", topics_field(&value.usage)),
            ("design_points", topics_field(&value.design_points)),
        ],
        Object::TechnicalMethod(value) => vec![
            ("position", ref_field(value.position)),
            ("usage", topics_field(&value.usage)),
            ("design_points", topics_field(&value.design_points)),
        ],
        Object::TechnicalFunction(value) => vec![
            ("position", ref_field(value.position)),
            ("usage", topics_field(&value.usage)),
            ("design_points", topics_field(&value.design_points)),
        ],
        Object::TechnicalModule(value) => vec![
            ("position", ref_field(value.position)),
            ("responsibilities", texts_field(&value.responsibilities)),
            (
                "non_responsibilities",
                texts_field(&value.non_responsibilities),
            ),
            ("features", texts_field(&value.features)),
            ("non_features", texts_field(&value.non_features)),
            ("invariants", texts_field(&value.invariants)),
            ("constraints", texts_field(&value.constraints)),
            ("design_principles", texts_field(&value.design_principles)),
            ("usage", topics_field(&value.usage)),
            ("design_points", topics_field(&value.design_points)),
        ],
        Object::RequirementUser(value) => vec![
            ("situations", texts_field(&value.situations)),
            ("hobbies", texts_field(&value.hobbies)),
            ("needs", texts_field(&value.needs)),
        ],
        Object::RequirementStory(value) => vec![
            ("preconditions", texts_field(&value.preconditions)),
            ("narrative", ref_field(value.narrative)),
            ("requirement", texts_field(&value.requirement)),
        ],
        Object::RequirementSystem(value) => vec![
            ("position", ref_field(value.position)),
            ("app_form", ref_field(value.app_form)),
        ],
        Object::RequirementModule(value) => vec![("position", ref_field(value.position))],
        Object::RequirementFunction(value) => vec![
            ("position", ref_field(value.position)),
            ("preconditions", texts_field(&value.preconditions)),
            ("inputs", texts_field(&value.inputs)),
            ("outputs", texts_field(&value.outputs)),
            ("effects", texts_field(&value.effects)),
        ],
        Object::Concept(value) => vec![(
            "explanation",
            DocFieldValue::Paragraphs(value.explanation.clone()),
        )],
        Object::ProjectDocument(value) => vec![("document", ref_field(value.document))],
        Object::InteractionElement(value) => vec![(
            "ui_mockups",
            DocFieldValue::Topics(value.common.ui_mockups.clone()),
        )],
        _ => Vec::new(),
    }
}

fn expected_doc_kind(kind: DocFieldKind) -> crate::object::ObjectKind {
    match kind {
        DocFieldKind::Text => crate::object::ObjectKind::DocumentText,
        DocFieldKind::List => crate::object::ObjectKind::DocumentList,
        DocFieldKind::ParagraphList => crate::object::ObjectKind::DocumentParagraphList,
        DocFieldKind::TopicList => crate::object::ObjectKind::DocumentParagraphList,
        DocFieldKind::Mermaid => crate::object::ObjectKind::DocumentMermaid,
    }
}

/// RequirementFunction.preconditions used to be a paragraph list. Keep those
/// objects readable until the field is rewritten as a list.
fn is_legacy_doc_field(object: &Object, field: &str, value: &Object) -> bool {
    matches!(
        (object, field, value),
        (
            Object::RequirementFunction(_),
            "preconditions",
            Object::DocumentParagraphList(_)
        )
    )
}

/// What one collection pass removed, by table.
///
/// A record is counted once, whether it was stored as a loose file or as an entry
/// inside a pack: what a caller asks is how much garbage was found, not how many
/// files it took to hold it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Collected {
    pub objects: usize,
    pub symbols: usize,
    pub commits: usize,
}

impl Collected {
    fn from_records(removed: &HashSet<(PackKind, Hash32)>) -> Self {
        let mut collected = Self::default();
        for (kind, _) in removed {
            match kind {
                PackKind::Object => collected.objects += 1,
                PackKind::Symbol => collected.symbols += 1,
                PackKind::Commit => collected.commits += 1,
                // A pack that holds packs is flattened before it is collected, so
                // the set this counts never names one.
                PackKind::Pack => {}
            }
        }
        collected
    }
}

/// The record names one collection pass keeps, by table.
#[derive(Default)]
struct Reachable {
    objects: HashSet<ObjectHash>,
    symbols: HashSet<Hash32>,
    commits: HashSet<Hash32>,
}

impl Reachable {
    /// Whether a record read out of a pack is one this pass keeps.
    fn holds(&self, (kind, hash): (PackKind, Hash32)) -> bool {
        match kind {
            PackKind::Object => self.objects.contains(&ObjectHash(hash)),
            PackKind::Symbol => self.symbols.contains(&hash),
            PackKind::Commit => self.commits.contains(&hash),
            // Packs are flattened into the records they hold before they are asked
            // about, so this set never keeps or drops a pack.
            PackKind::Pack => false,
        }
    }
}

/// An operation that writes records, holding collection off and recording its one change.
///
/// Every operation of this crate that writes records takes one: an edit
/// ([`RepositoryEdit`]), a whole-table publish, a commit, a publication of a staging area
/// ([`Repository::publish_incoming`]), a repack ([`Repository::repack`]), a collection pass
/// ([`Repository::gc`]), a clone or a transfer that copies record trees in. Two rules it
/// carries are one subject - the repository writes before it points at what it wrote:
///
/// - no collection pass may run inside that window, or it deletes records the operation is
///   about to reference ([`crate::maintenance::write_guard`]), and
/// - the record set's version has to name the operation's records before the first of them
///   lands, and it has to be one no listing is kept for until the last of them has:
///   [`records::Operation`] is what records that change and holds the record set's lease.
///
/// The second half is why the guard is the unit and a record write is not: an operation
/// records *one* change for all of its records - a push of ten thousand of them used to pay
/// an fsync and an exclusive lock for each - and an operation that writes no record changes
/// no version at all, so a listing computed before an edit that matched nothing stays the
/// answer. What a listing pays for it is the lease: while any operation is open no answer is
/// kept ([`crate::listing`]), so a transfer that reads a listing mid-edit walks the record
/// set again instead of being served names of a set halfway through it.
///
/// A transfer that moves record trees between repositories takes this guard for the whole
/// move, and every record it carries is one it asks the receiving side to take
/// ([`Repository::adopt_record`], [`Repository::publish_packs_of`]): the writes record the
/// change themselves, the way a record that arrived over a network does, so the transfer has
/// nothing to report after it.
#[derive(Debug)]
pub struct WriteGuard {
    /// Held until the operation ends: see [`crate::maintenance::write_guard`].
    _collection: FileLock,
    records: Arc<records::Operation>,
}

impl WriteGuard {
    fn new(collection: FileLock, records: &Arc<records::Operation>) -> Self {
        records.open();
        Self {
            _collection: collection,
            records: Arc::clone(records),
        }
    }
}

impl Drop for WriteGuard {
    fn drop(&mut self) {
        // The last guard of an operation ends it: the lease it held goes, and the next
        // operation of this repository records a change of its own.
        self.records.close();
    }
}

/// The snapshot caches of the repositories this process has opened, one per root.
///
/// A cache per [`Repository`] never hits in a server: `open` builds a new value for
/// every request (`arche-server` opens the repository to answer one), so the worktree
/// table was read and decoded once per request, and `open` decodes it again itself
/// ([`Repository::open`] calls [`ensure_interaction_root`](Repository::ensure_interaction_root)).
///
/// Sharing the decodes is safe because a generation is a digest of the encoded
/// entries ([`crate::snapshot::SnapshotGeneration`]): an entry is used only while the
/// file still carries the generation it was decoded under, so a table written by
/// another process - or a repository re-created under the same path - is decoded
/// again rather than served from here. The list is bounded because a cache is an
/// accelerator and not state a caller can observe: dropping one costs a decode.
static SNAPSHOT_CACHES: std::sync::Mutex<Vec<(PathBuf, SharedSnapshotEntries)>> =
    std::sync::Mutex::new(Vec::new());

/// The cache of the snapshots under `root`, shared with the handles already open on it.
fn snapshots_under(root: &Path) -> SnapshotCache {
    /// Enough for the repositories one control plane or one test binary has open; a
    /// miss only costs a decode.
    const MAX_CACHES: usize = 256;
    let mut caches = SNAPSHOT_CACHES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some((_, entries)) = caches.iter().find(|(cached, _)| cached == root) {
        return SnapshotCache::over(Arc::clone(entries));
    }
    if caches.len() >= MAX_CACHES {
        caches.clear();
    }
    let cache = SnapshotCache::new();
    caches.push((root.to_path_buf(), cache.shared()));
    cache
}

impl Repository {
    /// A repository whose stores point at `dir`, with no history.
    ///
    /// Only an initialisation uses this: the directory is one it claimed, and
    /// [`Self::bootstrap`] fills it. Every other caller opens a repository that is
    /// there ([`Self::open`]), which is the path that knows what a missing table or
    /// a killed writer leaves behind.
    pub(crate) fn create(dir: &Path, root: &Path, source_url: Option<&str>) -> Result<Self> {
        let tmp = dir.join("tmp");
        let records = Arc::new(records::Operation::new(dir));
        Ok(Self {
            symbols: SymbolStore::new(dir.join("symbols"), tmp.clone(), Arc::clone(&records)),
            objects: LooseObjectStore::new(dir.join("objects"), tmp.clone(), Arc::clone(&records)),
            commits: CommitStore::new(dir.join("commits"), tmp.clone(), Arc::clone(&records)),
            records,
            comments: CommentStore::new(dir, tmp.clone()),
            snapshots: SnapshotCache::new(),
            root: root.to_path_buf(),
            dir: dir.to_path_buf(),
            tmp,
            source_url: source_url.map(str::to_owned),
            remote_url: None,
            _use_of_the_directory: None,
        })
    }

    pub fn init(path: impl AsRef<Path>) -> Result<Self> {
        Self::init_with_source(path, None)
    }

    /// Initialise a repository at `path` with `source_url` as the source it records.
    ///
    /// The one answer that is the caller's rather than this machine's - the directory is
    /// not one this call may fill - is [`AlreadyExists`], so a caller that answers requests
    /// can tell it from a directory that could not be written; see that type.
    pub fn init_with_source(path: impl AsRef<Path>, source_url: Option<&str>) -> Result<Self> {
        match Self::init_claiming(path.as_ref(), source_url)? {
            Some(repo) => Ok(repo),
            None => Err(AlreadyExists {
                dir: path.as_ref().join(ARCHE_DIR),
            }
            .into()),
        }
    }

    /// Initialise a repository at `path`, unless its `.arche` directory is there.
    ///
    /// `Ok(None)` is the answer "this directory already has a repository", which
    /// [`Self::init_with_source`] turns into the error a caller is used to. A caller
    /// that has to undo a failed initialisation needs the two answers apart, and it
    /// needs them to be one step: `arche clone` removes the `.arche` a failed clone
    /// made, so "there was none, and the one that is there now is mine" has to be the
    /// same atomic `create_dir` that makes it. A look at the directory before the
    /// clone starts is an answer a second process can invalidate in between, and a
    /// cleanup that removed `.arche` on the strength of that stale answer would take
    /// away the repository the other process is building.
    ///
    /// The `.arche` this does not get is not always a repository: a claim another
    /// initialisation is filling right now - or one a clone is taking back, see
    /// [`crate::lifecycle::clone::CloneLeftover`] - is answered the same `Ok(None)`, since what the
    /// caller does with it is the same. One directory answers neither:
    /// [`crate::lifecycle::ClaimOfADirectory::CouldNotAsk`], a claim whose name cannot be asked
    /// about, is an error here instead of `already exists` - nothing was read as somebody
    /// else's repository, so `already exists` would name an answer this call never got.
    ///
    /// The claim also owns the build: an initialisation that fails after it made
    /// `.arche` - a skeleton directory or the bootstrap commit cannot be written -
    /// takes that `.arche` back before it returns, so the failure never leaves a
    /// directory that a rerun cannot get past.
    ///
    /// The one `.arche` an initialisation does take over is the leftover of an
    /// initialisation that was killed before it finished: its lease is free (the
    /// kernel released it with the process) and it is not a finished repository
    /// ([`crate::lifecycle::claim::occupancy`]), so it is nobody's repository - whether the kill came before
    /// its bootstrap commit or between that commit and the tables published after it.
    /// Filling it again is the rerun the killed command's caller is asked for; see
    /// [`crate::lifecycle::claim::Initialisation`].
    pub fn init_claiming(path: impl AsRef<Path>, source_url: Option<&str>) -> Result<Option<Self>> {
        let root = path.as_ref().to_path_buf();
        fs::create_dir_all(&root)
            .with_context(|| format!("create repository root {}", root.display()))?;
        match crate::lifecycle::Initialisation::claim(&root)? {
            crate::lifecycle::ClaimOfADirectory::Taken(claim) => {
                Ok(Some(claim.fill(&root, source_url)?))
            }
            // A directory that holds a repository, something that is not a directory, and a
            // claim another initialisation is filling right now: all the answer `already
            // exists` the CLI gives, and none of them a directory this call may fill.
            crate::lifecycle::ClaimOfADirectory::NotAClaim
            | crate::lifecycle::ClaimOfADirectory::HeldByAnotherInitialisation => Ok(None),
            // The claim's name could not be asked about, so whether there is a repository in
            // the directory cannot be told. Saying `already exists` would report a directory
            // this call never read as one somebody else's, and the reason is the directory's.
            crate::lifecycle::ClaimOfADirectory::CouldNotAsk => bail!(
                "{} holds a claim that could not be asked about",
                root.display()
            ),
        }
    }

    /// Initialise the repository a clone fills in `path`, holding the clone's lease on
    /// it until the clone ends.
    ///
    /// `Ok(None)` is the answer "this directory already has a repository", the same one
    /// [`Self::init_claiming`] gives: a clone does not build in a directory somebody
    /// else's repository is in. The rest of that call's answers are the same here too - a
    /// claim another initialisation is filling right now is answered `Ok(None)` as well, and
    /// a claim whose name cannot be asked about is an error rather than `already exists`.
    ///
    /// What a clone does is longer than an initialisation, and it is answered as one
    /// command. Its transfer, the branches it completes and the refs it points happen
    /// after [`Self::bootstrap`] published a repository, and they are the part of a
    /// clone that is most likely to be killed; the directory a kill leaves there is a
    /// repository ([`crate::lifecycle::claim::Occupancy::Repository`]) with no `init.lock`, so
    /// nothing in it tells the leftover apart from a clone that finished - a rerun would
    /// answer `already exists` about a repository that is missing every branch the
    /// remote has, and the caller has no other command to repair it with.
    ///
    /// So the clone is covered by its own lease ([`crate::lifecycle::CloneLease`]): it
    /// is taken here, while the directory is still a claim, and taken down by the clone
    /// when it finishes. A rerun finds it free, reads the directory as its own leftover
    /// ([`crate::lifecycle::clone_leftover`]), takes the directory back and builds the
    /// clone again - the transfer a killed run did not finish is worth less than the one
    /// clean clone the caller asked for - and a directory whose clone finished is never
    /// touched, whatever lease file outlived the clone that wrote it.
    ///
    /// The lease speaks for a clone only while it is still that clone's: a directory
    /// that was used after the kill - an `arche init` that filled it, any command that
    /// opened it ([`Self::open`]) - does not carry the marker any more, so a rerun here
    /// answers `Ok(None)` (`already exists`) about a repository rather than taking it
    /// back. Without that, one killed clone would make every later use of the directory
    /// deletable by the next `arche clone`.
    ///
    /// Taking the directory back is the one step that empties a `.arche`, and it is taken under
    /// the directory's own claim ([`crate::lifecycle::clone::CloneLeftover`]): the answer `clone_leftover`
    /// hands over holds `init.lock`, so an initialisation that starts in this directory in between
    /// is refused that claim (`already exists`) instead of filling a `.arche` that is being emptied,
    /// and one that is filling it right now is answered `Ok(None)` here instead of losing what it
    /// built. The same claim is what keeps a clone out: a clone takes its marker only after it holds
    /// it, so the marker a killed clone left says nothing about a directory whose claim is held.
    ///
    /// The command using the repository is the third holder that answer has to cover, and it is one
    /// no lease speaks for ([`crate::util::UseOfADirectory`]): a directory some command has
    /// open is answered `Ok(None)` here as well - and so is one that a command opens while this
    /// call is about to empty it, which is told to run again - because the repository a running
    /// `arche fetch` is writing into is somebody's even though nobody is building it.
    pub fn clone_claiming(
        path: impl AsRef<Path>,
        source_url: Option<&str>,
    ) -> Result<Option<(Self, crate::lifecycle::CloneLease)>> {
        let root = path.as_ref().to_path_buf();
        fs::create_dir_all(&root)
            .with_context(|| format!("create repository root {}", root.display()))?;
        let dir = root.join(ARCHE_DIR);
        if let Some(leftover) = crate::lifecycle::clone_leftover(&dir)? {
            // Held until the directory is gone: the directory's claim, which is what keeps an
            // initialisation or a clone out while the directory is taken back (see
            // `lifecycle::CloneLeftover`), and the use that keeps a command out of it.
            leftover.take_back(&dir)?;
        }
        match crate::lifecycle::Initialisation::claim(&root)? {
            crate::lifecycle::ClaimOfADirectory::Taken(claim) => {
                // Taken before the build publishes anything: from then on the directory is a
                // repository, and a kill at any point of the clone is its own leftover.
                match crate::lifecycle::CloneLease::take(&dir)? {
                    crate::util::Take::Taken(lease) => {
                        Ok(Some((claim.fill(&root, source_url)?, lease)))
                    }
                    // A clone is filling the directory right now (see below).
                    crate::util::Take::HeldByAnotherHolder => {
                        bail!("{} is being cloned right now", root.display())
                    }
                    // The marker could not be asked about, so whether a clone holds it cannot
                    // be told: this is the directory's answer, not one clone's.
                    crate::util::Take::CouldNotAsk => bail!(
                        "the clone marker of {} could not be asked about",
                        root.display()
                    ),
                }
            }
            // The same answers [`Self::init_claiming`] gives, for the same reasons.
            crate::lifecycle::ClaimOfADirectory::NotAClaim
            | crate::lifecycle::ClaimOfADirectory::HeldByAnotherInitialisation => Ok(None),
            crate::lifecycle::ClaimOfADirectory::CouldNotAsk => bail!(
                "{} holds a claim that could not be asked about",
                root.display()
            ),
        }
    }

    /// Open the repository at `path`.
    ///
    /// The one answer that is the caller's rather than this machine's - there is no repository
    /// under this name - is [`NoSuchRepository`], so a caller that answers requests can tell a
    /// name to look at from a `.arche` that is there and cannot be read; see that type.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let root = path.as_ref().to_path_buf();
        let dir = root.join(ARCHE_DIR);
        if !dir.is_dir() {
            // What a removal of a `.arche` that was killed left beside it is collected here, before
            // the root is refused, best effort like the sweeps below: a command that opens a
            // repository is the step that follows one (`lifecycle::sweep_taken_back`), and what a
            // killed removal leaves is exactly "no `.arche`, a marked tree under
            // `.arche-taken-back-<pid>-<n>`" - the state this branch is.
            //
            // The sweep is asked of this state and not of opening: what it collects is a tree a
            // removal moved away, and a removal moves the whole `.arche` away, so a root that has
            // one is not a root a kill left a leftover beside. Opening a repository is a step of
            // every request a server answers ([`crate::Repository::open`] per request in
            // `arche-server`), and the sweep is a walk of the workspace: asked of a repository, it
            // would make every read pay for the names in the directory it is read from, for a
            // leftover that state cannot hold. What a leftover beside a `.arche` that was filled
            // again is collected by is the next claim, which sweeps before it looks
            // (`lifecycle::Initialisation::claim`).
            //
            // What is collected is a tree somebody already decided to destroy, never a `.arche`
            // that lost part of itself.
            crate::lifecycle::sweep_taken_back(&root);
            // A name that names no repository: the caller's answer, not this machine's
            // ([`NoSuchRepository`]) - a `.arche` that is not there is a name to look at, not
            // a server that failed.
            return Err(NoSuchRepository {
                root,
                unfinished: false,
            }
            .into());
        }
        // A command that opens a repository is a somebody, and the two leases say nothing about it:
        // the claim is an initialisation's and the marker is a clone's, so without this the
        // repository a running command is working in reads as a directory nobody has, and a rerun
        // of a killed clone's `arche clone` takes it back - emptying the `.arche` under every
        // command that had it open, both sides reporting success. The use is taken before anything
        // is read and held for as long as this value lives (`lifecycle::UseOfADirectory`).
        let Some(use_of_the_directory) = crate::util::UseOfADirectory::take(&dir)
            .with_context(|| format!("use {}", dir.display()))?
        else {
            // A removal holds the directory at this moment: either it is a killed clone's leftover
            // and is being emptied, or it is a directory one of those runs took back. Either way
            // what is there now is not a repository this command may read.
            bail!(
                "{} is being taken back as the leftover of a clone that was killed; run the command again",
                root.display()
            );
        };
        // An initialisation that was killed leaves the `.arche` it claimed but never
        // filled, and opening that as a repository reports a head that was never
        // written from every command - or reads the tables it never published as
        // empty. Say what the directory is once, here: rerunning the initialisation
        // fills it (`Initialisation::claim`). A repository that lost part of itself
        // is opened as before - it is not a claim, and the commands that need what is
        // gone say so.
        if crate::lifecycle::is_claim(&dir) {
            // The claim of an initialisation that never finished is not a repository either:
            // the same answer, said with the sentence that names the step that fills it
            // ([`NoSuchRepository`]), because it is the caller's next step and not this
            // machine's failure.
            return Err(NoSuchRepository {
                root,
                unfinished: true,
            }
            .into());
        }
        // A repository somebody opens is somebody's repository, not the unfinished work of
        // the clone that made it: a clone's marker that no clone holds is taken down here,
        // so a later `arche clone` in this directory is answered `already exists` instead
        // of taking the branches, commits, index and worktree built since the kill with it.
        // The clone's own opens happen while it holds that lease, and a running clone's
        // marker is left alone. Best effort: see `lifecycle::forget_clone_leftover`.
        crate::lifecycle::forget_clone_leftover(&dir);
        let tmp = dir.join("tmp");
        let records = Arc::new(records::Operation::new(&dir));
        let config = fs::read_to_string(dir.join("config")).unwrap_or_default();
        let source_url = config
            .lines()
            .find_map(|line| line.strip_prefix("source=").map(str::to_owned));
        let remote_url = config
            .lines()
            .find_map(|line| line.strip_prefix("remote=").map(str::to_owned));
        let repo = Self {
            symbols: SymbolStore::new(dir.join("symbols"), tmp.clone(), Arc::clone(&records)),
            objects: LooseObjectStore::new(dir.join("objects"), tmp.clone(), Arc::clone(&records)),
            commits: CommitStore::new(dir.join("commits"), tmp.clone(), Arc::clone(&records)),
            records,
            comments: CommentStore::new(&dir, tmp.clone()),
            snapshots: snapshots_under(&root),
            root,
            dir,
            tmp,
            source_url,
            remote_url,
            _use_of_the_directory: Some(Arc::new(use_of_the_directory)),
        };
        repo.migrate_source_cache()?;
        repo.recover_ref_transaction()?;
        repo.ensure_interaction_root()?;
        // A record set written by an earlier version held one lease file for all of its
        // operations (`records.pass`); this version holds one file per operation under
        // `records.leases/` and reads the old name nowhere, so what is left of it is a
        // leftover whatever the repository does next. Best effort, like the sweep below: a
        // read-only checkout cannot remove it, and that may not make the repository
        // unreadable.
        crate::records::retire_legacy_lease(&repo.dir);
        // A writer killed inside a whole-file publish leaves what it was filling
        // under `tmp/` - a pack is the largest thing one operation writes - and
        // nothing else looks there. Sweeping it is maintenance, not a step of opening:
        // this method is the first line of every request a server answers
        // ([`Repository::open`] in `arche-server`), so a sweep here would take the
        // sweep lock and walk `tmp/` for every read, in a queue with every publish
        // (`util::lock_temporary` takes the same lock). `gc` sweeps
        // (`util::sweep_temporary`) and is where a sweep that fails is reported, and an
        // initialisation sweeps before it claims (`lifecycle::Initialisation::claim`).
        Ok(repo)
    }

    pub fn source_url(&self) -> Option<&str> {
        self.source_url.as_deref()
    }

    /// Record the read-only source Git URL in `.arche/config`.
    pub fn set_source_url(&self, url: &str) -> Result<()> {
        let url = url.trim();
        if url.is_empty() {
            bail!("source URL must not be empty");
        }
        let mut config = String::from("format = 2\n");
        if let Some(remote) = self.remote_url() {
            config.push_str(&format!("remote={remote}\n"));
        }
        config.push_str(&format!("source={url}\n"));
        write_atomic(&self.dir.join("config"), config.as_bytes(), &self.tmp)
    }

    pub fn remote_url(&self) -> Option<&str> {
        self.remote_url.as_deref()
    }

    pub fn set_remote(&self, remote: &str) -> Result<()> {
        let path = self.dir.join("config");
        let text = fs::read_to_string(&path).unwrap_or_default();
        let mut lines = text
            .lines()
            .filter(|line| !line.starts_with("remote="))
            .map(str::to_owned)
            .collect::<Vec<_>>();
        lines.push(format!("remote={remote}"));
        // `config` is read on every open, so it is published whole like a ref: a
        // process killed mid-write would otherwise leave a config that no longer
        // names its remote.
        write_atomic(
            &path,
            format!("{}\n", lines.join("\n")).as_bytes(),
            &self.tmp,
        )
    }

    /// Point a ref at a commit. Used by the remote client.
    ///
    /// It takes `refs.lock`, so a ref this writes is one no other ref edit can interleave
    /// with: a clone names the branches it adopted after their commits are here, and a
    /// rebase moves the branch it rewrote, both through this entry.
    pub fn set_ref(&self, name: &str, hash: CommitHash) -> Result<()> {
        let _lock = self.lock_refs()?;
        write_ref_file(&self.dir, name, hash)
    }

    /// Remove a ref this repository must no longer name. Used by the remote client.
    ///
    /// The counterpart of [`Self::set_ref`] for the refs a remote owns: a
    /// `refs/remotes/origin/<branch>` names a branch another repository holds, so a
    /// branch it deleted is one this repository has to stop naming. A ref that is
    /// not there is not an error - the caller works from a listing other clients
    /// change as well, and two of them removing the same ref is the answer "it is
    /// gone", the same judgement [`Self::ref_hash`] makes for a ref that goes away.
    pub fn delete_ref(&self, name: &str) -> Result<()> {
        if !valid_ref_name(name) {
            bail!("refusing to delete ref {name}: not a ref path");
        }
        // Under the same lock a ref is written under, so a delete cannot interleave with the
        // comparison and write of a ref update.
        let _lock = self.lock_refs()?;
        match fs::remove_file(self.dir.join(name)) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error).with_context(|| format!("delete ref {name}")),
        }
    }

    /// Make `branch` the current branch without changing its commit.
    pub fn set_head(&self, branch: &str) -> Result<()> {
        write_head_file(&self.dir, &format!("ref: refs/heads/{branch}\n"))
    }

    /// Serialise the transfers that read and write the remote-tracking refs.
    ///
    /// `refs/remotes/origin/*` is not a set of refs one transfer edits one by one: it
    /// is one answer read from one listing of the remote, and a branch that listing
    /// does not name is one the remote no longer has, so its ref is removed
    /// ([`Self::delete_ref`]). Reading that listing and writing the refs it implies
    /// is therefore one step, and this lock is what makes it one. Without it a
    /// transfer applies a listing older than a ref another transfer already wrote
    /// from a newer one - removing the remote-tracking ref of a branch the remote
    /// has just gained - and nothing restores it: every reader of these refs reads
    /// that answer as the remote's, which is what a push sends as the value its
    /// remote branch must still have, what `arche checkout <branch>` starts from,
    /// and what decides whether a branch exists on the remote at all.
    ///
    /// Only a transfer takes it, and only for that step: the remote-tracking refs are
    /// a client's copy of another repository's branch set, so a local ref edit
    /// ([`Self::update_ref_checked`], [`Self::branch_create`]) has nothing to do with
    /// it and does not queue on it. A push is the other writer of the same fact: it
    /// records the tip it left on the remote as `refs/remotes/origin/<branch>`, which
    /// is another answer about that branch set, so it takes this lock for that write
    /// too - a tip recorded outside it can be overwritten (or pruned) by a transfer
    /// applying a listing read before the push, which is exactly the stale `expected`
    /// the push records to prevent.
    pub fn lock_remote_refs(&self) -> Result<FileLock> {
        lock_file(&self.dir.join("remotes.lock"))
    }

    /// Read a commit by hash. Used by the remote client.
    pub fn read_commit(&self, hash: CommitHash) -> Result<Commit> {
        self.commits.read(hash)
    }

    /// Replace index and worktree with the snapshot recorded by `hash`.
    pub fn adopt_commit(&self, hash: CommitHash) -> Result<()> {
        let commit = self.commits.read(hash)?;
        let snapshot = Snapshot::from_entries(commit.objects);
        self.write_snapshot(SnapshotName::Index, &snapshot)?;
        self.write_snapshot(SnapshotName::Worktree, &snapshot)?;
        Ok(())
    }

    /// Branches fetched from the configured remote.
    pub fn remote_branches(&self) -> Result<Vec<(String, CommitHash)>> {
        refs_under(&self.dir, "refs/remotes/origin")
    }

    /// Whether a packed record already contains this kind/hash.
    pub fn has_packed_record(&self, kind: PackKind, hash: Hash32) -> Result<bool> {
        crate::pack::contains(&self.dir, kind, hash)
    }

    /// Whether a loose or packed record for this kind/hash exists locally.
    ///
    /// The judgement is [`crate::store::stored_record`]'s, the one the writing side asks
    /// before it publishes a record; keeping one implementation is what makes "already
    /// here" mean the same thing to a reader and to a writer.
    pub fn has_record(&self, kind: PackKind, hash: Hash32) -> Result<bool> {
        let root = match kind {
            PackKind::Object => self.dir.join("objects"),
            PackKind::Symbol => self.dir.join("symbols"),
            PackKind::Commit => self.dir.join("commits"),
            // A pack is not a record under one of the three trees.
            PackKind::Pack => return Ok(false),
        };
        crate::store::stored_record(&root, kind, hash)
    }

    /// Whether this repository can serve the record `kind` stores under `hash`: the loose file under
    /// that name when it is that record, or a pack that holds the name
    /// ([`crate::store::serves_the_record`]).
    ///
    /// [`Self::has_record`] answers whether the name is taken, which is what a reader needs; a caller
    /// that would skip carrying a record because it has one has to ask this, because a loose file is
    /// written under its final name and a file that names a record without being it takes the name as
    /// well - a transfer that went by the name would never carry the record that can be served, and
    /// the damaged one would stay unreadable where it is.
    ///
    /// The local transport repairs such a file by taking the record it copies anyway
    /// ([`crate::repo::Repository::adopt_record`] in `arche_client`'s copy), and this is what lets a
    /// fetch over the network repair it the same way, by carrying the record it was told about.
    pub fn serves_record(&self, kind: PackKind, hash: Hash32) -> Result<bool> {
        let root = match kind {
            PackKind::Object => self.dir.join("objects"),
            PackKind::Symbol => self.dir.join("symbols"),
            PackKind::Commit => self.dir.join("commits"),
            // A pack is not a record under one of the three trees: a pack file is judged by the record
            // set its name stands for ([`crate::pack::occupant`], [`Self::serves_listed`]).
            PackKind::Pack => return Ok(false),
        };
        crate::store::serves_the_record(&root, kind, hash)
    }

    /// Whether this repository already serves what a listing named, by the name the listing gave.
    ///
    /// The names are the ones a listing hands out: a record of the three record trees
    /// ([`crate::listing::relative_record`], read back into the record it addresses by
    /// [`crate::listing::record_named`]) and, from a server that lists the files it has on disk, a pack
    /// under `packs/<hash>.pack`. A record is answered by [`Self::serves_record`], and a pack by the
    /// record set its file earns ([`crate::pack::occupant`]): a pack is named after the set it holds,
    /// and this repository's pack holds its own records - the union of what it fetched and what it
    /// committed - which in general is not the set the other end stores. Equal names are equal sets; a
    /// different name says nothing, so the pack is carried.
    ///
    /// A name that is neither is answered `false`: it is not a name this repository serves, so a
    /// transfer asks the other end for it.
    pub fn serves_listed(&self, relative: &str) -> Result<bool> {
        // The name is external input (a `LIST`/`GET` line, a listing from the other end), and
        // it is about to become a path under this repository. Calling it here means every
        // caller is held to the same answer: `objects/../../config` is not a record this
        // repository serves, whatever the caller checked first.
        if !valid_record_path(relative) {
            return Ok(false);
        }
        let path = self.dir.join(relative);
        if let Some(stem) = relative
            .strip_prefix("packs/")
            .and_then(|rest| rest.strip_suffix(".pack"))
        {
            let Ok(name) = Hash32::from_hex(stem) else {
                return Ok(false);
            };
            // A pack written by a version that appended to it without renaming still disagrees with its
            // name, so the file is checked against the name rather than trusted for existing - the same
            // judgement the writer makes ([`crate::pack::occupant`]), so that "already here" means one
            // thing.
            return Ok(crate::pack::occupant(&path, name) == crate::pack::Occupant::Earns);
        }
        let Some((kind, hash)) = crate::listing::record_named(relative) else {
            return Ok(false);
        };
        self.serves_record(kind, hash)
    }

    /// Read a transferable record, falling back to packed records.
    ///
    /// Auto-repack can remove a loose file between `LIST` and `GET`. The
    /// fallback keeps an in-flight fetch working when that happens, and it is
    /// always a lookup by the name the request came in with - object, symbol,
    /// commit and pack are all addressed by their hash - never "some record of
    /// that kind": a name nothing is stored under is answered as absent, so a
    /// fetch cannot take another record's bytes under this one's name.
    ///
    /// This is the whole of the record as one value. A caller that answers with the record
    /// asks [`Self::read_record`] instead, so that what it holds of a record that is a
    /// record set - a pack - is a piece of it and not the file.
    pub fn record_bytes(&self, relative: &str) -> Result<Option<Vec<u8>>> {
        let mut bytes = Vec::new();
        let here = self.read_record(relative, &mut |piece| {
            bytes.extend_from_slice(piece);
            Ok(true)
        })?;
        Ok(here.then_some(bytes))
    }

    /// Read a transferable record into `into`, a piece at a time, and answer whether this
    /// repository has that name.
    ///
    /// The name is looked up exactly as [`Self::record_bytes`] looks it up - the loose file
    /// under that path, then the packs of this repository for the hash it ends in - and what
    /// differs is who owns the bytes while they are read: `into` is asked about each piece
    /// and answers whether it wants the next one. A caller that is answering with the record
    /// decides there what a record may cost: it appends the pieces to the answer it is
    /// building, and a record that is larger than an answer may be - or one the process has
    /// no room for right now - stops the read where it is (`false`) instead of walking bytes
    /// it will not carry.
    ///
    /// `false` as the answer means "no such name": this repository does not serve it, which
    /// is [`Self::record_bytes`]'s `None`.
    pub fn read_record(
        &self,
        relative: &str,
        into: &mut dyn FnMut(&[u8]) -> Result<bool>,
    ) -> Result<bool> {
        // `relative` is the name the request came in with, and it becomes a path under
        // `.arche`: the trust boundary between "a name" and "a path" belongs here, not in the
        // one caller that happens to validate first. A name that is not a record name is
        // absent, so it cannot read `.arche` outside the record trees (or a symlink's target).
        if !valid_record_path(relative) {
            return Ok(false);
        }
        match File::open(self.dir.join(relative)) {
            Ok(mut file) => {
                let mut piece = vec![0u8; LOOSE_PIECE];
                loop {
                    let count = file.read(&mut piece)?;
                    if count == 0 {
                        return Ok(true);
                    }
                    if !into(&piece[..count])? {
                        return Ok(true);
                    }
                }
            }
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                return Err(error.into());
            }
            Err(_) => {}
        }
        let name = relative.rsplit('/').next().unwrap_or(relative);
        if relative.starts_with("objects/") {
            let Ok(hash) = ObjectHash::from_hex(name) else {
                return Ok(false);
            };
            // A loose object is a header and a payload; a packed one is the payload alone, so
            // the header is written before the pack's first piece and not again - which is
            // also how [`Self::record_bytes`] reads the two into one value. A payload read in
            // several pieces (64 KiB a piece) is still one object: the header belongs to the
            // object, not to a piece of it.
            let mut wrote_the_header = false;
            let found =
                crate::pack::find_into(&self.dir, PackKind::Object, hash.0, &mut |piece| {
                    if !wrote_the_header {
                        wrote_the_header = true;
                        if !into(b"DSO2")? {
                            return Ok(false);
                        }
                    }
                    into(piece)
                })?;
            if found && !wrote_the_header && !into(b"DSO2")? {
                return Ok(true);
            }
            return Ok(found);
        }
        if relative.starts_with("symbols/") {
            let Ok(hash) = SymbolHash::from_hex(name) else {
                return Ok(false);
            };
            return crate::pack::find_into(&self.dir, PackKind::Symbol, hash.0, into);
        }
        if relative.starts_with("commits/") {
            let Ok(hash) = CommitHash::from_hex(name) else {
                return Ok(false);
            };
            return crate::pack::find_into(&self.dir, PackKind::Commit, hash.0, into);
        }
        if let Some(hex) = relative
            .strip_prefix("packs/")
            .and_then(|rest| rest.strip_suffix(".pack"))
        {
            // A pack is named after the record set it holds, so its name is the
            // whole of what a request for it asks for: a pack that is not a file of
            // its own - one a bundle carried as a record - is looked up under that
            // same address. Anything else answers "not here": the bytes of another
            // pack are not the bytes this name stands for, and a fetch that took
            // them would store one pack under another's name and lose what only the
            // missing one holds.
            let Ok(hash) = Hash32::from_hex(hex) else {
                return Ok(false);
            };
            return crate::pack::find_into(&self.dir, PackKind::Pack, hash, into);
        }
        Ok(false)
    }

    /// Transferable record paths needed by one branch, or `None` when this
    /// repository has no such branch.
    ///
    /// The listing itself lives in [`crate::listing`], together with the version it
    /// is computed for: a transfer reads it one page at a time, and every page is a
    /// slice of the same answer. That shared answer is the only form a listing has -
    /// there is no owned copy of it ([`crate::listing::RecordListing`]) - so a caller
    /// that keeps one cannot turn a listing back into "one `Vec` of every name".
    pub fn branch_record_listing(
        &self,
        branch: &str,
    ) -> Result<Option<Arc<crate::listing::RecordListing>>> {
        crate::listing::branch(self, branch)
    }

    /// Every record this repository can serve a transfer, under the path it is
    /// asked for.
    ///
    /// See [`crate::listing`] for what is listed and for the version the answer is
    /// computed for; the answer is shared rather than copied, because an answer that
    /// names every record of a repository is the repository's size, and a copy of it
    /// is another allocation of that size ([`crate::listing::RecordListing`]).
    pub fn all_record_listing(&self) -> Result<Arc<crate::listing::RecordListing>> {
        crate::listing::all(self)
    }

    /// Every symbol record this repository can serve, under the path a transfer asks it
    /// for.
    ///
    /// The symbols are the part of a listing that is the same for every branch, and
    /// they are what a push sends of the symbol store: see [`crate::listing::symbols`].
    pub fn symbol_record_listing(&self) -> Result<Arc<Vec<String>>> {
        crate::listing::symbols(self)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn intern(&self, text: &str) -> Result<SymbolHash> {
        self.symbols.intern(text)
    }

    pub fn resolve(&self, hash: impl Into<SymbolHash>) -> Result<String> {
        self.symbols.resolve(hash.into())
    }

    pub fn read(&self, hash: ObjectHash) -> Result<Object> {
        Object::load(self, hash)
    }

    /// A flow is shown with the display name of the requirement function it
    /// implements. Falls back to `None` when the function has no display name.
    pub fn interaction_flow_display_name(&self, flow: &InteractionFlow) -> Result<Option<String>> {
        let function_qname = self.resolve(flow.function())?;
        if function_qname.is_empty() {
            return Ok(None);
        }
        let Ok(hash) = self.find_by_qname(&function_qname) else {
            return Ok(None);
        };
        let Object::RequirementFunction(function) = self.read(hash)? else {
            return Ok(None);
        };
        let display_name = function.display_name().trim();
        Ok((!display_name.is_empty()).then(|| display_name.to_owned()))
    }

    fn save_object(&self, object: &Object) -> Result<ObjectHash> {
        object.save(self)
    }

    pub fn list_objects(&self) -> Result<Vec<(ObjectHash, Object)>> {
        let snapshot = self.worktree_snapshot()?;
        let mut result = Vec::with_capacity(snapshot.entries().len());
        for (_, hash) in snapshot.entries() {
            result.push((*hash, self.read(*hash)?));
        }
        Ok(result)
    }

    pub fn find_by_qname(&self, qname: &str) -> Result<ObjectHash> {
        let target = SymbolHash::of(qname);
        self.worktree_snapshot()?
            .get(target)
            .ok_or_else(|| anyhow::anyhow!("object {qname} not found"))
    }

    pub fn head_snapshot(&self) -> Result<Snapshot> {
        Ok(Snapshot::from_entries(self.head()?.objects))
    }

    /// Decoded `index` snapshot, shared with every other read-only caller.
    ///
    /// The decode is cached and handed out behind an [`Arc`], so reads cost a
    /// clone of the [`Arc`]; use [`Self::editable_index_snapshot`] when the
    /// caller needs its own copy to modify.
    pub fn index_snapshot(&self) -> Result<Arc<Snapshot>> {
        self.snapshot(SnapshotName::Index)
    }

    /// Decoded `worktree` snapshot, shared with every other read-only caller.
    pub fn worktree_snapshot(&self) -> Result<Arc<Snapshot>> {
        self.snapshot(SnapshotName::Worktree)
    }

    /// The `index` table opened for one operation, with the file's publish lock
    /// and the repository's maintenance lock held until the edit is published.
    ///
    /// Callers need their own copy because they change it; the name keeps that
    /// cost visible at the call site, and read-only callers use
    /// [`Self::index_snapshot`] instead. See [`RepositoryEdit`] for what the two
    /// locks cover and [`SnapshotEdit`] for why the entries one operation writes
    /// have to reach the file together.
    fn editable_index_snapshot(&self) -> Result<RepositoryEdit> {
        self.edit_snapshot(SnapshotName::Index)
    }

    /// The `worktree` table opened for one operation, with the same locks held
    /// until the edit is published.
    ///
    /// One call stack holds one edit per table: opening another edit of the same
    /// file waits for the lock the first one holds, which cannot be released
    /// before the call returns.
    fn editable_worktree_snapshot(&self) -> Result<RepositoryEdit> {
        self.edit_snapshot(SnapshotName::Worktree)
    }

    /// Open `name` for a read-modify-write.
    ///
    /// The maintenance lock is taken before the table is read, so the operation
    /// holds it for everything it does after this point - including every object
    /// it saves before it publishes the entries that point at them.
    fn edit_snapshot(&self, name: SnapshotName) -> Result<RepositoryEdit> {
        let write = self.write_guard()?;
        Ok(RepositoryEdit {
            edit: self.snapshots.edit(&self.dir.join(name.file_name()))?,
            _write: write,
        })
    }

    /// Decoded snapshot shared with every other read-only caller.
    fn snapshot(&self, name: SnapshotName) -> Result<Arc<Snapshot>> {
        let path = self.dir.join(name.file_name());
        self.snapshots.read(name, &path, &self.tmp)
    }

    /// Hold off every writer of `name` for a pass that reasons about the table as
    /// a whole, like [`Self::gc`].
    fn lock_snapshot(&self, name: SnapshotName) -> Result<FileLock> {
        lock_file(&lock_path(&self.dir.join(name.file_name())))
    }

    /// Open an operation that writes records: collection is held off and the one
    /// change of the record set is recorded when the first record lands.
    ///
    /// The rule - when it has to be held, what it covers, and why a collection pass
    /// is the only thing that queues on it - lives with the lock itself
    /// ([`crate::maintenance::write_guard`]); what the guard adds to it is the record
    /// set's change ([`WriteGuard`], [`records::Operation`]). Nested guards are one
    /// operation: a publication inside the push that publishes it records one change, and
    /// the lease lasts until the outer guard goes.
    pub fn write_guard(&self) -> Result<WriteGuard> {
        Ok(WriteGuard::new(
            crate::maintenance::write_guard(&self.dir)?,
            &self.records,
        ))
    }

    /// The exclusive side of the same lock, for a pass that deletes what no
    /// reference points at.
    fn collection_guard(&self) -> Result<WriteGuard> {
        Ok(WriteGuard::new(
            crate::maintenance::collection_guard(&self.dir)?,
            &self.records,
        ))
    }

    /// Publish a table into one of the snapshot files.
    ///
    /// A [`RepositoryEdit`] is the table one operation built while holding both
    /// the file's publish lock and the maintenance lock, so publishing it is the
    /// last step of that operation; a plain [`Snapshot`] replaces the file, for
    /// the callers that own the whole table (adopting a commit, a reset, a
    /// checkout).
    ///
    /// Both publish a worktree table that may point at records the publish
    /// itself creates: [`Self::prepare_snapshot`] normalises worktree references
    /// and saves the rewritten objects before the table that points at them
    /// lands. That is why the replacing side takes the maintenance lock too,
    /// even though it owns the whole table - it is a producer inside the window
    /// [`Self::write_guard`] describes.
    fn write_snapshot<'a>(
        &self,
        name: SnapshotName,
        snapshot: impl Into<SnapshotPublish<'a>>,
    ) -> Result<()> {
        let path = self.dir.join(name.file_name());
        match snapshot.into() {
            SnapshotPublish::Replace(snapshot) => {
                // Held over the normalisation: the objects it saves are
                // unreferenced until the table below is published.
                let _write = self.write_guard()?;
                let snapshot = self.prepare_snapshot(name, snapshot)?;
                self.snapshots.write(name, &path, &self.tmp, &snapshot)
            }
            SnapshotPublish::Update(edit) => {
                self.snapshots.update(name, &self.tmp, edit, |edited| {
                    self.prepare_snapshot(name, edited)
                })
            }
        }
    }

    /// The table as it is published: worktree references are normalised to point
    /// at the current version of each object.
    fn prepare_snapshot(&self, name: SnapshotName, snapshot: &Snapshot) -> Result<Snapshot> {
        match name {
            SnapshotName::Worktree => self.normalize_snapshot(snapshot),
            SnapshotName::Index => Ok(snapshot.clone()),
        }
    }

    /// The worktree table with every reference naming the current version of
    /// its object.
    ///
    /// Each entry is decoded once and its references are kept, so the rewrite
    /// that follows is a walk over those recorded hashes. Only the entries that
    /// referenced a version this publish replaced are decoded again: the
    /// referrer index built during the first pass is what says which they are,
    /// instead of re-reading the whole table round after round. For a repo whose
    /// edits touch one object, the cost is one pass over the table plus the
    /// handful of objects that actually move - not 64 passes over every entry
    /// and every reference it points at.
    fn normalize_snapshot(&self, snapshot: &Snapshot) -> Result<Snapshot> {
        let entries = snapshot.entries();
        let mut result = snapshot.clone();
        let mut replaced: HashMap<ObjectHash, ObjectHash> = HashMap::new();
        // The hashes the table currently names. A reference that is already one
        // of them names the current version and needs no lookup at all.
        let mut current: HashSet<ObjectHash> = entries.iter().map(|(_, hash)| *hash).collect();
        // qname of a hash that is *not* in the table any more, decoded once per
        // hash for the whole rewrite.
        let mut stale: HashMap<ObjectHash, Option<SymbolHash>> = HashMap::new();
        let mut references: Vec<Vec<ObjectHash>> = Vec::with_capacity(entries.len());
        let mut referrers: HashMap<ObjectHash, Vec<usize>> = HashMap::new();
        for (index, (_, hash)) in entries.iter().enumerate() {
            let refs = match self.read(*hash) {
                Ok(object) => object.references(),
                Err(_) => Vec::new(),
            };
            for value in &refs {
                referrers.entry(*value).or_default().push(index);
            }
            references.push(refs);
        }

        let mut pending: Vec<usize> = (0..entries.len()).collect();
        let mut queued: HashSet<usize> = pending.iter().copied().collect();
        let mut budget = entries.len().saturating_mul(8).max(64);
        while let Some(index) = pending.pop() {
            queued.remove(&index);
            if budget == 0 {
                bail!("worktree references did not converge");
            }
            budget -= 1;
            let (qname, hash) = entries[index];
            let mut resolved = Vec::with_capacity(references[index].len());
            for value in &references[index] {
                let target = match replaced.get(value) {
                    Some(current) => Some(*current),
                    None if current.contains(value) => Some(*value),
                    None => match stale.get(value) {
                        Some(target) => *target,
                        None => {
                            let target = self.read(*value).ok().map(|object| object.qname());
                            stale.insert(*value, target);
                            target
                        }
                    }
                    .and_then(|qname| result.get(qname)),
                };
                resolved.push(target.unwrap_or(*value));
            }
            if resolved == references[index] {
                continue;
            }
            let Ok(mut object) = self.read(hash) else {
                continue;
            };
            let mut next = resolved.into_iter();
            object.for_each_reference_mut(|value| {
                if let Some(replacement) = next.next() {
                    *value = replacement;
                }
            });
            let new_hash = self.save_object(&object)?;
            result.insert(qname, new_hash);
            replaced.insert(hash, new_hash);
            current.remove(&hash);
            current.insert(new_hash);
            references[index] = object.references();
            // Whatever pointed at the version this entry just replaced has to be
            // looked at again; nothing else can have changed.
            if let Some(indices) = referrers.get(&hash) {
                for referrer in indices {
                    if queued.insert(*referrer) {
                        pending.push(*referrer);
                    }
                }
            }
        }
        Ok(result)
    }

    pub fn current_branch(&self) -> Result<String> {
        let text = fs::read_to_string(self.dir.join("HEAD")).context("read HEAD")?;
        let text = text.trim();
        text.strip_prefix("ref: refs/heads/")
            .map(str::to_owned)
            .with_context(|| format!("unsupported HEAD {text}"))
    }

    pub fn head_commit(&self) -> Result<CommitHash> {
        let branch = self.current_branch()?;
        let path = self.dir.join("refs/heads").join(branch);
        let text = fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
        CommitHash::from_hex(text.trim())
    }

    pub fn branch_list(&self) -> Result<Vec<String>> {
        Ok(refs_under(&self.dir, "refs/heads")?
            .into_iter()
            .map(|(branch, _)| branch)
            .collect())
    }

    /// Every branch and the commit it points at, read once.
    ///
    /// What a ref listing reports is this pair, and the two have to come from the
    /// same read: reading the branch names first and the ref files again is two
    /// looks at a directory other clients are writing, so one of them can see a
    /// branch the other cannot. [`refs_under`] tolerates a ref that is removed
    /// while it is being read, which makes a listing of a repository that is being
    /// written a listing of the branches it has, not a failed listing.
    pub fn branch_refs(&self) -> Result<Vec<(String, CommitHash)>> {
        refs_under(&self.dir, "refs/heads")
    }

    /// The area a session named `id` stages its records in.
    pub fn incoming_path(&self, id: &str) -> Result<PathBuf> {
        crate::maintenance::incoming_path(&self.dir, id)
    }

    /// Take a staging area of its own for a session named by `prefix`.
    ///
    /// See [`crate::maintenance::lease_session`] for the lease that says the name is
    /// free and that the area still has an owner.
    pub fn lease_incoming_session(&self, prefix: &str) -> Result<(String, Lease)> {
        crate::maintenance::lease_session(&self.dir, prefix)
    }

    /// Remove the staging areas, and the leases left over from them, that a session
    /// with no owner left behind.
    ///
    /// Collecting a leftover is best effort ([`crate::util::Lease::collect`]): what
    /// cannot be removed is left for the next pass, and the answer is what this one
    /// collected - a repository whose `incoming/` cannot be looked at is one whose
    /// leftovers stay until it can, not one whose operations fail.
    pub fn sweep_incoming(&self) -> usize {
        crate::maintenance::sweep(&self.dir)
    }

    /// Write one record into the staging area `id`.
    pub fn stage_incoming(&self, id: &str, relative: &str, bytes: &[u8]) -> Result<()> {
        crate::maintenance::stage(&self.dir, &self.tmp, id, relative, bytes)
    }

    /// Move a staging area's records into the record trees.
    ///
    /// A record tree is content addressed: objects, symbols and commits are stored
    /// under the hash of their content, and a pack under the hash of the record
    /// set it holds, and the name is the only thing that points at a record. A
    /// staged record therefore has to be the record its name spells before it is
    /// stored ([`check_record_content`]), and a record already stored under that
    /// name is never swapped for different bytes: one push - or one fetch from a
    /// server that answers the wrong bytes - otherwise replaces a record this
    /// repository serves, and every later read of that name fails with nothing left
    /// to say where the bytes came from.
    ///
    /// The whole area is checked before anything is moved, so a transfer that
    /// carries one record its name does not vouch for is refused whole instead of
    /// leaving half of it in the trees. Naming a pack aside - the one action that moves a
    /// record set this repository already holds - is part of that same rule: it happens
    /// once every record of the area has checked out, so a refused transfer leaves this
    /// repository with the record sets it found.
    ///
    /// Returns how many records were written. A record the repository already
    /// stores byte for byte is not one of them: it goes with the area.
    ///
    /// A pack is published in the format this repository's packs are in, whether or not it
    /// arrived in it ([`Self::writes_legacy`]): the format of a record set is the
    /// repository's, and only [`Self::repack`] and [`Self::repack_legacy`] change it, so a
    /// push carrying a pack from a repository prepared the other way adds a pack this one
    /// can serve instead of one it cannot ([`crate::pack::write_in_format`]).
    ///
    /// A pack's index is what this repository answers "held" and "served" with from then on
    /// ([`crate::pack::contains`]), so the records it describes are checked before it lands:
    /// the record section is walked as the section it is - every record hashed against the
    /// name its own header gives it - and the index has to name exactly those records, which
    /// is also what a conversion to this repository's format writes. The packs it holds as
    /// records are checked the same way ([`crate::pack::check_records`]). A pack that names
    /// one record and carries another's bytes, or leaves a record out of its index - what a
    /// constructed push, or a fetch from a server that answers the wrong bytes, brings - is
    /// refused whole, the way a loose record whose content its name does not describe is, and
    /// no name in it becomes a name this repository serves.
    ///
    /// Collection stays off for the import - the commit that makes a bundle's
    /// objects reachable may be the last record to move, and a pass must not run
    /// with the objects in place and the commit still in `incoming/`.
    pub fn publish_incoming(&self, id: &str) -> Result<usize> {
        let incoming = self.incoming_path(id)?;
        if !incoming.is_dir() {
            return Ok(0);
        }
        let _write = self.write_guard()?;
        (|| -> Result<usize> {
            // What this repository writes its packs in: both ends of a transfer carry
            // packs, and what one of them prepared its repository for is not what this
            // repository is prepared for.
            let legacy = self.writes_legacy(Format::Unchanged, &self.pack_files()?)?;
            let mut plan = Vec::new();
            // The packs that hold a name an arriving pack earns and hold other records
            // there: they are given the names their records earn, so the names the
            // arrivals need are free. Which files those are is decided here, where nothing
            // is moved yet.
            let mut aside = Vec::new();
            for path in list_files(&incoming)? {
                let mut relative = path
                    .strip_prefix(&incoming)?
                    .to_string_lossy()
                    .replace('\\', "/");
                if !valid_record_path(&relative) {
                    bail!("invalid incoming record {relative}");
                }
                let (kind, mut hash) = record_path_name(&relative)?;
                // Whether the file that arrived has to be written again in this
                // repository's format while it is published. Only a pack can need it, and
                // only when the sender prepared its own repository for the other format.
                let mut convert = false;
                // A record of a snapshot is small enough to be read and checked as it
                // is. A pack is a container - far too large to hold in memory for a
                // check - so its shape is checked, and the name it earns is read from
                // the record set inside it; what it holds is checked a record at a time
                // once the name settles whether it is published at all
                // ([`crate::pack::check_records`]).
                let bytes =
                    if kind == PackKind::Pack {
                        crate::pack::check_file(&path).with_context(|| {
                            format!("incoming record {relative} is not a pack this build can read")
                        })?;
                        // A pack, like every other record, is stored under the hash of what
                        // it holds - here the record set inside it. A pack that arrived
                        // under another name is stored under the name its records earn: a
                        // version that appended to a pack without renaming, or a sender
                        // that picked the name, cannot make this repository serve a name
                        // that describes other records, and the records themselves are not
                        // lost over it.
                        let named = crate::pack::stored_name(&path).with_context(|| {
                            format!("incoming record {relative}: read the records it holds")
                        })?;
                        if named != hash {
                            relative = format!("packs/{}.pack", named.to_hex());
                            hash = named;
                        }
                        // A pack holds the same record set in either format, but this
                        // repository reads one of them: what arrived in the other is written
                        // again in this one while it is published
                        // ([`Self::writes_legacy`]). `legacy` says what is written here -
                        // the v1 pack when it is `true` - and `is_indexed` says what arrived,
                        // so the two agree exactly when the pack has to be converted: a v1
                        // pack in an indexed repository, or an indexed pack in a legacy one.
                        convert = crate::pack::is_indexed(&path)? == legacy;
                        None
                    } else {
                        let bytes =
                            fs::read(&path).with_context(|| format!("read {}", path.display()))?;
                        check_record_content(kind, hash, &bytes).with_context(|| {
                    format!("incoming record {relative} is not the content its name is the hash of")
                })?;
                        Some(bytes)
                    };
                let target = self.dir.join(&relative);
                let replace = match &bytes {
                    // What this repository already stores under the name settles the
                    // move: identical bytes are already published, and a served record is
                    // never swapped for different ones.
                    Some(bytes) => match self.stored_record(kind, hash)? {
                        Some(stored) if stored == *bytes => false,
                        Some(stored) => {
                            if check_record_content(kind, hash, &stored).is_ok() {
                                // Two contents under one name mean that one of them is
                                // not what the name says; the copy that is here is the
                                // one that works, so the transfer that brought the other
                                // is refused rather than allowed to overwrite it.
                                bail!(
                                    "incoming record {relative} would replace a record this repository serves with different bytes"
                                );
                            }
                            // What is stored cannot be served at all - it is not what
                            // its name says - so the checked copy repairs it instead of
                            // replacing content that worked.
                            true
                        }
                        None => true,
                    },
                    None => {
                        // What stands on the name the pack earns is the one judgement of
                        // "these records are already here" ([`crate::pack::occupant`]): an
                        // identical file, and a pack that grew by appending, both hold this
                        // very record set, and neither is a reason to carry the arrival
                        // again.
                        match crate::pack::occupant(&target, hash) {
                            // Nothing stands here, or nothing can be served from what
                            // does: the records that arrived are the ones this name should
                            // answer with.
                            crate::pack::Occupant::Free | crate::pack::Occupant::Unreadable => true,
                            crate::pack::Occupant::Earns => false,
                            // The file under this name does not hold the records the
                            // name spells - a pack written by a version that appended to
                            // it without renaming. It keeps what it holds under the name
                            // that content earns, and this name is left free for the pack
                            // that arrived with the right one. Moving it moves a file this
                            // repository holds, so it is only planned here and taken once
                            // the whole area has checked out ([`Self::free_pack_name`]).
                            //
                            // One name is planned once: two arrivals can earn the same
                            // name (the same records carried under two names), and the
                            // second entry would be a name the first one has already
                            // freed.
                            crate::pack::Occupant::AnotherSet => {
                                if !aside.iter().any(|(planned, _)| *planned == target) {
                                    aside.push((target.clone(), hash));
                                }
                                true
                            }
                            // The file standing on this name could not be read this time - a
                            // permission, the process out of file handles, or a file a
                            // concurrent pass kept changing. Nothing is known about the
                            // records under it, so the arrival does not take its name: a
                            // transient failure must not overwrite a pack that may be the
                            // only copy of what it holds.
                            crate::pack::Occupant::Unknown => bail!(
                                "the pack {} cannot be published: the file standing on its name could not be read this time",
                                target.display()
                            ),
                        }
                    }
                };
                if replace {
                    // What a pack's index says about a name is what this repository answers
                    // "held" and "served" with from then on, so it has to be true of the
                    // records before the pack is published: the record section is walked
                    // record by record, and the index has to name exactly those records
                    // ([`crate::pack::check_records`]). A pack that names one record and
                    // carries another's bytes, or holds a record its index does not name -
                    // what a constructed push, or a fetch from a server that answers the
                    // wrong bytes, brings - is refused whole, so no name in it becomes a
                    // name this repository serves.
                    if kind == PackKind::Pack {
                        crate::pack::check_records(&path).with_context(|| {
                            format!(
                                "incoming record {relative} does not hold the records its index names"
                            )
                        })?;
                    }
                    plan.push(Landing {
                        path,
                        target,
                        convert,
                    });
                }
            }
            // The whole area has checked out, so what this transfer does to the record
            // sets this repository holds can begin. A pack that stood on a name an arrival
            // earns is named aside first: the file keeps its records and takes the name
            // they earn, and a set already stored under that name is a copy of it and is
            // the one to go ([`Self::name_pack`]). Nothing irreversible happens before this
            // point, so a transfer this area's checks refuse leaves this repository as it
            // found it.
            for (path, name) in aside {
                // The name is freed the way a publication frees it, by the same judgement
                // ([`Self::free_pack_name`]): one entry may already have been resolved by
                // another, since naming a pack aside hands the file standing on its name
                // the name that file earns, which may be an entry of this same list. What
                // cannot be freed is refused, because the landing writes the set its name
                // spells and a name still holding another set would replace it.
                self.free_pack_name(&path, name, &[])?;
            }
            let mut count = 0;
            for landing in plan {
                if let Some(parent) = landing.target.parent() {
                    fs::create_dir_all(parent)?;
                }
                // Every record that lands is one a listing has to name from now on, and
                // the directory it landed in already existed in most cases: the record
                // set's version - and the lease that says the set is moving - is what says
                // a listing computed now is not the answer for later
                // ([`crate::records`]). It moves once for the whole publication and before
                // the first record lands, not once per record: what has to be visible is
                // that this area is being published, not how many records it carries.
                self.records.writing(|| {
                    if landing.convert {
                        // Written under the name it earned, in the format this repository
                        // holds: a conversion that fails publishes nothing, and the file
                        // it was writing goes with the guard
                        // ([`crate::util::write_atomic_with`]).
                        Ok(crate::util::write_atomic_with(
                            &landing.target,
                            &self.tmp,
                            |file| crate::pack::write_in_format(&landing.path, file, !legacy),
                        )?)
                    } else {
                        Ok(fs::rename(&landing.path, &landing.target)?)
                    }
                })?;
                count += 1;
            }
            let _ = fs::remove_dir_all(&incoming);
            Ok(count)
        })()
    }

    /// Give up the staging area `id`, records and all.
    pub fn discard_incoming(&self, id: &str) -> Result<()> {
        crate::maintenance::discard(&self.dir, id)
    }

    /// Take a record another repository holds, with the judgement a transport's arrival
    /// gets.
    ///
    /// A transfer between two directories copies the record trees file by file rather than
    /// staging them ([`Self::publish_packs_of`] is the pack half of the same transfer), so
    /// the checks [`Self::publish_incoming`] makes for a staged record have to be made
    /// there too - or one repository's records answer differently depending on which
    /// transport carried them, which is how a record that a network transfer would refuse
    /// or repair gets stored, skipped or spread by a same-machine one.
    ///
    /// So `bytes` are checked against the name first: a record whose content its name does
    /// not describe is not stored at all, which is what keeps a repository that holds one
    /// from handing it on. What this repository stores under the name then settles the
    /// move, on the same terms as a staged record: identical bytes are already published, a
    /// record it serves is never swapped for different ones, and one it cannot serve - the
    /// half-written or overwritten file a killed writer leaves - is repaired by the checked
    /// copy instead.
    ///
    /// The write is the caller's to guard: this takes no lock of its own, because a
    /// transfer takes the guard once for the whole move rather than once per record. A
    /// caller therefore holds [`Self::write_guard`] across the call, as
    /// [`Self::publish_incoming`] does, so that the record lands inside an operation whose
    /// change is recorded - the window a collection pass leaves alone. A record written
    /// outside one can be collected before the reference that names it is published.
    ///
    /// Returns whether the record had to be written.
    pub fn adopt_record(&self, kind: PackKind, hash: Hash32, bytes: &[u8]) -> Result<bool> {
        if kind == PackKind::Pack {
            bail!("a pack is published as a record set, not taken as a record");
        }
        check_record_content(kind, hash, bytes).with_context(|| {
            format!(
                "record {} is not the content its name is the hash of",
                hash.to_hex()
            )
        })?;
        match self.stored_record(kind, hash)? {
            Some(stored) if stored == bytes => Ok(false),
            Some(stored) => {
                if check_record_content(kind, hash, &stored).is_ok() {
                    // Two contents under one name mean that one of them is not what the
                    // name says; the copy that is here is the one that works, so the
                    // record that came with different bytes is refused rather than allowed
                    // to replace it ([`Self::publish_incoming`] makes the same call).
                    bail!(
                        "record {} would replace a record this repository serves with different bytes",
                        hash.to_hex()
                    );
                }
                // What is stored cannot be served at all, so the checked copy repairs it.
                self.write_record_file(kind, hash, bytes)?;
                Ok(true)
            }
            None => {
                self.write_record_file(kind, hash, bytes)?;
                Ok(true)
            }
        }
    }

    /// Store one loose record under the name it is stored by.
    fn write_record_file(&self, kind: PackKind, hash: Hash32, bytes: &[u8]) -> Result<()> {
        let directory = match kind {
            PackKind::Object => "objects",
            PackKind::Symbol => "symbols",
            PackKind::Commit => "commits",
            PackKind::Pack => bail!("a pack is not stored in a record tree"),
        };
        let path = self
            .dir
            .join(crate::listing::relative_record(directory, hash));
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        // One record of an operation that has not recorded its change yet, or a change of
        // its own when nothing else is writing: either way a listing has to see it
        // ([`crate::records`]).
        self.records
            .writing(|| write_atomic(&path, bytes, &self.tmp))
    }

    /// Publish the packs another repository holds into this one, in this repository's
    /// format.
    ///
    /// A transfer between two directories copies record trees file by file, and for an
    /// object, a symbol and a commit that is the whole transfer - once the file under a
    /// name is the record that name spells, which is what [`Self::adopt_record`] checks
    /// as it stores them. A pack is the one record where that holds for what it carries
    /// and not for the file: its format is the repository's ([`Self::writes_legacy`]),
    /// and only the two `repack` forms change it. A pack copied byte for byte from a
    /// repository prepared the other way therefore adds a record this repository cannot
    /// serve - and the transfer that carried it reports success. So a pack is not copied
    /// here: it is staged and published the way a pack that arrived over a transport is
    /// published ([`Self::publish_incoming`]), which stores the record set under the name
    /// it earns and writes it in the format this repository holds.
    ///
    /// Nothing is carried for a pack this repository already holds, and "holds" is
    /// checked rather than assumed: a pack is stored under the hash of the record set
    /// inside it ([`Self::publish_pack`], [`Self::name_pack`]), but a file of that name is
    /// not always that set - a version that appended to a pack without renaming leaves one
    /// whose name describes the set it grew from. So the file under the name is checked
    /// against it, the way [`Self::serves_listed`] checks it; a name that
    /// disagrees is carried, and publishing stores the set under the name it earns (and
    /// moves the file that disagreed to its own). Reading the name is reading the pack's
    /// index, not its records ([`crate::pack::stored_name`]) - the cost of a transfer
    /// stays the size of what the two ends differ by.
    ///
    /// Returns how many records were published.
    pub fn publish_packs_of(&self, source: &Repository) -> Result<usize> {
        if self.dir == source.dir {
            // One repository publishing its own packs would move them through its own
            // staging area and back; a transfer from a repository to itself has carried
            // nothing either way.
            return Ok(0);
        }
        let held = self.dir.join("packs");
        let mut arriving = Vec::new();
        for path in source.pack_files()? {
            // A pack the source collected - a repack, a `gc`, or a `name_pack` moving it to
            // the name its records earn - between that listing and this read is one whose
            // records are in the pack that replaced it: it is skipped here, the way
            // `stored_packs` and `records_of` skip the same state, and the pack that replaced
            // it is another entry of this listing or of the next transfer. Only a file that
            // cannot be read is an error.
            let Some(name) = crate::pack::stored_name_if_there(&path)
                .with_context(|| format!("read the record set {} holds", path.display()))?
            else {
                continue;
            };
            // A file of that name existing is not this repository holding that record
            // set: the name is checked against the file that carries it, so a pack whose
            // name describes another set is not mistaken for one already here - that
            // would skip the set the transfer came for, and both `push` and `fetch`
            // would report success over records that never arrived. The judgement is
            // [`crate::pack::occupant`], the one every place that asks this asks.
            let target = held.join(format!("{}.pack", name.to_hex()));
            let already_held = crate::pack::occupant(&target, name) == crate::pack::Occupant::Earns;
            if !already_held {
                arriving.push(path);
            }
        }
        if arriving.is_empty() {
            return Ok(0);
        }
        // A staging area of its own, leased like a fetch's: publishing moves the copy the
        // transfer wrote and leaves nothing behind for a reader to find in the record
        // trees before it is checked ([`Self::publish_incoming`]).
        let (id, lease) = self.lease_incoming_session(TRANSFER_SESSION_PREFIX)?;
        let published = (|| -> Result<usize> {
            let area = self.incoming_path(&id)?.join("packs");
            fs::create_dir_all(&area).with_context(|| format!("create {}", area.display()))?;
            for path in &arriving {
                let Some(name) = path.file_name() else {
                    continue;
                };
                let target = area.join(name);
                fs::copy(path, &target)
                    .with_context(|| format!("copy {} to {}", path.display(), target.display()))?;
            }
            self.publish_incoming(&id)
        })();
        // The session gives its area and its lease back as one pair, like a fetch
        // (`FetchStaging::drop`): the lease goes first, because it is what says the area
        // still has an owner, then the area - which publishing has usually moved already.
        // Leaving the lease behind would leave `incoming/<id>.lock` with no area next to
        // it, and only a sweep collects that; a same-machine transfer never runs one, so a
        // repository that is only pushed to would collect one such file per transfer.
        drop(lease);
        let _ = self.discard_incoming(&id);
        published
    }

    /// Gather loose object, symbol and commit records without touching packs.
    ///
    /// What is gathered is where each record is, not the record: the pack these become is
    /// written from them one at a time ([`Self::publish_pack`]), so what a fold of the loose
    /// records costs is one place per record. The one thing read here is the four bytes that
    /// say an object file is an object record - the rest of it is not looked at until the
    /// pack that stores it is written.
    fn collect_loose_records(
        &self,
    ) -> Result<(Vec<crate::pack::RecordAt>, Vec<std::path::PathBuf>)> {
        let mut records = Vec::new();
        let mut loose = Vec::new();
        for path in list_files(&self.dir.join("objects"))? {
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            let Ok(hash) = ObjectHash::from_hex(name) else {
                continue;
            };
            // A loose object record is the magic, the record version, the kind and the
            // fields; a pack entry holds the same bytes without the magic.
            if !record_starts_with(&path, crate::store::LOOSE_MAGIC) {
                continue;
            }
            records.push((
                PackKind::Object,
                hash.0,
                crate::pack::RecordPlace::Loose {
                    path: path.clone(),
                    skip: crate::store::LOOSE_MAGIC.len(),
                },
            ));
            loose.push(path);
        }
        for path in list_files(&self.dir.join("symbols"))? {
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            let Ok(hash) = SymbolHash::from_hex(name) else {
                continue;
            };
            records.push((
                PackKind::Symbol,
                hash.0,
                crate::pack::RecordPlace::Loose {
                    path: path.clone(),
                    skip: 0,
                },
            ));
            loose.push(path);
        }
        for path in list_files(&self.dir.join("commits"))? {
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            let Ok(hash) = CommitHash::from_hex(name) else {
                continue;
            };
            records.push((
                PackKind::Commit,
                hash.0,
                crate::pack::RecordPlace::Loose {
                    path: path.clone(),
                    skip: 0,
                },
            ));
            loose.push(path);
        }
        Ok((records, loose))
    }

    /// The pack files of this repository.
    fn pack_files(&self) -> Result<Vec<PathBuf>> {
        let dir = self.dir.join("packs");
        if !dir.is_dir() {
            return Ok(Vec::new());
        }
        Ok(list_files(&dir)?
            .into_iter()
            .filter(|path| path.extension().and_then(|value| value.to_str()) == Some("pack"))
            .collect())
    }

    /// Every record stored inside the packs, keyed by what it is, with where its bytes are,
    /// and the pack files that hold them.
    ///
    /// A pack is a container, and a container of containers ([`PackKind::Pack`]); what a
    /// caller reasons about is the records, so [`crate::pack::records_of`] flattens one and
    /// the whole set is deduplicated across files - the same record can be in two packs
    /// while one of them is being replaced.
    ///
    /// What is held per record is where it is, not what it is: the records are read, one at
    /// a time, by the pass that writes them back ([`Self::publish_pack`]), so a fold or a
    /// collection costs the index of the record set rather than its bytes - which is the
    /// size of a repository, and was held in memory here before.
    fn stored_packs(&self) -> Result<(RecordPlaces, Vec<PathBuf>)> {
        let mut records = RecordPlaces::new();
        let mut packs = Vec::new();
        for path in self.pack_files()? {
            let found = crate::pack::records_of(&path)
                .with_context(|| format!("read the records of pack {}", path.display()))?
                // A pack a repack collected between the listing and this read is one
                // whose records are in the pack that replaced it.
                .unwrap_or_default();
            for (kind, hash, place) in found {
                if hash.is_zero() {
                    continue;
                }
                records.entry((kind, hash)).or_insert(place);
            }
            // A file that is gone holds nothing this pass has to replace, so it is not one
            // of the packs the pack being written stands in for.
            if path.is_file() {
                packs.push(path);
            }
        }
        Ok((records, packs))
    }

    /// Write a set of records as one pack, under the name the record set earns.
    ///
    /// The records are held by name and read as the pack is written
    /// ([`crate::pack::PackWriter`]), so what this costs is the index of the set and one
    /// record at a time: a fold of the packs of a repository, and a collection that rewrites
    /// one, no longer hold the record set in memory to write it back.
    ///
    /// The name is the record set, not the bytes written from it: a pack that was
    /// appended to holds the same records as one that was rewritten, and both have
    /// to be stored under the same name for "this pack is already here" to mean
    /// "these records are".
    ///
    /// The index of the path is dropped: the file it described is replaced, and
    /// the record set can stay the same while the bytes - and with them the
    /// format the index was read from - do not.
    ///
    /// The name is also not assumed to be free: a file of it may hold another record
    /// set, because a version that appended to a pack without renaming it leaves a name
    /// that describes the set it grew from. Publishing is a rename onto the name, so
    /// that file would be replaced - and it may be the only copy of the records it
    /// holds. `replacing` names the packs whose records this pass has already read - the
    /// set being rewritten here, which is what a collection pass keeps of them; any other
    /// file standing on the name is first given the name its own records earn
    /// ([`Self::name_pack`]), and a name that cannot be freed is refused rather than
    /// overwritten ([`Self::free_pack_name`]).
    fn publish_pack(
        &self,
        records: &RecordPlaces,
        legacy: bool,
        replacing: &[PathBuf],
    ) -> Result<PathBuf> {
        let name = crate::pack::record_set_name_of(records.keys().copied());
        let mut order = records.keys().copied().collect::<Vec<_>>();
        order.sort_by_key(|(kind, hash)| (kind.tag(), *hash));
        let dir = self.dir.join("packs");
        let path = dir.join(format!("{}.pack", name.to_hex()));
        fs::create_dir_all(&dir)?;
        self.free_pack_name(&path, name, replacing)?;
        // The record set can only be read from a pack by reading the pack: the
        // files that named those records in the trees are gone (or were never
        // there), so this is a change a listing has to see, recorded before the pack
        // that holds the records is published.
        self.records.writing(|| {
            crate::util::write_atomic_with(&path, &self.tmp, |file| {
                let mut pack = crate::pack::PackWriter::new(file, !legacy, order.len())?;
                for (kind, hash) in &order {
                    let place = records
                        .get(&(*kind, *hash))
                        .expect("the set is read from its own names");
                    pack.copy(*kind, *hash, place)?;
                }
                pack.finish()?;
                Ok(())
            })
        })?;
        crate::pack::invalidate_pack(&path);
        Ok(path)
    }

    /// Make `path` a name the record set `name` describes can be written to.
    ///
    /// What stands on the name is asked once ([`crate::pack::occupant`]): a file of that
    /// name is not always that set, because a pack a version appended to without renaming
    /// keeps the name of the set it grew from - and such a file may be the only copy of the
    /// records it holds. So it is given the name its own records earn
    /// ([`Self::name_pack`]), and this pass only lands on a name that is free, holds exactly
    /// the records being written, or holds a file nothing can be served from.
    ///
    /// Three files are replaced instead of moved: one that holds these very records (the
    /// bytes may differ - that is what a pack that was appended to holds, and what a rewrite
    /// of the same set wants to replace), one that is in `replacing`, whose records the
    /// caller has already read into the set being written, and one whose records earn no
    /// name at all.
    fn free_pack_name(&self, path: &Path, name: Hash32, replacing: &[PathBuf]) -> Result<()> {
        if replacing.iter().any(|old| old == path) {
            // A pack this pass has already read: its records are the ones being written,
            // and the file is replaced by the publication itself.
            return Ok(());
        }
        match crate::pack::occupant(path, name) {
            // The name is free, and the file standing on it is one nothing can be served
            // from - a pack this build cannot read - so the set being written takes it: it
            // is the one copy of these records, and the file has none that work.
            crate::pack::Occupant::Free
            | crate::pack::Occupant::Earns
            | crate::pack::Occupant::Unreadable => Ok(()),
            // Another record set: it keeps what it holds under the name that content
            // earns, and this one takes the name its records earn.
            crate::pack::Occupant::AnotherSet => {
                self.name_pack(path)?;
                if crate::pack::occupant(path, name) == crate::pack::Occupant::AnotherSet {
                    bail!(
                        "the records of this pack cannot be published: {} holds records of another set that cannot be given the name they earn",
                        path.display()
                    );
                }
                Ok(())
            }
            // Nothing is known about a file this read could not judge, so this pass does not
            // write over it: it may hold the only copy of another record set.
            crate::pack::Occupant::Unknown => bail!(
                "the records of this pack cannot be published: the file standing on {} could not be read this time",
                path.display()
            ),
        }
    }

    /// Merge loose records and every existing pack into one pack.
    ///
    /// This is the maintenance form: it is what `arche repack` asks for, and it is
    /// idempotent - a repository that already holds one pack in the format asked for,
    /// with no loose records, is left untouched.
    pub fn repack(&self) -> Result<usize> {
        self.repack_with(Format::Indexed, Packing::OnePack)
    }

    /// Repack using the legacy v1 format, for a server binary that cannot read
    /// the indexed v2 pack.
    pub fn repack_legacy(&self) -> Result<usize> {
        self.repack_with(Format::Legacy, Packing::OnePack)
    }

    /// Publish the records that are loose in this repository, and nothing else.
    ///
    /// This is what a transport does when it has moved records into a repository -
    /// a push a server accepted, a fetch, a clone: what arrived is loose, and a
    /// lookup by name falls back to the packs that hold it ([`Self::record_bytes`]),
    /// so it has to become a pack at some point. What it must not cost is the size of
    /// the record set behind it, which is why the records that arrived are published
    /// as a pack of their own (`Packing::Arrivals`) instead of being merged into the
    /// packs already there.
    ///
    /// Nor may it change what the repository is prepared for: the pack is written in
    /// the format the packs already there are in ([`Format::Unchanged`]), so a
    /// repository prepared with [`Self::repack_legacy`] for a server that cannot read
    /// the indexed pack stays readable for that server. Only the two `repack` forms
    /// convert a record set.
    ///
    /// Returns how many records were published.
    pub fn pack_arrivals(&self) -> Result<usize> {
        self.repack_with(Format::Unchanged, Packing::Arrivals)
    }

    fn repack_with(&self, format: Format, packing: Packing) -> Result<usize> {
        // Repacking moves records between files (a loose object becomes a pack
        // entry and is removed), so a collection pass must not read the tree while
        // it runs.
        let _write = self.write_guard()?;
        let _lock = self.lock_refs()?;
        // However many records this pass moves - loose files, the packs it replaces -
        // it is one change of the record set: what a listing has to see is that the
        // pack set is a different one now, and the guard this pass holds records it
        // for the first file that moves.
        self.repack_records(format, packing)
    }

    /// Whether a pass writing in `format` writes the legacy v1 pack.
    ///
    /// The set is one format - both `arche repack` forms fold every pack and every
    /// loose record into one - so a set that holds both is what a crash between the
    /// two halves of that fold left behind, and it answers the current format, which
    /// is what the collection pass writes when it rewrites a pack. A repository that
    /// has never held a pack has nothing to keep and writes the current format too.
    fn writes_legacy(&self, format: Format, packs: &[PathBuf]) -> Result<bool> {
        match format {
            Format::Indexed => Ok(false),
            Format::Legacy => Ok(true),
            Format::Unchanged => {
                for path in packs {
                    if crate::pack::is_indexed(path)? {
                        return Ok(false);
                    }
                }
                Ok(!packs.is_empty())
            }
        }
    }

    fn repack_records(&self, format: Format, packing: Packing) -> Result<usize> {
        let packs = self.pack_files()?;
        let (loose_records, loose_files) = self.collect_loose_records()?;

        // The path a transfer takes, and the reason it is the fast one: the records
        // that arrived are published as a pack of their own, and the packs this
        // repository already holds are neither read nor rewritten. A pack is
        // published under the name of the record set it holds and is never rewritten
        // in place ([`Self::publish_pack`]), so growing an existing pack by the
        // records that arrived means writing the whole of it again - which makes one
        // push cost the size of the repository rather than the size of the push.
        //
        // A record set spread over several packs is one every reader already handles:
        // a lookup asks each pack in turn ([`crate::pack::find`],
        // [`crate::pack::contains`], [`crate::pack::hashes`]), which is what a
        // listing, a push and a fetch do. What is bounded here is how many files that
        // walk meets, because each one costs an index read: past [`MAX_PACKS`] the
        // packs are folded into one.
        if packing == Packing::Arrivals && packs.len() < MAX_PACKS {
            if loose_records.is_empty() {
                // Nothing arrived. What a transfer still depends on is the pack's
                // name: a pack written by a version that appended to it without
                // renaming carries the name of the record set it started with, and a
                // fetch decides "these records are already here" from that name.
                if packs.len() == 1 {
                    self.name_pack(&packs[0])?;
                }
                return Ok(0);
            }
            // The records that arrived are published as a pack of their own, in the
            // format the packs already here are in: the format is the repository's,
            // not the pass's, so a repository prepared with `arche repack --legacy`
            // for a server that cannot read the indexed pack is not converted by the
            // next push or fetch - a pass the peer is not told about.
            let legacy = self.writes_legacy(format, &packs)?;
            let count = loose_records.len();
            let arrived = loose_records
                .into_iter()
                .map(|(kind, hash, place)| ((kind, hash), place))
                .collect::<RecordPlaces>();
            // Nothing of what is already here is read into this set, so no pack of this
            // repository is one this publication replaces: a file standing on the name
            // the arrived set earns holds another set and is moved aside, not overwritten.
            self.publish_pack(&arrived, legacy, &[])?;
            for path in loose_files {
                self.remove_record_file(&path)?;
            }
            return Ok(count);
        }

        let (mut records, old_packs) = self.stored_packs()?;
        for (kind, hash, place) in loose_records {
            records.entry((kind, hash)).or_insert(place);
        }

        if records.is_empty() {
            return Ok(0);
        }
        let legacy = self.writes_legacy(format, &old_packs)?;
        if loose_files.is_empty() && old_packs.len() <= 1 {
            // Nothing has to move when the one pack already holds the records in
            // the format this call asks for. The test is the format, not "is it
            // indexed": an indexed v2 pack is exactly what a legacy repack is
            // asked to replace, so `repack --legacy` on a repository that is in
            // the state every clone and push leaves behind has to rewrite it
            // instead of reporting that there was nothing to do.
            let Some(existing) = old_packs.first() else {
                return Ok(0);
            };
            if crate::pack::is_indexed(existing)? != legacy {
                return Ok(0);
            }
        }

        let count = records.len();
        let published = self.publish_pack(&records, legacy, &old_packs)?;
        for old in old_packs {
            if old == published {
                continue;
            }
            self.remove_record_file(&old)?;
            // The packs this one replaces are gone; an index cached under one of
            // their paths holds the removed file open and can never be asked for
            // again.
            crate::pack::invalidate_pack(&old);
        }
        for path in loose_files {
            self.remove_record_file(&path)?;
        }
        Ok(count)
    }

    /// Remove the file that named a record, and note the change it makes.
    ///
    /// A listing names records by the files and pack entries that hold them, so a
    /// removal inside a fanout directory - or inside a pack - is invisible to the
    /// directories above it. The record set's own version is what says otherwise
    /// ([`crate::records`]), and it is written by the operation that removes - the guard of
    /// the pass, once for all of its files, before the first one goes.
    fn remove_record_file(&self, path: &Path) -> Result<()> {
        self.records.writing(|| Ok(fs::remove_file(path)?))
    }

    /// Store a pack under the name the record set it holds earns.
    ///
    /// A pack is named after its records, not after the bytes it was written from
    /// ([`crate::pack::record_set_name`]), and a fetch decides whether a listing has
    /// anything to carry from that name. A pack written by a version that appended
    /// to it without renaming therefore keeps a name its content no longer
    /// describes, and the name is repaired here, under the locks a repack already
    /// holds because the file moves.
    ///
    /// The name such a pack has to take may be held by a third pack, and only a file
    /// whose own content earns that name is a copy of this one: two packs holding the
    /// same record set are one set stored twice, and this file is then the copy to drop.
    /// A file that holds other records is no copy of this one, whatever it is called - it
    /// is misnamed the same way this one is, and it has to take the name its records earn
    /// before this one can take this one's ([`Self::name_pack_aside`]). So a name is only
    /// taken when no file holds it, and a pack that cannot be given the name it earns is
    /// refused rather than overwritten: what it holds may be the only copy of those
    /// records, and a transfer that reports success must not have dropped them.
    ///
    /// A pack that another writer moved first is not an error: the name it was
    /// under is what this call has to free, and it already is.
    fn name_pack(&self, path: &Path) -> Result<()> {
        if !path.is_file() {
            return Ok(());
        }
        let mut walked = HashSet::new();
        self.name_pack_aside(path, &mut walked)
    }

    /// Give `path` the name its records earn, and give that name's holder its own first.
    ///
    /// `walked` holds the packs already visited on this chain. Two packs that each hold
    /// the record set the other one's name describes would swap names back and forth, and
    /// neither holds the other's records, so such a chain is refused instead of cut: this
    /// repository keeps every record set it had, under the names it had them.
    fn name_pack_aside(&self, path: &Path, walked: &mut HashSet<PathBuf>) -> Result<()> {
        if !walked.insert(path.to_path_buf()) {
            bail!(
                "packs {} and the names they hold describe each other's records, so none of them can be given the name it earns",
                path.display()
            );
        }
        let name = crate::pack::stored_name(path)?;
        let named = path.with_file_name(format!("{}.pack", name.to_hex()));
        if named == path {
            return Ok(());
        }
        match crate::pack::occupant(&named, name) {
            // Nothing is under the name, so the records go there.
            crate::pack::Occupant::Free => {}
            // The file under the name holds exactly these records: one set stored twice,
            // and this is the copy whose name does not describe its content.
            crate::pack::Occupant::Earns => {
                self.records.writing(|| match fs::remove_file(path) {
                    Ok(()) => Ok(()),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                    Err(error) => Err(error.into()),
                })?;
                crate::pack::invalidate_pack(path);
                return Ok(());
            }
            // The file under the name holds other records, so it is misnamed too: it takes
            // its own name before this one can take this one's.
            crate::pack::Occupant::AnotherSet => self.name_pack_aside(&named, walked)?,
            // A file whose records earn no name cannot be moved out of the way, and it is
            // not this pack's copy either: what it holds is unreachable, and overwriting it
            // is not this pass's to decide. Neither can one this read could not judge be
            // moved: what it holds is unknown. Both are in the way.
            crate::pack::Occupant::Unreadable | crate::pack::Occupant::Unknown => {
                bail!(
                    "pack {} cannot take the name it earns: {} is in the way and its records earn no name",
                    path.display(),
                    named.display()
                );
            }
        }
        // The records are under their own name now, which is a change of the record
        // set a listing reads: a pack the name no longer describes is not one a fetch
        // can use.
        self.records.writing(|| match fs::rename(path, &named) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        })?;
        // The file is under `named` now, and the old path no longer names it. An
        // index cached under that path - a serving read of the pack before it was
        // renamed - holds the file open and is never asked for again, so it goes
        // with the path.
        crate::pack::invalidate_pack(path);
        crate::pack::invalidate_pack(&named);
        Ok(())
    }

    /// Delete every record no reference reaches, and answer what was removed.
    ///
    /// The records a repository holds are those its refs and its three tables
    /// name, and everything those reach: a commit's history, the snapshot it
    /// records, the objects that snapshot names, the objects those point at, and
    /// the symbols all of them spell. What nothing reaches is garbage, wherever it
    /// lives - a loose file or an entry inside a pack.
    ///
    /// Being stored is not the same as being reachable. A push publishes its
    /// records before the ref transaction decides whether the branch may move, so
    /// every refused push - a stale expectation, a non-fast-forward, a record the
    /// server cannot read back - leaves a commit and the snapshot it uploaded that
    /// no ref will ever name. So does a deleted branch or a rebase that dropped a
    /// commit. Those are what this pass collects, which is why the roots are the
    /// refs and not the commits that happen to be stored here.
    ///
    /// A transfer repacks after every push, so those records are in a pack by the
    /// time anyone collects them: the pass therefore rewrites a pack whose records
    /// are not all reachable, and what it drops from it is gone the same way a
    /// loose file is. A pack that holds only reachable records is left alone, and a
    /// rewritten pack keeps the format of the ones it replaces: a repository
    /// prepared with `repack --legacy` stays readable for a server that cannot read
    /// the indexed format, which a collection that wrote the current one would
    /// silently break.
    pub fn gc(&self) -> Result<Collected> {
        // An operation saves its new objects and records before it publishes the
        // entries and refs that point at them, so a pass that collects everything
        // no reference points at must not run between those two steps. The
        // maintenance lock is what covers that window: every producer holds it
        // shared for its whole operation ([`Self::write_guard`]) and this pass
        // holds it exclusively, so no producer can be halfway through when the
        // reachable set is computed and the files are deleted. Both tables are
        // held as well, because reachability is a statement about the tables and
        // they must not change while it is computed, and the refs lock covers the
        // other root: a ref update is the step that makes a whole history
        // reachable, and it is read here as one state. Readers are unaffected;
        // writers queue for one maintenance command. A listing read while this pass
        // runs is computed from the trees and not kept ([`crate::listing`]), because a
        // record set halfway through a collection is one no version describes: what a
        // transfer that lost a name to this pass re-reads is the record set it has
        // produced so far, not the one it started from.
        let _collection = self.collection_guard()?;
        let _index = self.lock_snapshot(SnapshotName::Index)?;
        let _worktree = self.lock_snapshot(SnapshotName::Worktree)?;
        let _refs = self.lock_refs()?;

        // However many files and pack entries this pass removes, it is one change of
        // the record set: a listing computed before it is stale, and one computed
        // after it names what is left. Until it ends, the pass also holds the record
        // set's lease, so the listings computed in between - a transfer that found a
        // name this pass removed re-reads one - are computed from the trees instead of
        // being served again from the set the pass started from.
        self.collect()
    }

    fn collect(&self) -> Result<Collected> {
        let mut reachable = Reachable::default();
        let head = self.head_snapshot()?;
        let index = self.index_snapshot()?;
        let worktree = self.worktree_snapshot()?;
        for snapshot in [&head, index.as_ref(), worktree.as_ref()] {
            for (qname, hash) in snapshot.entries() {
                reachable.symbols.insert(qname.0);
                reachable.objects.insert(*hash);
            }
        }

        // A commit is reached through a ref, and then through its history: a
        // branch is its commit and every parent that commit was built on.
        //
        // One set of commits covers every ref, which is what makes this walk cost
        // the history and not the refs: a commit already accounted for is skipped
        // rather than walked again, so branches that share a history cost one walk
        // over the part they share, and a chain whose `parent` leads back into
        // itself terminates instead of growing the work list for ever. That is the
        // `Repeat::Stop` judgement - a commit reached twice is one this pass already
        // holds, not a broken chain - while the depth bound stays per chain, because
        // it counts what one history may cost, not what a repository holds.
        //
        // A chain that does not end within `MAX_ANCESTRY_DEPTH` is still a refusal:
        // a reachable set that was cut short would collect records a branch still
        // needs, so this is the one pass that cannot answer "it is too deep" by
        // looking away.
        let roots = refs_under(&self.dir, "refs")?
            .into_iter()
            .map(|(_, hash)| hash)
            .filter(|hash| !hash.is_zero())
            .collect::<Vec<_>>();
        let mut seen = HashSet::new();
        for root in roots {
            let mut walk = Ancestry::new(self, root, &mut seen, Repeat::Stop);
            while let Some((hash, commit)) = walk.next_commit()? {
                reachable.commits.insert(hash.0);
                reachable.objects.insert(commit.root);
                for (qname, object) in &commit.objects {
                    reachable.symbols.insert(qname.0);
                    reachable.objects.insert(*object);
                }
            }
        }

        // The objects a commit or a table names are entry points, not the whole
        // set: an object points at its children, whose qnames and text live in
        // the symbol table.
        let mut objects = reachable.objects.iter().copied().collect::<Vec<_>>();
        while let Some(hash) = objects.pop() {
            let Ok(object) = self.read(hash) else {
                continue;
            };
            for reference in object.references() {
                if reachable.objects.insert(reference) {
                    objects.push(reference);
                }
            }
            for symbol in object.symbols()? {
                reachable.symbols.insert(symbol.0);
            }
        }

        // The records this pass collects: what no reference reaches, plus - for
        // symbols only - what those records name.
        let (stored, packs) = self.stored_packs()?;
        let mut garbage: HashSet<(PackKind, Hash32)> = HashSet::new();
        for path in list_files(&self.dir.join("objects"))? {
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            let Ok(hash) = Hash32::from_hex(name) else {
                continue;
            };
            if !reachable.objects.contains(&ObjectHash(hash)) {
                garbage.insert((PackKind::Object, hash));
            }
        }
        for path in list_files(&self.dir.join("commits"))? {
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            let Ok(hash) = Hash32::from_hex(name) else {
                continue;
            };
            if !reachable.commits.contains(&hash) {
                garbage.insert((PackKind::Commit, hash));
            }
        }
        // A record inside a pack is garbage on the same terms as a loose file, and
        // the pack that holds it cannot be asked which of its entries is which
        // without decoding it: the two sets are read here, before anything is
        // removed, so a record that lives in both is counted once.
        for key in stored.keys().copied() {
            if matches!(key.0, PackKind::Object | PackKind::Commit) && !reachable.holds(key) {
                garbage.insert(key);
            }
        }

        // A symbol record is collected with the records that name it. What a
        // symbol is, is its text: a record that is gone cannot be read back, while
        // a symbol nothing names is indistinguishable from one another operation
        // has just interned and is about to name - [`Self::intern`] is also how a
        // caller asks for a name it only wants to compare with, and the producers
        // that store a name intern it before they take the maintenance lock. So a
        // name no record carries is left alone, and the pass only removes the names
        // of the records it is removing.
        let mut named = HashSet::new();
        for (kind, hash) in garbage.iter().copied().collect::<Vec<_>>() {
            match kind {
                PackKind::Object => {
                    let Ok(object) = self.read(ObjectHash(hash)) else {
                        continue;
                    };
                    for symbol in object.symbols()? {
                        named.insert(symbol.0);
                    }
                }
                PackKind::Commit => {
                    let Ok(commit) = self.read_commit(CommitHash(hash)) else {
                        continue;
                    };
                    for (qname, _) in &commit.objects {
                        named.insert(qname.0);
                    }
                }
                PackKind::Symbol | PackKind::Pack => {}
            }
        }
        for hash in named {
            if reachable.symbols.contains(&hash) {
                continue;
            }
            let key = (PackKind::Symbol, hash);
            // A name that was never stored is not a record this pass removed.
            if self.symbols.path(SymbolHash(hash)).is_file() || stored.contains_key(&key) {
                garbage.insert(key);
            }
        }

        for (directory, kind) in [
            ("objects", PackKind::Object),
            ("symbols", PackKind::Symbol),
            ("commits", PackKind::Commit),
        ] {
            for path in list_files(&self.dir.join(directory))? {
                let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                    continue;
                };
                let Ok(hash) = Hash32::from_hex(name) else {
                    continue;
                };
                if garbage.contains(&(kind, hash)) {
                    self.remove_record_file(&path)?;
                }
            }
        }

        // The packs are rewritten as the record set that is left, and the packs
        // they replace are removed with the index read from them. A pack whose
        // records all survive is left where it is.
        let stored_count = stored.len();
        let kept = stored
            .into_iter()
            .filter(|(key, _)| !garbage.contains(key))
            .collect::<RecordPlaces>();
        if kept.len() < stored_count {
            // The format is a property of the packs this pass rewrites, not of the
            // pass: a repository prepared with `repack --legacy` for a server that
            // cannot read the indexed v2 pack would become unreadable for that
            // server if a collection wrote the remaining records in the current
            // format - and the command would still report success. The records are
            // therefore written back in the format the packs being replaced hold,
            // which is the same rule a transfer follows when it publishes what
            // arrived ([`Self::writes_legacy`]).
            let legacy = self.writes_legacy(Format::Unchanged, &packs)?;
            let published = if kept.is_empty() {
                None
            } else {
                // Every pack this pass read is one it replaces, so a file standing on the
                // name of the set that is left is a file whose records are in `kept`; any
                // other file on that name holds records of its own and is moved aside
                // rather than overwritten ([`Self::free_pack_name`]).
                Some(self.publish_pack(&kept, legacy, &packs)?)
            };
            for path in packs {
                if published.as_deref() == Some(path.as_path()) {
                    continue;
                }
                self.remove_record_file(&path)?;
                crate::pack::invalidate_pack(&path);
            }
        }

        // Staging areas left by killed transfers are garbage of the same kind and
        // no other path looks at them; a live transfer keeps its lease, so it is
        // not touched here even though it holds no maintenance lock while it waits
        // on the remote.
        self.sweep_incoming();
        // So are the temporary files a writer was killed while filling - a pack
        // rewrite is the largest file one operation writes. A live writer holds its
        // file, so what is removed here is only what has no writer left.
        crate::util::sweep_temporary(&self.tmp)?;
        Ok(Collected::from_records(&garbage))
    }

    /// The commit a ref names, or `None` when this repository has no such ref.
    ///
    /// One read, and "no such ref" for a file that is not there: a look followed
    /// by a read is two answers about two moments, so a branch another client
    /// deletes between them (Fornax deletes one after every merge) would turn
    /// this into a failed read. Every caller wants the ref's value or the fact
    /// that there is none - a listing of that branch, a ref update that compares
    /// against it, a pull looking for a remote-tracking ref - so the race is the
    /// answer "it is not here", the same judgement
    /// [`crate::protocol::refs_under`] makes for a ref that goes away while a
    /// listing walks the tree.
    pub fn ref_hash(&self, name: &str) -> Result<Option<CommitHash>> {
        // A name that is not a ref path - `origin/main`, the shorthand a caller
        // resolves candidate by candidate - cannot name a ref this repository
        // holds, so it answers "no such ref" instead of failing on a path outside
        // the refs tree.
        if !crate::protocol::valid_ref_name(name) {
            return Ok(None);
        }
        read_ref_file_if_present(&self.dir, name)
    }

    pub fn is_ancestor(&self, ancestor: CommitHash, descendant: CommitHash) -> Result<bool> {
        if ancestor == descendant {
            return Ok(true);
        }
        // The chain is bounded and loop-checked in one place
        // ([`crate::ancestry`]); what is asked here is only whether `ancestor` is on
        // it.
        let mut seen = HashSet::new();
        let mut walk = Ancestry::new(self, descendant, &mut seen, Repeat::Refuse);
        while let Some((hash, _)) = walk.next_commit()? {
            if hash == ancestor {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The nearest commit reachable from both histories.
    ///
    /// The left history is read once, into the set of what it reaches, and the
    /// right one is read until it reaches one of them. Both are chains of records
    /// uploaded by another end, so both are bounded and loop-checked by
    /// [`crate::ancestry`]; the right side stops at a commit it has already read
    /// rather than failing, because a history that loops back into itself cannot
    /// contain a commit the left side does not, and the rebase that calls this holds
    /// the write guard.
    pub fn common_ancestor(
        &self,
        left: CommitHash,
        right: CommitHash,
    ) -> Result<Option<CommitHash>> {
        let mut left_seen = HashSet::new();
        {
            let mut walk = Ancestry::new(self, left, &mut left_seen, Repeat::Stop);
            while walk.next_commit()?.is_some() {}
        }
        let mut right_seen = HashSet::new();
        let mut walk = Ancestry::new(self, right, &mut right_seen, Repeat::Stop);
        while let Some((hash, _)) = walk.next_commit()? {
            if left_seen.contains(&hash) {
                return Ok(Some(hash));
            }
        }
        Ok(None)
    }

    /// Rebase the current branch onto `upstream`.
    ///
    /// This is a snapshot rebase: for every qname, the side that changed since
    /// the common ancestor wins. If both sides changed the same object, the
    /// Root object can still be merged field by field because its fields point
    /// at independent roots; every other conflict is reported, not guessed.
    /// The resulting commit has `upstream` as its parent and the merged
    /// snapshot as its contents.
    pub fn rebase_onto(&self, upstream: CommitHash) -> Result<CommitHash> {
        // A rebase saves the objects of its merged snapshot before the commit that
        // makes them reachable exists, so it is one operation as far as a
        // collection pass is concerned: from the fast paths that adopt the
        // upstream commit to the commit it writes last.
        let _write = self.write_guard()?;
        let local = self.head_commit()?;
        if local == upstream || self.is_ancestor(upstream, local)? {
            return Ok(local);
        }
        if self.is_ancestor(local, upstream)? {
            self.set_ref(&format!("refs/heads/{}", self.current_branch()?), upstream)?;
            self.adopt_commit(upstream)?;
            return Ok(upstream);
        }
        let base = self
            .common_ancestor(local, upstream)?
            .ok_or_else(|| anyhow::anyhow!("local and remote have no common ancestor"))?;
        let base = Snapshot::from_entries(self.read_commit(base)?.objects);
        let local_snapshot = Snapshot::from_entries(self.read_commit(local)?.objects);
        let upstream_snapshot = Snapshot::from_entries(self.read_commit(upstream)?.objects);
        let mut keys = BTreeSet::new();
        for (qname, _) in base
            .entries()
            .iter()
            .chain(local_snapshot.entries())
            .chain(upstream_snapshot.entries())
        {
            keys.insert(*qname);
        }
        let root_name = SymbolHash::of("root");
        let mut merged = Snapshot::default();
        let mut conflicts = Vec::new();
        for qname in keys {
            let b = base.get(qname);
            let l = local_snapshot.get(qname);
            let u = upstream_snapshot.get(qname);
            if l == u {
                if let Some(hash) = l {
                    merged.insert(qname, hash);
                }
            } else if l == b {
                if let Some(hash) = u {
                    merged.insert(qname, hash);
                }
            } else if u == b {
                if let Some(hash) = l {
                    merged.insert(qname, hash);
                }
            } else if qname == root_name
                && let (Some(b), Some(l), Some(u)) = (b, l, u)
                && let Ok(b) = self.read(b)
                && let Ok(l) = self.read(l)
                && let Ok(u) = self.read(u)
                && let Some(root) = merge_root(&b, &l, &u)?
            {
                let hash = self.save_object(&root)?;
                merged.insert(qname, hash);
            } else {
                conflicts.push(self.resolve(qname).unwrap_or_else(|_| qname.to_hex()));
            }
        }
        if !conflicts.is_empty() {
            bail!("rebase conflicts: {}", conflicts.join(", "));
        }
        let root = merged
            .get(root_name)
            .context("merged snapshot has no root object")?;
        let branch = self.current_branch()?;
        let commit = self.commit(
            Some(upstream),
            root,
            format!("Rebase onto origin/{branch}"),
            "arche",
            &merged,
        )?;
        self.adopt_commit(commit)?;
        Ok(commit)
    }

    /// Refuse to point a ref at a commit this repository cannot serve.
    ///
    /// The commit a push names comes from the other end, and a push that stopped
    /// half-way - a killed client, a dropped connection, a bundle whose records
    /// failed to land - leaves the commit record, or the objects its snapshot is
    /// made of, missing. Moving the ref anyway makes the branch unusable: the
    /// commit cannot be read, its objects cannot be shown, and [`Self::gc`] only
    /// collects what no ref names: the ref is what makes this history reachable, so
    /// the missing records would be kept as they are instead of collected.
    ///
    /// The records therefore have to be here, and readable, before the ref that
    /// makes them part of this repository moves; "a file is there" is not enough
    /// for that, which is what [`Self::verify_record`] is for.
    ///
    /// The walk down the history stops at `since`, the value the other end said
    /// the ref had, because that is where this update's history ends: a push
    /// uploads the commits down to that value and no further, so what is left to
    /// check is exactly what it brought. Everything at or below `since` is this
    /// repository's own past and was checked when the ref first reached it; walking
    /// through it would make every ref update read the whole repository history -
    /// under `refs.lock`, on the path every `PUT refs`, `POST push`, stdio
    /// `REFSET`/`BUNDLE`, local push and `pull --rebase` takes - and would turn a
    /// deep history into a reason to refuse a legitimate update.
    ///
    /// A ref with no value has no such `since`, and the rule that says where the
    /// check ends is not "the value it had" but "what this repository does not
    /// already serve": the walk then stops at the commits its branches serve - their tips
    /// and every commit under them ([`Self::served_commits`]). Creating a branch - from
    /// the tip of another one, from a commit several commits behind a tip, or from the
    /// base a fork last saw - therefore checks the commits the branch adds and no more,
    /// instead of reading the whole history down to the root commit on every new branch
    /// and refusing the update as soon as that history is deeper than one walk may read
    /// ([`MAX_ANCESTRY_DEPTH`]); a repository's own past, including the records an older
    /// version wrote and this one never checked, says nothing about what a new branch
    /// brings. A stop is a commit this repository can serve, and only that: a commit a
    /// branch names whose record is missing, cut short, or not the commit its own name
    /// spells is not one of them, so the walk reads it and refuses the update - a branch
    /// built on it would be a history no read can open, which is the case this check
    /// exists for in the first place. The chain of stops ends there as well
    /// ([`Self::served_commits`]): the parent of a commit is a field of its record, and a
    /// record that is not that commit's can name any parent at all - the commits a refused
    /// push published, which no ref names and whose snapshot nothing checked, are named by
    /// exactly such records. A branch built under the gap therefore reads that history again
    /// instead of being recognized, and one deep enough is refused for that depth; what sits
    /// under a damaged record is only in this repository's past while a record says so.
    ///
    /// Every commit in that stretch is checked in full, not just `new`: the
    /// commits after `since` (or after the last commit a ref already serves) are what
    /// this request brought, they are as new to this repository as `new` itself, and a
    /// branch is read through its whole history - [`Self::branch_record_listing`] names
    /// the objects of every commit in it, and a client fails the whole fetch of the
    /// first one that is missing. Reading only the commit record of a parent would let a
    /// push whose bundle was cut short move the ref onto a history no client can fetch -
    /// and a history a ref names is reachable by definition, so [`Self::gc`] would keep
    /// that one rather than collect it.
    ///
    /// What it walks is still a chain of records the other end uploaded, and a
    /// record's name need not match its content, so the walk is bounded: a hash
    /// seen twice means the chain loops - a commit whose `parent` leads back into
    /// itself - and [`MAX_ANCESTRY_DEPTH`] is how many commits one request may
    /// check. Both are errors rather than an early stop: a walk that ends before it
    /// reaches the commit its check was to stop at has not checked the history the ref
    /// would make reachable, and a ref may only move onto what was checked.
    fn check_ref_target(
        &self,
        name: &str,
        new: CommitHash,
        since: Option<CommitHash>,
        served: &mut Option<HashSet<CommitHash>>,
    ) -> Result<()> {
        // The records a history shares between its commits are checked once: a
        // snapshot largely repeats the objects of the commit before it, and one
        // request can bring a long chain of them under `refs.lock`.
        let mut verified = VerifiedRecords::default();
        let commit = self.check_commit_served(name, new, &mut verified)?;
        // `new` is already what this ref points at, so there is nothing this
        // update brought to walk through.
        if since == Some(new) {
            return Ok(());
        }
        // Where what this update brought ends: the value the ref had, or - for a ref
        // with no value - the commits this repository already serves. A `new` that one of
        // them names is a commit whose history is served as it is, so there is nothing
        // below it to check either. The read is kept in `served` across the updates of one
        // request: a transaction that moves many refs reads the served history once, not
        // once per ref - and the walk borrows that set instead of taking a copy of it
        // ([`crate::ancestry::Ancestry::until_any`]), because it is one entry per commit of
        // the repository and a copy per ref would cost the history once per ref under
        // `refs.lock`.
        let mut from_the_ref = HashSet::new();
        let stops: &HashSet<CommitHash> = if let Some(since) = since {
            from_the_ref.insert(since);
            &from_the_ref
        } else {
            match served {
                Some(served) => served,
                None => served.insert(self.served_commits()),
            }
        };
        if stops.contains(&new) {
            return Ok(());
        }
        // The stretch between `new` and where it stops is one chain, walked by
        // [`crate::ancestry`]: a hash seen twice is a loop, and the walk has the
        // bound of one request. Both are translated into the answer a ref update
        // gives - which names the ref and the commit it was asked to point at -
        // rather than left as a generic walk error.
        let mut seen = HashSet::new();
        let start = commit.parent.unwrap_or(CommitHash::ZERO);
        let mut walk = Ancestry::new(self, start, &mut seen, Repeat::Refuse).until_any(stops);
        loop {
            let next = walk.next_read(|hash| self.check_commit_served(name, hash, &mut verified));
            let next = match next {
                Ok(next) => next,
                Err(error) => {
                    return Err(match error.downcast_ref::<ChainError>() {
                        Some(_) => ref_target_refusal(name, new, error),
                        None => error.context(format!(
                            "ref {name} names commit {}, whose history passes through",
                            new.to_hex()
                        )),
                    });
                }
            };
            if next.is_none() {
                break;
            }
        }
        Ok(())
    }

    /// The commits this repository already serves: the tip of each of its branches, and
    /// every commit under one of them.
    ///
    /// A ref is only allowed to move onto records this repository can serve
    /// ([`Self::check_ref_target`]), so a commit a branch names has been checked - with
    /// the commits that update brought - and every commit under it was checked when some
    /// branch first reached it. A walk that reaches one of them has reached this
    /// repository's own past and has nothing left to check, which is what makes creating a
    /// branch a check of the commits the branch adds and not of the history they are built
    /// on: from the tip of another branch, from a commit several commits behind one - the
    /// base a fork last saw, or the tip of a branch another task has moved since - or from
    /// the value a clone was made at.
    ///
    /// Only `refs/heads` is read - the branches this repository serves - and only a commit a
    /// branch can be served out of is part of the set at all: its record is here, it is the
    /// commit its name spells, and it starts like a commit this build can read, so its parent
    /// is there to be read ([`Self::served_step`]). No snapshot, object or symbol is read, and
    /// it is computed once per ref update that has no value to stop at: a transaction that
    /// creates several branches reads it once, not once per branch
    /// ([`Self::update_refs_transaction`]).
    ///
    /// Two things are left out rather than reported. A branch ref this process cannot read
    /// ([`crate::protocol::served_branch_tips`]) makes the walk that uses the set read more of
    /// this repository's history - never less - so a leftover in `refs/heads` does not refuse
    /// every branch creation for good. A commit this repository cannot serve is left out on its
    /// own account: the walk reads it, fails on it, and refuses the update that would build on
    /// it, which is the one answer that keeps a branch off a history no read can open
    /// ([`Self::check_ref_target`]) - and the chain of the set ends there, because nothing here
    /// says what is under it. The parent of a commit is a field of its record
    /// ([`Self::served_step`]), and a record that is not the commit its name spells can name
    /// any parent at all - a commit no ref names, whose snapshot this repository never checked,
    /// is the state a refused push leaves behind. Walking on from such a parent would put those
    /// commits in the set as if they were this repository's past, and the walk that uses the set
    /// skips a stop without reading it, so a branch could be built on history nothing ever
    /// checked. The gap therefore ends the chain: a branch built under it - `arche branch
    /// create` from an old commit, the base a fork last saw, the value a clone was made at -
    /// reads that history again instead of recognizing it, and one deep enough is refused for
    /// that depth ([`MAX_ANCESTRY_DEPTH`]) rather than trusted. That only touches repositories
    /// whose served history holds a damaged record, and only the history under that record: it
    /// is the price of the record being the only thing that names what is under it.
    fn served_commits(&self) -> HashSet<CommitHash> {
        let mut served = HashSet::new();
        for tip in crate::protocol::served_branch_tips(&self.dir) {
            let mut cursor = Some(tip);
            while let Some(hash) = cursor {
                // A hash this walk already answers ends it: the branches share their history,
                // so what is below this one is served once. No separate set of walked names is
                // needed: the walk only goes on past a name it serves, and it answers that name
                // before it goes on, so a chain that loops back meets it here.
                if hash.is_zero() || served.contains(&hash) {
                    break;
                }
                match self.served_step(hash) {
                    ServedStep::NotServed => break,
                    ServedStep::Served(parent) => {
                        served.insert(hash);
                        cursor = parent;
                    }
                }
            }
        }
        served
    }

    /// What one name in a served chain says: whether this repository can serve the commit, and
    /// where its record says the chain goes.
    ///
    /// A commit in the set [`Self::served_commits`] answers is skipped by the walk that uses
    /// it ([`Self::check_ref_target`]) without being read, so "served" has to mean everything
    /// such a skip assumes: a record is here, it is the commit its name spells, and it starts
    /// like a commit this build can read. A record whose bytes are not what its name says - the
    /// half-written or overwritten file a killed writer leaves, which [`Self::served_commit`]
    /// refuses wherever a commit is read - would otherwise turn a hash into a stop, and a branch
    /// could be built on a history no read can open: its commits, its snapshot and its `gc`
    /// roots would be there without any record to answer for them. The judgement of the name is
    /// [`Self::serves_record`], the same one a transfer asks before it decides it already holds
    /// a record, so a name means one thing here and there: a loose file is hashed against its
    /// name, and a packed record is answered out of its pack's index - which is a judgement of
    /// the record and not only of the name, because a pack is published with every record of it
    /// checked against the name its index gives it ([`crate::pack::check_records`]), so what
    /// stands under a name a published pack's index lists is that record's bytes.
    ///
    /// Where the chain goes is that record's parent, which is one of its first fields: this
    /// reads [`Commit::PARENT_PREFIX`] bytes of it - loose or inside a pack - and stops there,
    /// because a commit record repeats its whole snapshot after those bytes and reading all of
    /// the record would make [`Self::served_commits`] cost the snapshot of every commit in the
    /// history.
    ///
    /// The parent is only ever read out of a record this repository serves, and a name it does
    /// not serve ends the chain where it stands ([`Self::served_commits`]): the record under the
    /// name is not that commit's, so the parent it spells is not necessarily under any branch at
    /// all - the commits a refused push published, whose snapshot this repository never checked,
    /// are named by exactly such records. A record that is here and is its own name but names no
    /// parent this build reads (a root commit, or a start this build cannot parse) ends the
    /// chain too, and an error reading it is answered the same way: this set only ever ends a
    /// walk early, and the walk itself reads the record and says what is wrong with it when an
    /// update depends on it.
    fn served_step(&self, hash: CommitHash) -> ServedStep {
        let serves = self
            .serves_record(PackKind::Commit, hash.0)
            .unwrap_or(false);
        if !serves {
            return ServedStep::NotServed;
        }
        let mut prefix = Vec::with_capacity(Commit::PARENT_PREFIX);
        let here = self
            .read_record(&relative_record("commits", hash.0), &mut |piece| {
                let take = (Commit::PARENT_PREFIX - prefix.len()).min(piece.len());
                prefix.extend_from_slice(&piece[..take]);
                Ok(prefix.len() < Commit::PARENT_PREFIX)
            })
            .unwrap_or(false);
        if !here || prefix.len() < Commit::PARENT_PREFIX {
            return ServedStep::NotServed;
        }
        match Commit::parent_of(&prefix) {
            Ok(parent) => ServedStep::Served(parent),
            Err(_) => ServedStep::NotServed,
        }
    }

    /// The commit record `hash` holds, checked against the name it is stored under.
    ///
    /// The name a record is stored under is the hash of its content
    /// ([`check_record_content`]), and every read of a commit goes through that name: a
    /// record that arrived from another end and was cut short, or one a killed writer left
    /// half-written or an older version wrote in place, would otherwise be decoded into a
    /// commit that is not the one the name stands for, and the walk that follows it would
    /// answer for a history no reader can open. So the bytes are read back, checked, and
    /// only then decoded - one read, since what has to be checked is the whole record.
    fn served_commit(&self, hash: Hash32) -> Result<Commit> {
        let bytes = self
            .stored_record(PackKind::Commit, hash)?
            .with_context(|| format!("commit {} is missing", hash.to_hex()))?;
        check_record_content(PackKind::Commit, hash, &bytes)
            .with_context(|| format!("commit {} cannot be served", hash.to_hex()))?;
        Commit::decode(&bytes)
            .with_context(|| format!("commit {} cannot be decoded", hash.to_hex()))
    }

    /// Check that this repository can serve `hash` and the snapshot it records.
    ///
    /// The commit and the objects of its snapshot are what a branch is made of; a
    /// record that cannot be served here makes every read of the branch fail, so
    /// each of them is read back through [`Self::verify_record`] before a ref is
    /// allowed to depend on it - together with every symbol those objects name,
    /// which is the second half of the same question ([`Self::verify_record`]).
    ///
    /// The commit comes first, and it is checked as a record and not only decoded
    /// ([`Self::served_commit`]): a read through a name hands out whatever the bytes under
    /// it hold, so a record that is not the commit its name spells would let the walk go on
    /// to the parent of a commit the ref does not name, and answer "served" for a history
    /// no read agrees with.
    fn check_commit_served(
        &self,
        name: &str,
        hash: CommitHash,
        verified: &mut VerifiedRecords,
    ) -> Result<Commit> {
        let commit = self.served_commit(hash.0).with_context(|| {
            format!(
                "ref {name} names commit {} which is not in this repository",
                hash.to_hex()
            )
        })?;
        self.verify_record(PackKind::Object, commit.root.0, verified)
            .with_context(|| {
                format!(
                    "ref {name} names commit {} whose root object {} cannot be served",
                    hash.to_hex(),
                    commit.root.to_hex()
                )
            })?;
        for (qname, object) in &commit.objects {
            self.verify_record(PackKind::Object, object.0, verified)
                .with_context(|| {
                    format!(
                        "ref {name} names commit {} whose object {} cannot be served",
                        hash.to_hex(),
                        object.to_hex()
                    )
                })?;
            self.verify_record(PackKind::Symbol, qname.0, verified)
                .with_context(|| {
                    format!(
                        "ref {name} names commit {} whose symbol {} cannot be served",
                        hash.to_hex(),
                        qname.to_hex()
                    )
                })?;
        }
        Ok(commit)
    }

    /// Check that this repository can serve the record `hash` of `kind`.
    ///
    /// [`Self::has_record`] only says a file is there, and that is not the same
    /// thing: a record that arrives from another end can exist and be unreadable -
    /// an object payload a client cut short, a symbol file whose two halves
    /// disagree. A ref moved onto such a record leaves a branch that no read can
    /// open and that [`Self::gc`] keeps alive, because everything a commit reaches
    /// is a reachable root. So the record is read back and decoded, a symbol is
    /// also checked against the text its name is the hash of, and an object is
    /// checked for the records it names ([`Object::symbols`]) - a record that
    /// decodes and agrees with its own name says nothing about the names inside it.
    ///
    /// `verified` is what one walk has already read back: a record's name is the
    /// hash of its content, so the same name is the same record and a history that
    /// repeats its objects from one commit to the next costs one check per object.
    fn verify_record(
        &self,
        kind: PackKind,
        hash: Hash32,
        verified: &mut VerifiedRecords,
    ) -> Result<()> {
        let noun = match kind {
            PackKind::Object => "object",
            PackKind::Symbol => "symbol",
            PackKind::Commit => "commit",
            PackKind::Pack => bail!("a pack file is not a record of a snapshot"),
        };
        if !verified.insert(kind, hash) {
            return Ok(());
        }
        if !self.has_record(kind, hash)? {
            bail!("{noun} {} is missing", hash.to_hex());
        }
        match kind {
            PackKind::Object => {
                // Decoding alone would also accept a record whose bytes are not
                // what its name says, and a read through that name would then hand
                // out a different object than the one that was checked. The record
                // is read back through the same check a record arriving from
                // another end passes before it is stored.
                let bytes = self
                    .stored_record(kind, hash)?
                    .with_context(|| format!("object {} is missing", hash.to_hex()))?;
                check_record_content(kind, hash, &bytes)
                    .with_context(|| format!("object {} cannot be served", hash.to_hex()))?;
                let object = Object::load(self, ObjectHash(hash))
                    .with_context(|| format!("object {} cannot be decoded", hash.to_hex()))?;
                // An object record names its qname and its other symbol fields, and
                // a read reaches those names: a symbol that did not arrive with it
                // makes the branch unreadable in exactly the way a missing object
                // does, while this check - name against content - cannot see it.
                // The names are read out of the record itself, so every symbol
                // field the format writes is covered. A zero symbol is a field the
                // object does not have - a story without a protagonist, a field an
                // older version of the format did not carry - and no record is
                // stored under zero, so there is nothing to serve there.
                for symbol in object.symbols()? {
                    if symbol.is_zero() {
                        continue;
                    }
                    self.verify_record(PackKind::Symbol, symbol.0, verified)
                        .with_context(|| {
                            format!("object {} names symbol {}", hash.to_hex(), symbol.to_hex())
                        })?;
                }
            }
            PackKind::Symbol => {
                let text = self
                    .symbols
                    .resolve(SymbolHash(hash))
                    .with_context(|| format!("symbol {} cannot be read", hash.to_hex()))?;
                if SymbolStore::hash(&text) != SymbolHash(hash) {
                    bail!(
                        "symbol {} is not the text its name is the hash of",
                        hash.to_hex()
                    );
                }
            }
            PackKind::Commit => {
                self.served_commit(hash)?;
            }
            PackKind::Pack => {}
        }
        Ok(())
    }

    /// The bytes stored for the record `hash` of `kind`, loose or packed.
    fn stored_record(&self, kind: PackKind, hash: Hash32) -> Result<Option<Vec<u8>>> {
        let directory = match kind {
            PackKind::Object => "objects",
            PackKind::Symbol => "symbols",
            PackKind::Commit => "commits",
            // A pack is stored under the hash of the bytes it was written from, but
            // not in the fanout layout of the record trees and not as a record of a
            // snapshot.
            PackKind::Pack => bail!("a pack file is not a record of a snapshot"),
        };
        self.record_bytes(&relative_record(directory, hash))
    }

    /// Move one ref after checking what the other end said about it.
    ///
    /// The two checks the target has to pass are covered here: the expected value
    /// names the commit the other end saw (or that it expects none), and
    /// [`Self::check_ref_target`] says the new commit is actually here. Neither
    /// depends on the other, so a force push or a new branch - which skip the
    /// fast-forward test - still cannot point a ref at a commit this repository
    /// does not hold.
    pub fn update_ref_checked(
        &self,
        name: &str,
        expected: Option<CommitHash>,
        new: CommitHash,
        force: bool,
    ) -> Result<()> {
        let _lock = self.lock_refs()?;
        let current = self.ref_hash(name)?;
        if current != expected {
            bail!(
                "ref {name} changed: expected {}, found {}",
                expected.map_or_else(|| "none".to_owned(), |hash| hash.to_hex()),
                current.map_or_else(|| "none".to_owned(), |hash| hash.to_hex())
            );
        }
        if !force
            && let Some(old) = current
            && !self.is_ancestor(old, new)?
        {
            bail!("ref {name} update is not a fast-forward");
        }
        self.check_ref_target(name, new, current, &mut None)?;
        write_ref_file(&self.dir, name, new)
    }

    /// Move a set of refs as one step, after checking every one of them.
    ///
    /// Nothing is written unless all the updates pass: the expected value, the
    /// fast-forward test where it applies, and the presence of the commit and its
    /// snapshot records ([`Self::check_ref_target`]).
    pub fn update_refs_transaction(
        &self,
        updates: &[(String, Option<CommitHash>, CommitHash, bool)],
    ) -> Result<()> {
        let _lock = self.lock_refs()?;
        // The commits this repository's refs serve, read once for the whole set of
        // updates: a push that creates many branches would otherwise read the ref tree
        // once per branch, under `refs.lock`.
        let mut served = None;
        for (name, expected, new, force) in updates {
            let current = self.ref_hash(name)?;
            if current != *expected {
                bail!("ref {name} changed");
            }
            if !force
                && let Some(old) = current
                && !self.is_ancestor(old, *new)?
            {
                bail!("ref {name} update is not a fast-forward");
            }
            // The comparison above says what the other end expected; this says
            // that the commit it moves the ref to is actually here, so a push
            // that stopped half-way cannot leave a ref pointing at nothing.
            self.check_ref_target(name, *new, current, &mut served)?;
        }
        let journal = self.dir.join("refs.transaction");
        let mut text = String::new();
        for (name, _, new, _) in updates {
            text.push_str(&format!("{name}\t{}\n", new.to_hex()));
        }
        // The journal is what a crash between the ref writes is recovered from, so
        // it has to be there whole or not at all. `fs::write` truncates first, and a
        // process killed inside that window leaves a file whose first line can stop
        // in the middle of a hash - which [`Self::recover_ref_transaction`] runs on
        // every open, so the cost of a half-written journal used to be a repository
        // that no command could open until someone deleted the file by hand.
        write_atomic(&journal, text.as_bytes(), &self.tmp)?;
        for (name, _, new, _) in updates {
            write_ref_file(&self.dir, name, *new)?;
        }
        // This update holds `refs.lock`, so no other process is inside the same
        // transaction; a missing journal here means something outside Arche removed
        // it, and the refs above are already written either way.
        remove_journal(&journal)
    }

    /// Apply the ref updates a killed process left behind.
    ///
    /// Runs on every [`Repository::open`], so it may never turn a journal into a
    /// reason the repository cannot be opened: the journal is the *recovery* of a
    /// half-applied update, and a line that does not parse leaves the ref it names
    /// at the value it already has - the state a process killed before that line's
    /// ref was written was in anyway. What it may not do is write something that is
    /// not a branch ref, hence the path and name checks.
    pub fn recover_ref_transaction(&self) -> Result<()> {
        let journal = self.dir.join("refs.transaction");
        if !journal.exists() {
            return Ok(());
        }
        // Only one process may replay a journal: another one opening the same
        // repository at the same time would replay the same lines and remove the
        // file from under this one. With the lock taken first, the second process
        // reads it as absent instead of failing on the removal below.
        let _lock = self.lock_refs()?;
        let text = match fs::read_to_string(&journal) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        for line in text.lines() {
            let Some((name, hash)) = line.split_once('\t') else {
                continue;
            };
            let Some(branch) = name.strip_prefix("refs/heads/") else {
                continue;
            };
            let Ok(hash) = CommitHash::from_hex(hash) else {
                // A journal written in place by an older version can stop in the
                // middle of a hash; see `update_refs_transaction`.
                continue;
            };
            if validate_branch_name(branch).is_err() {
                continue;
            }
            write_ref_file(&self.dir, name, hash)?;
        }
        remove_journal(&journal)
    }

    /// Serialise ref updates across handles and processes.
    ///
    /// The lock is an operating-system lock on `refs.lock`, so a guard that a
    /// killed process left behind does not block later updates: the file's
    /// existence no longer means "locked", only the kernel side lock does.
    fn lock_refs(&self) -> Result<FileLock> {
        lock_file(&self.dir.join("refs.lock"))
    }

    pub fn branch_create(&self, name: &str) -> Result<()> {
        validate_branch_name(name)?;
        // The "does this branch exist" test and the write that answers it are one step, the
        // way every other ref edit is ([`Self::update_ref_checked`]): without the lock two
        // creators both pass the test and the second silently replaces the first, and no
        // caller ever sees "branch already exists".
        let _lock = self.lock_refs()?;
        let path = self.dir.join("refs/heads").join(name);
        if path.exists() {
            bail!("branch {name} already exists");
        }
        write_ref_file(
            &self.dir,
            &format!("refs/heads/{name}"),
            self.head_commit()?,
        )?;
        Ok(())
    }

    pub fn branch_delete(&self, name: &str) -> Result<()> {
        validate_branch_name(name)?;
        if self.current_branch()? == name {
            bail!("cannot delete the current branch");
        }
        // Deleted under the same lock that writes a ref, so a delete cannot land between a
        // push's comparison and its write, and a replay of a ref journal
        // ([`Self::recover_ref_transaction`]) either sees the branch or does not.
        let _lock = self.lock_refs()?;
        let path = self.dir.join("refs/heads").join(name);
        if !path.exists() {
            // Deleting an already-removed branch is idempotent: merge cleanup
            // may run after the merge itself removed the source branch.
            return Ok(());
        }
        fs::remove_file(path)?;
        Ok(())
    }

    /// Switch to `branch`, creating it at the current commit when `create` is set.
    ///
    /// Nothing is written until every reason to refuse the checkout is settled:
    /// the target commit is readable and, for a switch, the index and worktree carry
    /// no local changes. A `checkout` that failed used to leave its branch behind -
    /// a branch the user never switched to, which `arche branch create` then calls
    /// "already exists", and, when the remote-tracking commit this repository cannot
    /// read, a `refs/heads/<branch>` that every read of the branch fails on. Since
    /// that ref is the branch's current value, repairing it meant editing `.arche`
    /// by hand.
    pub fn checkout(&self, branch: &str, create: bool) -> Result<()> {
        self.checkout_with(branch, create, false)
    }

    /// Switch branches, optionally discarding local changes.
    ///
    /// `force` is the "throw away what is here" half of `checkout`: without it a switch with
    /// a dirty index or worktree is refused, and the only way to get past that was
    /// `reset --hard` followed by `checkout` - two steps with a window in which the checkout
    /// still failed. `design.md` §13.2 documented `checkout --force` and there was no flag.
    pub fn checkout_with(&self, branch: &str, create: bool, force: bool) -> Result<()> {
        validate_branch_name(branch)?;
        // A branch this checkout creates is created under `refs.lock`, and the lock is held
        // until the branch (and the `HEAD` that names it) is written: the existence test and
        // the write are one step, and a `HEAD` that names a branch nobody has is never
        // published. A switch writes a branch that already exists, and a create of a branch
        // that exists is refused by the test below.
        let create_lock = if create {
            Some(self.lock_refs()?)
        } else {
            None
        };
        let path = self.dir.join("refs/heads").join(branch);
        let target = if create {
            if path.exists() {
                bail!("branch {branch} already exists");
            }
            self.head_commit()?
        } else if path.exists() {
            read_ref_file(&self.dir, &format!("refs/heads/{branch}"))?
        } else {
            // A branch of the remote this repository has not checked out yet: the
            // local branch is created from the remote-tracking ref, which is where a
            // commit this repository cannot read would come from.
            match self.ref_hash(&format!("refs/remotes/origin/{branch}"))? {
                Some(remote) => remote,
                None => bail!("branch {branch} does not exist"),
            }
        };
        let commit = self.commits.read(target)?;
        if create {
            // The branch starts at the commit that is current, so the index and
            // worktree already hold its snapshot - local changes included - and the
            // checkout only moves the name HEAD points at.
            write_ref_file(&self.dir, &format!("refs/heads/{branch}"), target)?;
            write_head_file(&self.dir, &format!("ref: refs/heads/{branch}\n"))?;
            drop(create_lock);
            return Ok(());
        }
        let head = self.head_snapshot()?;
        if !force
            && (self.index_snapshot()?.as_ref() != &head
                || self.worktree_snapshot()?.as_ref() != &head)
        {
            bail!("index or worktree has local changes; commit or reset first");
        }
        write_ref_file(&self.dir, &format!("refs/heads/{branch}"), target)?;
        write_head_file(&self.dir, &format!("ref: refs/heads/{branch}\n"))?;
        drop(create_lock);
        let snapshot = Snapshot::from_entries(commit.objects);
        self.write_snapshot(SnapshotName::Index, &snapshot)?;
        self.write_snapshot(SnapshotName::Worktree, &snapshot)?;
        Ok(())
    }

    pub fn head(&self) -> Result<Commit> {
        self.commits.read(self.head_commit()?)
    }

    /// The history of the current branch, newest first, at most `limit` commits.
    ///
    /// `limit` bounds the walk, not the answer: a caller that wants the tip - or
    /// the first N commits - is asking for a part of the chain that does not
    /// depend on how long the rest of it is, so the bound is handed to the walk
    /// ([`Ancestry::at_most`]) instead of being applied to a history that was read
    /// in full. `None` is the whole history, read as far as
    /// [`MAX_ANCESTRY_DEPTH`] allows.
    ///
    /// A history is a chain of records, and a record's name need not match its
    /// content, so the chain is bounded and loop-checked the way every other walk
    /// is ([`crate::ancestry`]). A chain that is longer than `limit` is not an
    /// error: its remainder is simply not read.
    pub fn log(&self, limit: Option<usize>) -> Result<Vec<(CommitHash, Commit)>> {
        let mut result = Vec::new();
        let mut seen = HashSet::new();
        let mut walk = Ancestry::new(self, self.head_commit()?, &mut seen, Repeat::Refuse);
        if let Some(limit) = limit {
            walk = walk.at_most(limit);
        }
        while let Some((hash, commit)) = walk.next_commit()? {
            result.push((hash, commit));
        }
        Ok(result)
    }

    fn append_to_list(
        &self,
        snapshot: &mut Snapshot,
        owner_qname: &str,
        field: &str,
        item: ObjectHash,
    ) -> Result<()> {
        let owner = self.intern(owner_qname)?;
        let owner_hash = snapshot
            .get(owner)
            .with_context(|| format!("{owner_qname} not found"))?;
        let mut object = self.read(owner_hash)?;
        let existing = object_list_field(&object, field)?;
        let existing = (!existing.is_zero()).then_some(existing);
        let (list_qname, existing_hash) = match existing {
            Some(hash) => {
                let list = self.read(hash)?;
                let qname = match &list {
                    Object::ObjectList(value) => value.qname,
                    other => bail!("{owner_qname}/{field} is {}", other.kind().name()),
                };
                (qname, Some(hash))
            }
            None => (self.intern(&format!("{owner_qname}/{field}"))?, None),
        };
        let mut list = match existing_hash {
            Some(hash) => match self.read(hash)? {
                Object::ObjectList(value) => value,
                other => bail!("{owner_qname}/{field} is {}", other.kind().name()),
            },
            None => ObjectList {
                qname: list_qname,
                name: self.intern(field)?,
                parent: owner,
                items: Vec::new(),
            },
        };
        if !list.items.contains(&item) {
            list.items.push(item);
        }
        let list_hash = self.save_object(&Object::ObjectList(list))?;
        snapshot.insert(list_qname, list_hash);
        set_object_list_field(&mut object, field, list_hash)?;
        let owner_hash = self.save_object(&object)?;
        snapshot.insert(owner, owner_hash);
        Ok(())
    }

    pub fn create_technical_system(&self, name: &str) -> Result<(SymbolHash, ObjectHash)> {
        validate_local_name(name)?;
        let technical_name = self.intern("technical")?;
        let qname_text = format!("technical/{name}");
        let mut snapshot = self.editable_worktree_snapshot()?;
        if snapshot.get(SymbolHash::of(&qname_text)).is_some() {
            bail!("object {qname_text} already exists");
        }
        let qname = self.intern(&qname_text)?;
        let name_hash = self.intern(name)?;
        let system = Object::TechnicalSystem(TechnicalSystem {
            qname,
            name: name_hash,
            parent: technical_name,
            members: ObjectHash::ZERO,
            modules: ObjectHash::ZERO,
            layers: ObjectHash::ZERO,
            constants: ObjectHash::ZERO,
            variables: ObjectHash::ZERO,
            position: ObjectHash::ZERO,
            responsibilities: Vec::new(),
            non_responsibilities: Vec::new(),
            features: Vec::new(),
            non_features: Vec::new(),
            invariants: Vec::new(),
            constraints: Vec::new(),
            design_principles: Vec::new(),
            external_dependencies: Vec::new(),
            usage: TopicList::default(),
            design_points: TopicList::default(),
        });
        let system_hash = self.save_object(&system)?;

        let technical_hash = snapshot
            .get(technical_name)
            .context("technical root not found")?;
        let technical = match self.read(technical_hash)? {
            Object::TechnicalRoot(value) => value,
            other => bail!("technical root is {}", other.kind().name()),
        };
        let systems_hash = technical.system;
        if systems_hash.is_zero() {
            bail!("technical root has no system list");
        }
        let mut system = match self.read(systems_hash)? {
            Object::ObjectList(value) => value,
            other => bail!("technical system is {}", other.kind().name()),
        };
        let systems_qname = system.qname;
        if !system.items.contains(&system_hash) {
            system.items.push(system_hash);
        }
        let systems_object = Object::ObjectList(system);
        let systems_hash = self.save_object(&systems_object)?;

        let technical_object = Object::TechnicalRoot(TechnicalRoot {
            system: systems_hash,
            ..technical
        });
        let technical_hash = self.save_object(&technical_object)?;

        snapshot.insert(qname, system_hash);
        snapshot.insert(systems_qname, systems_hash);
        snapshot.insert(technical_name, technical_hash);
        self.write_snapshot(SnapshotName::Worktree, &snapshot)?;
        Ok((qname, system_hash))
    }

    pub fn create_technical_module(
        &self,
        parent_qname: &str,
        name: &str,
    ) -> Result<(SymbolHash, ObjectHash)> {
        validate_local_name(name)?;
        let parent_symbol = self.intern(parent_qname)?;
        let mut snapshot = self.editable_worktree_snapshot()?;
        let parent_hash = snapshot
            .get(parent_symbol)
            .with_context(|| format!("{parent_qname} not found"))?;
        let parent_object = self.read(parent_hash)?;
        let qname_text = format!("{parent_qname}/{name}");
        if snapshot.get(SymbolHash::of(&qname_text)).is_some() {
            bail!("object {qname_text} already exists");
        }
        let qname = self.intern(&qname_text)?;
        let name_hash = self.intern(name)?;
        let module = Object::TechnicalModule(crate::object::TechnicalModule {
            qname,
            name: name_hash,
            parent: parent_symbol,
            members: ObjectHash::ZERO,
            dependencies: Vec::new(),
            constants: ObjectHash::ZERO,
            variables: ObjectHash::ZERO,
            position: ObjectHash::ZERO,
            responsibilities: Vec::new(),
            non_responsibilities: Vec::new(),
            features: Vec::new(),
            non_features: Vec::new(),
            invariants: Vec::new(),
            constraints: Vec::new(),
            design_principles: Vec::new(),
            usage: TopicList::default(),
            design_points: TopicList::default(),
        });
        let module_hash = self.save_object(&module)?;

        snapshot.insert(qname, module_hash);
        match parent_object {
            Object::TechnicalSystem(mut parent) => {
                let (modules_qname, modules_hash) = if parent.modules.is_zero() {
                    let text = format!("{parent_qname}/modules");
                    let modules_qname = self.intern(&text)?;
                    let list = ObjectList {
                        qname: modules_qname,
                        name: self.intern("modules")?,
                        parent: parent_symbol,
                        items: vec![module_hash],
                    };
                    let object = Object::ObjectList(list);
                    let hash = self.save_object(&object)?;
                    (modules_qname, hash)
                } else {
                    let mut list = match self.read(parent.modules)? {
                        Object::ObjectList(value) => value,
                        other => bail!("module list is {}", other.kind().name()),
                    };
                    let modules_qname = list.qname;
                    if !list.items.contains(&module_hash) {
                        list.items.push(module_hash);
                    }
                    let object = Object::ObjectList(list);
                    let hash = self.save_object(&object)?;
                    (modules_qname, hash)
                };
                parent.modules = modules_hash;
                let updated_parent_hash = self.save_object(&Object::TechnicalSystem(parent))?;
                snapshot.insert(modules_qname, modules_hash);
                snapshot.insert(parent_symbol, updated_parent_hash);
            }
            // A module has no list of child modules (`members` holds code types and
            // functions), so accepting one as the parent put the new module in the worktree
            // snapshot with nothing pointing at it: `structure list` and `structure unassigned`
            // never showed it and the parent module did not change.
            other => bail!("{} cannot contain a module", other.kind().name()),
        }
        self.write_snapshot(SnapshotName::Worktree, &snapshot)?;
        Ok((qname, module_hash))
    }

    fn replace_doc_container(
        &self,
        snapshot: &mut Snapshot,
        owner_qname: &str,
        field: &str,
        value: Object,
    ) -> Result<ObjectHash> {
        let value_hash = self.save_object(&value)?;
        let owner_symbol = self.intern(owner_qname)?;
        let owner_hash = snapshot
            .get(owner_symbol)
            .with_context(|| format!("{owner_qname} not found"))?;
        let mut owner = self.read(owner_hash)?;
        let field = normalize_doc_field(&owner, field);
        let field_qname = self.intern(&format!("{owner_qname}/{field}"))?;
        snapshot.insert(field_qname, value_hash);
        set_doc_field(&mut owner, field, value_hash)?;
        let owner_hash = self.save_object(&owner)?;
        snapshot.insert(owner_symbol, owner_hash);
        Ok(value_hash)
    }

    pub fn document_field_kind(&self, owner_qname: &str, field: &str) -> Result<DocFieldKind> {
        let hash = self.find_by_qname(owner_qname)?;
        let object = self.read(hash)?;
        let field = normalize_doc_field(&object, field);
        doc_field_kind(&object, field)
    }

    pub fn set_document_text(
        &self,
        owner_qname: &str,
        field: &str,
        text: &str,
    ) -> Result<(SymbolHash, ObjectHash)> {
        validate_paragraph(text, "text")?;
        let (mut snapshot, field_qname, _, _) =
            self.ensure_doc_container(owner_qname, field, &[DocFieldKind::Text])?;
        let document = Object::new_document_text(self, owner_qname, Some(field), text.to_owned())?;
        let document_hash =
            self.replace_doc_container(&mut snapshot, owner_qname, field, document)?;
        self.write_snapshot(SnapshotName::Worktree, &snapshot)?;
        Ok((field_qname, document_hash))
    }

    pub fn doc_list_add(&self, owner_qname: &str, field: &str) -> Result<(SymbolHash, ObjectHash)> {
        let owner_hash = self.find_by_qname(owner_qname)?;
        let owner = self.read(owner_hash)?;
        let field = normalize_doc_field(&owner, field);
        if owner.get_property(field).map(|value| value.kind()) == Ok(ValueKind::StringList) {
            return Ok((self.intern(field)?, owner_hash));
        }
        let (snapshot, field_qname, field_hash, _) =
            self.ensure_doc_container(owner_qname, field, &[DocFieldKind::List])?;
        self.write_snapshot(SnapshotName::Worktree, &snapshot)?;
        Ok((field_qname, field_hash))
    }

    pub fn doc_list_item_add(
        &self,
        owner_qname: &str,
        field: &str,
        text: &str,
    ) -> Result<(SymbolHash, ObjectHash)> {
        validate_paragraph(text, "list item")?;
        let owner_hash = self.find_by_qname(owner_qname)?;
        let owner = self.read(owner_hash)?;
        let field = normalize_doc_field(&owner, field).to_owned();
        if owner.get_property(&field).map(|value| value.kind()) == Ok(ValueKind::StringList) {
            let owner_symbol = self.intern(owner_qname)?;
            let mut snapshot = self.editable_worktree_snapshot()?;
            let owner_hash = snapshot
                .get(owner_symbol)
                .with_context(|| format!("{owner_qname} not found"))?;
            let mut owner = self.read(owner_hash)?;
            let mut values = match owner
                .get_property(&field)
                .map_err(|error| anyhow::anyhow!("{owner_qname}.{field}: {error}"))?
            {
                PropertyValue::StringList(values) => values,
                _ => bail!("{field} on {owner_qname} is not a string list"),
            };
            values.push(text.to_owned());
            owner
                .set_property(&field, PropertyValue::StringList(values))
                .map_err(|error| anyhow::anyhow!("{owner_qname}.{field}: {error}"))?;
            let hash = self.save_object(&owner)?;
            snapshot.insert(owner_symbol, hash);
            self.write_snapshot(SnapshotName::Worktree, &snapshot)?;
            return Ok((self.intern(&field)?, hash));
        }
        let field = field.as_str();
        let (mut snapshot, field_qname, field_hash, _) =
            self.ensure_doc_container(owner_qname, field, &[DocFieldKind::List])?;
        let mut list = match self.read(field_hash)? {
            Object::DocumentList(value) => value,
            // RequirementFunction.preconditions used to be a paragraph list.
            // Appending one item upgrades the field to a list.
            Object::DocumentParagraphList(value) => DocumentList {
                qname: value.qname,
                name: value.name,
                parent: value.parent,
                items: value.items,
            },
            other => bail!("{} is {}", self.resolve(field_qname)?, other.kind().name()),
        };
        let item = Object::new_document_text(self, owner_qname, None, text.to_owned())?;
        let item_qname = item.qname();
        let item_hash = self.save_object(&item)?;
        list.items.push(item_hash);
        self.replace_doc_container(
            &mut snapshot,
            owner_qname,
            field,
            Object::DocumentList(list),
        )?;
        snapshot.insert(item_qname, item_hash);
        self.write_snapshot(SnapshotName::Worktree, &snapshot)?;
        Ok((item_qname, item_hash))
    }

    pub fn doc_topic_add(
        &self,
        owner_qname: &str,
        field: &str,
        title: &str,
    ) -> Result<(SymbolHash, ObjectHash)> {
        validate_paragraph(title, "topic title")?;
        let (mut snapshot, field_qname, field_hash, _) =
            self.ensure_doc_container(owner_qname, field, &[DocFieldKind::ParagraphList])?;
        let mut list = match self.read(field_hash)? {
            Object::DocumentParagraphList(value) => value,
            other => bail!("{} is {}", self.resolve(field_qname)?, other.kind().name()),
        };
        let mut topic = Object::new_document_topic(
            self,
            owner_qname,
            None,
            title.to_owned(),
            ObjectHash::ZERO,
        )?;
        let topic_qname = topic.qname();
        let body_qname = self.intern(&format!("{}/body", self.resolve(topic_qname)?))?;
        let body = Object::new_document_paragraph_list(
            body_qname,
            self.intern("body")?,
            topic_qname,
            Vec::new(),
        );
        let body_hash = self.save_object(&body)?;
        if let Object::DocumentTopic(value) = &mut topic {
            value.body = body_hash;
        }
        let topic_hash = self.save_object(&topic)?;
        list.items.push(topic_hash);
        self.replace_doc_container(
            &mut snapshot,
            owner_qname,
            field,
            Object::DocumentParagraphList(list),
        )?;
        snapshot.insert(body_qname, body_hash);
        snapshot.insert(topic_qname, topic_hash);
        self.write_snapshot(SnapshotName::Worktree, &snapshot)?;
        Ok((topic_qname, topic_hash))
    }

    pub fn doc_mermaid_set(
        &self,
        owner_qname: &str,
        field: &str,
        source: &str,
    ) -> Result<(SymbolHash, ObjectHash)> {
        let (mut snapshot, field_qname, _, _) =
            self.ensure_doc_container(owner_qname, field, &[DocFieldKind::Mermaid])?;
        let document = Object::DocumentMermaid(DocumentMermaid {
            qname: field_qname,
            name: self.intern(field)?,
            parent: self.intern(owner_qname)?,
            source: source.to_owned(),
        });
        let hash = self.replace_doc_container(&mut snapshot, owner_qname, field, document)?;
        self.write_snapshot(SnapshotName::Worktree, &snapshot)?;
        Ok((field_qname, hash))
    }

    pub fn doc_code_add(
        &self,
        owner_qname: &str,
        field: &str,
        language: &str,
        source: &str,
    ) -> Result<(SymbolHash, ObjectHash)> {
        let (mut snapshot, field_qname, field_hash, _) =
            self.ensure_doc_container(owner_qname, field, &[DocFieldKind::ParagraphList])?;
        let mut list = match self.read(field_hash)? {
            Object::DocumentParagraphList(value) => value,
            other => bail!("{} is {}", self.resolve(field_qname)?, other.kind().name()),
        };
        let code = Object::new_document_code(
            self,
            owner_qname,
            None,
            language.to_owned(),
            source.to_owned(),
        )?;
        let code_qname = code.qname();
        let code_hash = self.save_object(&code)?;
        list.items.push(code_hash);
        self.replace_doc_container(
            &mut snapshot,
            owner_qname,
            field,
            Object::DocumentParagraphList(list),
        )?;
        snapshot.insert(code_qname, code_hash);
        self.write_snapshot(SnapshotName::Worktree, &snapshot)?;
        Ok((code_qname, code_hash))
    }

    pub fn doc_html_add(
        &self,
        owner_qname: &str,
        field: &str,
        source: &str,
    ) -> Result<(SymbolHash, ObjectHash)> {
        let (mut snapshot, field_qname, field_hash, _) =
            self.ensure_doc_container(owner_qname, field, &[DocFieldKind::ParagraphList])?;
        let mut list = match self.read(field_hash)? {
            Object::DocumentParagraphList(value) => value,
            other => bail!("{} is {}", self.resolve(field_qname)?, other.kind().name()),
        };
        let html = Object::new_document_html(self, owner_qname, None, source.to_owned())?;
        let html_qname = html.qname();
        let html_hash = self.save_object(&html)?;
        list.items.push(html_hash);
        self.replace_doc_container(
            &mut snapshot,
            owner_qname,
            field,
            Object::DocumentParagraphList(list),
        )?;
        snapshot.insert(html_qname, html_hash);
        self.write_snapshot(SnapshotName::Worktree, &snapshot)?;
        Ok((html_qname, html_hash))
    }

    pub fn doc_image_add(
        &self,
        owner_qname: &str,
        field: &str,
        media_type: &str,
        data: Vec<u8>,
    ) -> Result<(SymbolHash, ObjectHash)> {
        if data.is_empty() {
            bail!("image data is empty");
        }
        if media_type != "image/png" {
            bail!("only image/png is supported");
        }
        let (mut snapshot, field_qname, field_hash, _) =
            self.ensure_doc_container(owner_qname, field, &[DocFieldKind::ParagraphList])?;
        let mut list = match self.read(field_hash)? {
            Object::DocumentParagraphList(value) => value,
            other => bail!("{} is {}", self.resolve(field_qname)?, other.kind().name()),
        };
        let image =
            Object::new_document_image(self, owner_qname, None, media_type.to_owned(), data)?;
        let image_qname = image.qname();
        let image_hash = self.save_object(&image)?;
        list.items.push(image_hash);
        self.replace_doc_container(
            &mut snapshot,
            owner_qname,
            field,
            Object::DocumentParagraphList(list),
        )?;
        snapshot.insert(image_qname, image_hash);
        self.write_snapshot(SnapshotName::Worktree, &snapshot)?;
        Ok((image_qname, image_hash))
    }

    /// Append one topic with an embedded PNG to an inline topic-list field.
    pub fn doc_topic_image_add(
        &self,
        owner_qname: &str,
        field: &str,
        title: &str,
        media_type: &str,
        data: Vec<u8>,
    ) -> Result<(String, String)> {
        if data.is_empty() {
            bail!("image data is empty");
        }
        if media_type != "image/png" {
            bail!("only image/png is supported");
        }
        validate_paragraph(title, "topic title")?;
        let owner_symbol = self.intern(owner_qname)?;
        let mut snapshot = self.editable_worktree_snapshot()?;
        let owner_hash = snapshot
            .get(owner_symbol)
            .with_context(|| format!("{owner_qname} not found"))?;
        let mut owner = self.read(owner_hash)?;
        let field = normalize_doc_field(&owner, field);
        if doc_field_kind(&owner, field)? != DocFieldKind::TopicList {
            bail!("{field} on {owner_qname} is not a topic list");
        }
        let image =
            Object::new_document_image(self, owner_qname, None, media_type.to_owned(), data)?;
        let image_name = image.qname();
        let image_qname = self.resolve(image_name)?;
        let image_hash = self.save_object(&image)?;
        let mut topics = match owner
            .get_property(field)
            .map_err(|error| anyhow::anyhow!("{owner_qname}.{field}: {error}"))?
        {
            PropertyValue::TopicList(value) => value.into_items(),
            _ => bail!("{field} on {owner_qname} is not a topic list"),
        };
        topics.push(Topic::with_image(
            title.to_owned(),
            ParagraphList::default(),
            image_hash,
        ));
        owner
            .set_property(field, PropertyValue::TopicList(TopicList::new(topics)))
            .map_err(|error| anyhow::anyhow!("{owner_qname}.{field}: {error}"))?;
        let owner_hash = self.save_object(&owner)?;
        snapshot.insert(owner_symbol, owner_hash);
        snapshot.insert(image_name, image_hash);
        self.write_snapshot(SnapshotName::Worktree, &snapshot)?;
        Ok((format!("{owner_qname}/{field}"), image_qname))
    }

    fn ensure_doc_container(
        &self,
        owner_qname: &str,
        field: &str,
        allowed: &[DocFieldKind],
    ) -> Result<(RepositoryEdit, SymbolHash, ObjectHash, DocFieldKind)> {
        let owner_symbol = self.intern(owner_qname)?;
        let mut snapshot = self.editable_worktree_snapshot()?;
        let owner_hash = snapshot
            .get(owner_symbol)
            .with_context(|| format!("{owner_qname} not found"))?;
        let mut owner = self.read(owner_hash)?;
        let field = normalize_doc_field(&owner, field);
        let kind = doc_field_kind(&owner, field)?;
        if !allowed.contains(&kind) {
            bail!("{field} on {owner_qname} is a {kind:?} field");
        }
        let field_qname_text = format!("{owner_qname}/{field}");
        let field_qname = self.intern(&field_qname_text)?;
        let existing = doc_fields(&owner)
            .into_iter()
            .find(|(name, _)| *name == field)
            .and_then(|(_, value)| match value {
                DocFieldValue::Ref(hash) if !hash.is_zero() => Some(hash),
                _ => None,
            });
        let field_hash = match existing {
            Some(hash) => hash,
            None => {
                let object = match kind {
                    DocFieldKind::Text => {
                        Object::new_document_text(self, owner_qname, Some(field), String::new())?
                    }
                    DocFieldKind::List => Object::DocumentList(DocumentList {
                        qname: field_qname,
                        name: self.intern(field)?,
                        parent: self.intern(owner_qname)?,
                        items: Vec::new(),
                    }),
                    DocFieldKind::ParagraphList => {
                        Object::DocumentParagraphList(DocumentParagraphList {
                            qname: field_qname,
                            name: self.intern(field)?,
                            parent: self.intern(owner_qname)?,
                            items: Vec::new(),
                        })
                    }
                    DocFieldKind::TopicList => {
                        bail!(
                            "{field} on {owner_qname} is an inline topic list and has no document container"
                        )
                    }
                    DocFieldKind::Mermaid => Object::DocumentMermaid(DocumentMermaid {
                        qname: field_qname,
                        name: self.intern(field)?,
                        parent: self.intern(owner_qname)?,
                        source: String::new(),
                    }),
                };
                let hash = self.save_object(&object)?;
                snapshot.insert(field_qname, hash);
                hash
            }
        };
        set_doc_field(&mut owner, field, field_hash)?;
        let owner_hash = self.save_object(&owner)?;
        snapshot.insert(owner_symbol, owner_hash);
        Ok((snapshot, field_qname, field_hash, kind))
    }

    pub fn comment_add(&self, target_qname: &str, text: &str) -> Result<Comment> {
        let branch = self.current_branch()?;
        let target = self.intern(target_qname)?;
        let snapshot = self.worktree_snapshot()?;
        snapshot
            .get(target)
            .with_context(|| format!("{target_qname} not found"))?;
        self.comments.add(&branch, target_qname, text, "arche")
    }

    pub fn comment_list(
        &self,
        target: Option<&str>,
        filter: CommentFilter,
    ) -> Result<Vec<Comment>> {
        let branch = self.current_branch()?;
        self.comments.list(&branch, target, filter)
    }

    pub fn comment_list_on(
        &self,
        branch: &str,
        target: Option<&str>,
        filter: CommentFilter,
    ) -> Result<Vec<Comment>> {
        self.comments.list(branch, target, filter)
    }

    /// List comments for the current branch on `target` and every qname below
    /// it, including field and anchored-position comments.
    pub fn comment_list_subtree(
        &self,
        target: &str,
        filter: CommentFilter,
    ) -> Result<Vec<Comment>> {
        let branch = self.current_branch()?;
        self.comments.list_subtree(&branch, target, filter)
    }

    /// Clear comments for one target on the current branch, or every comment on
    /// the branch when `target` is `None`.
    ///
    /// `by` is recorded with the new state ([`Comment::updated_by`]) and travels with
    /// it, so a tombstone another workspace receives can be attributed; the cleared
    /// comment is restored by [`Self::comment_restore`], which the merge treats as
    /// the newer state.
    pub fn comment_clear(&self, target: Option<&str>, by: &str) -> Result<usize> {
        let branch = self.current_branch()?;
        self.comments.clear(&branch, target, by)
    }

    /// Bring a cleared comment back on the current branch, recording `by` as the writer of
    /// the new state.
    ///
    /// Like [`Self::comment_clear`], this judges the comment by the branch it is recorded
    /// under: an id from another branch's table is refused instead of being changed.
    pub fn comment_restore(&self, id: u64, by: &str) -> Result<Comment> {
        let branch = self.current_branch()?;
        self.comments.restore(&branch, id, by)
    }

    /// Resolve a comment of the current branch.
    ///
    /// Like [`Self::comment_clear`], this judges the comment by the branch it is recorded
    /// under: an id from another branch's table is refused instead of being changed, so a
    /// workspace cannot write a conclusion and an `updated_by` into a review it cannot list.
    pub fn comment_resolve(&self, id: u64, conclusion: &str, agent: &str) -> Result<Comment> {
        let branch = self.current_branch()?;
        self.comments.resolve(&branch, id, conclusion, agent)
    }

    /// Export every branch's comments for push.
    pub fn export_comments(&self) -> Result<Vec<u8>> {
        self.comments.export()
    }

    /// Import a remote comment snapshot. Returns the merged store.
    ///
    /// `remote_authoritative` is true when the snapshot's ids are the ones to keep
    /// (a fetch, and the server's answer to a push) and false when the incoming
    /// comments have to be renumbered around ids already assigned here.
    ///
    /// A comment both sides already have is merged by the state written last
    /// (`CommentStore::merge`): neither side is the newest everywhere, so a
    /// snapshot is never installed as a whole. A push writes its answer back with
    /// this call rather than replacing the table - a comment added, or a
    /// `resolve`/`clear` written, while the request was in flight is not in that
    /// answer and a whole-table replacement would drop it from both sides - and a
    /// fetch merges the same way, so a `fetch` cannot revert a local resolution that
    /// has not been pushed yet, and a resolution another workspace wrote does come
    /// in here.
    pub fn import_comments(&self, bytes: &[u8], remote_authoritative: bool) -> Result<Vec<u8>> {
        self.comments.merge(bytes, remote_authoritative)
    }

    pub fn concept_mkdir(&self, qname_text: &str) -> Result<(SymbolHash, ObjectHash)> {
        validate_concept_path(qname_text, true)?;
        let qname = self.intern(qname_text)?;
        let mut snapshot = self.editable_worktree_snapshot()?;
        if snapshot.get(qname).is_some() {
            bail!("object {qname_text} already exists");
        }
        let (parent_text, local) = qname_text
            .rsplit_once('/')
            .with_context(|| format!("concept directory {qname_text} needs a parent"))?;
        let parent = self.intern(parent_text)?;
        let parent_hash = snapshot
            .get(parent)
            .with_context(|| format!("{parent_text} not found"))?;
        let directory = match self.read(parent_hash)? {
            Object::ConceptDirectory(value) => value,
            other => bail!("{parent_text} is {}", other.kind().name()),
        };
        let directories_hash = directory.directories;
        if directories_hash.is_zero() {
            bail!("concept directory has no directory list");
        }
        let mut directories = match self.read(directories_hash)? {
            Object::ObjectList(value) => value,
            other => bail!("concept directory list is {}", other.kind().name()),
        };
        let directories_qname = directories.qname;
        let (new_directories_qname, new_directories_hash) =
            self.create_list(&format!("{qname_text}/directories"), qname)?;
        let (new_concepts_qname, new_concepts_hash) =
            self.create_list(&format!("{qname_text}/concepts"), qname)?;
        let object = Object::ConceptDirectory(ConceptDirectory {
            qname,
            name: self.intern(local)?,
            parent,
            directories: new_directories_hash,
            concepts: new_concepts_hash,
        });
        let hash = self.save_object(&object)?;
        directories.items.push(hash);
        let directories_object = Object::ObjectList(directories);
        let directories_hash = self.save_object(&directories_object)?;
        snapshot.insert(qname, hash);
        snapshot.insert(new_directories_qname, new_directories_hash);
        snapshot.insert(new_concepts_qname, new_concepts_hash);
        snapshot.insert(directories_qname, directories_hash);
        let mut parent_object = self.read(parent_hash)?;
        if let Object::ConceptDirectory(value) = &mut parent_object {
            value.directories = directories_hash;
            let parent_hash = self.save_object(&parent_object)?;
            snapshot.insert(parent, parent_hash);
        }
        self.write_snapshot(SnapshotName::Worktree, &snapshot)?;
        Ok((qname, hash))
    }

    pub fn concept_create(
        &self,
        qname_text: &str,
        name: &str,
        explanation: &str,
    ) -> Result<(SymbolHash, ObjectHash)> {
        validate_concept_path(qname_text, false)?;
        let qname = self.intern(qname_text)?;
        let mut snapshot = self.editable_worktree_snapshot()?;
        if snapshot.get(qname).is_some() {
            bail!("object {qname_text} already exists");
        }
        let (parent_text, local) = qname_text
            .rsplit_once('/')
            .with_context(|| format!("concept {qname_text} needs a parent"))?;
        let parent = self.intern(parent_text)?;
        let parent_hash = snapshot
            .get(parent)
            .with_context(|| format!("{parent_text} not found"))?;
        let directory = match self.read(parent_hash)? {
            Object::ConceptDirectory(value) => value,
            other => bail!("{parent_text} is {}", other.kind().name()),
        };
        let concepts_hash = directory.concepts;
        if concepts_hash.is_zero() {
            bail!("concept directory has no concept list");
        }
        let mut concepts = match self.read(concepts_hash)? {
            Object::ObjectList(value) => value,
            other => bail!("concept list is {}", other.kind().name()),
        };
        let concepts_qname = concepts.qname;
        let concept = Object::Concept(Concept {
            qname,
            name: self.intern(local)?,
            parent,
            display_name: name.to_owned(),
            explanation: ParagraphList::new(if explanation.trim().is_empty() {
                Vec::new()
            } else {
                vec![explanation.to_owned()]
            }),
        });
        let concept_hash = self.save_object(&concept)?;
        concepts.items.push(concept_hash);
        let concepts_object = Object::ObjectList(concepts);
        let concepts_hash = self.save_object(&concepts_object)?;
        snapshot.insert(qname, concept_hash);
        snapshot.insert(concepts_qname, concepts_hash);
        let mut parent_object = self.read(parent_hash)?;
        if let Object::ConceptDirectory(value) = &mut parent_object {
            value.concepts = concepts_hash;
            let parent_hash = self.save_object(&parent_object)?;
            snapshot.insert(parent, parent_hash);
        }
        self.write_snapshot(SnapshotName::Worktree, &snapshot)?;
        Ok((qname, concept_hash))
    }

    pub fn concept_list(&self) -> Result<Vec<(SymbolHash, Concept)>> {
        let snapshot = self.worktree_snapshot()?;
        let mut concept = Vec::new();
        for (qname, hash) in snapshot.entries() {
            if let Object::Concept(value) = self.read(*hash)? {
                concept.push((*qname, value));
            }
        }
        concept.sort_by_key(|(_, value)| value.name);
        Ok(concept)
    }

    pub fn create_technical_layer(
        &self,
        parent_qname: &str,
        name: &str,
    ) -> Result<(SymbolHash, ObjectHash)> {
        validate_local_name(name)?;
        let parent = self.intern(parent_qname)?;
        let mut snapshot = self.editable_worktree_snapshot()?;
        let parent_hash = snapshot
            .get(parent)
            .with_context(|| format!("{parent_qname} not found"))?;
        // Only a system has a `layers` list. A module is not a container for layers: the
        // record has no field to hold one, so accepting it here wrote the layer into
        // `objects/` and then failed on `append_to_list` - with an error about a missing list
        // field and an unreferenced object left behind.
        if !matches!(self.read(parent_hash)?, Object::TechnicalSystem(_)) {
            bail!("{parent_qname} cannot contain a layer; only a technical system can");
        }
        let qname_text = format!("{parent_qname}/{name}");
        if snapshot.get(SymbolHash::of(&qname_text)).is_some() {
            bail!("object {qname_text} already exists");
        }
        let qname = self.intern(&qname_text)?;
        let object = Object::TechnicalLayer(TechnicalLayer {
            qname,
            name: self.intern(name)?,
            parent,
            members: ObjectHash::ZERO,
            dependencies: Vec::new(),
            position: ObjectHash::ZERO,
        });
        let hash = self.save_object(&object)?;
        self.append_to_list(&mut snapshot, parent_qname, "layers", hash)?;
        snapshot.insert(qname, hash);
        self.write_snapshot(SnapshotName::Worktree, &snapshot)?;
        Ok((qname, hash))
    }

    pub fn create_technical_namespace(
        &self,
        parent_qname: &str,
        name: &str,
    ) -> Result<(SymbolHash, ObjectHash)> {
        validate_local_name(name)?;
        let parent = self.intern(parent_qname)?;
        let mut snapshot = self.editable_worktree_snapshot()?;
        let parent_hash = snapshot
            .get(parent)
            .with_context(|| format!("{parent_qname} not found"))?;
        let (qname_text, field) = match self.read(parent_hash)? {
            Object::TechnicalRoot(_) => (format!("technical/namespace/{name}"), "namespace"),
            Object::TechnicalNamespace(_) => (format!("{parent_qname}/{name}"), "children"),
            other => bail!("{} cannot contain a namespace", other.kind().name()),
        };
        if snapshot.get(SymbolHash::of(&qname_text)).is_some() {
            bail!("object {qname_text} already exists");
        }
        let qname = self.intern(&qname_text)?;
        let object = Object::TechnicalNamespace(TechnicalNamespace {
            qname,
            name: self.intern(name)?,
            parent,
            children: ObjectHash::ZERO,
            entities: ObjectHash::ZERO,
            constants: ObjectHash::ZERO,
            variables: ObjectHash::ZERO,
            position: ObjectHash::ZERO,
        });
        let hash = self.save_object(&object)?;
        self.append_to_list(&mut snapshot, parent_qname, field, hash)?;
        snapshot.insert(qname, hash);
        self.write_snapshot(SnapshotName::Worktree, &snapshot)?;
        Ok((qname, hash))
    }

    pub fn create_technical_class(
        &self,
        parent_qname: Option<&str>,
        namespace_qname: Option<&str>,
        name: &str,
    ) -> Result<(SymbolHash, ObjectHash)> {
        validate_local_name(name)?;
        let CodeTypeOwner {
            owner_qname,
            field,
            parent,
            namespace,
            qname_text,
        } = self.code_type_owner(parent_qname, namespace_qname, name, "types")?;
        let mut snapshot = self.editable_worktree_snapshot()?;
        if snapshot.get(SymbolHash::of(&qname_text)).is_some() {
            bail!("object {qname_text} already exists");
        }
        let qname = self.intern(&qname_text)?;
        let object = Object::TechnicalClass(TechnicalClass {
            qname,
            name: self.intern(name)?,
            parent,
            namespace,
            file: SymbolHash::ZERO,
            module: SymbolHash::ZERO,
            source: SourceSpan::default(),
            superclass: SymbolHash::ZERO,
            interfaces: Vec::new(),
            mixins: Vec::new(),
            explicit_dependencies: Vec::new(),
            implicit_dependencies: Vec::new(),
            method: ObjectHash::ZERO,
            types: ObjectHash::ZERO,
            parts: ObjectHash::ZERO,
            constants: ObjectHash::ZERO,
            members: ObjectHash::ZERO,
            properties: ObjectHash::ZERO,
            position: ObjectHash::ZERO,
            responsibilities: Vec::new(),
            non_responsibilities: Vec::new(),
            features: Vec::new(),
            non_features: Vec::new(),
            invariants: Vec::new(),
            constraints: Vec::new(),
            design_principles: Vec::new(),
            usage: TopicList::default(),
            design_points: TopicList::default(),
        });
        let hash = self.save_object(&object)?;
        self.append_to_list(&mut snapshot, &owner_qname, field, hash)?;
        snapshot.insert(qname, hash);
        self.write_snapshot(SnapshotName::Worktree, &snapshot)?;
        Ok((qname, hash))
    }

    fn code_type_owner(
        &self,
        parent_qname: Option<&str>,
        namespace_qname: Option<&str>,
        name: &str,
        inner_field: &'static str,
    ) -> Result<CodeTypeOwner> {
        if let Some(parent) = parent_qname {
            let parent_symbol = self.intern(parent)?;
            self.require_container(parent, parent_symbol, inner_field, "code type")?;
            Ok(CodeTypeOwner {
                owner_qname: parent.to_owned(),
                field: inner_field,
                parent: parent_symbol,
                namespace: SymbolHash::ZERO,
                qname_text: format!("{parent}/{name}"),
            })
        } else if let Some(namespace) = namespace_qname {
            let namespace_symbol = self.intern(namespace)?;
            self.require_kind(
                namespace,
                namespace_symbol,
                |object| matches!(object, Object::TechnicalNamespace(_)),
                "a technical namespace",
            )?;
            Ok(CodeTypeOwner {
                owner_qname: namespace.to_owned(),
                field: "entities",
                parent: SymbolHash::ZERO,
                namespace: namespace_symbol,
                qname_text: format!("{namespace}/{name}"),
            })
        } else {
            bail!("code type requires --parent or --namespace")
        }
    }

    /// Refuse a container that has no `field` list, before the child object is written.
    ///
    /// `append_to_list` runs *after* `save_object`, and a failed edit is not published: the
    /// child record stayed in `objects/` with nothing referencing it (only `arche gc` reclaims
    /// it), while the command answered with a message about a missing list field instead of
    /// naming the parent the caller chose. `arche check technical` does not exist (design §16),
    /// so a parent/child kind mismatch can only be refused here.
    fn require_container(
        &self,
        container_qname: &str,
        container: SymbolHash,
        field: &str,
        child: &str,
    ) -> Result<()> {
        let object = self.stored_object(container_qname, container)?;
        if object_list_field(&object, field).is_err() {
            bail!(
                "{container_qname} is a {} and cannot contain a {child}",
                object.kind().name()
            );
        }
        Ok(())
    }

    /// Refuse a container of the wrong kind, before the child object is written. The same
    /// reason as [`Self::require_container`], for the lists whose shape is not enough to
    /// describe the rule.
    fn require_kind(
        &self,
        container_qname: &str,
        container: SymbolHash,
        expected: impl Fn(&Object) -> bool,
        expected_text: &str,
    ) -> Result<()> {
        let object = self.stored_object(container_qname, container)?;
        if !expected(&object) {
            bail!(
                "{container_qname} is a {} and not {expected_text}",
                object.kind().name()
            );
        }
        Ok(())
    }

    /// The object `container` currently names in the worktree snapshot.
    fn stored_object(&self, container_qname: &str, container: SymbolHash) -> Result<Object> {
        let snapshot = self.worktree_snapshot()?;
        let hash = snapshot
            .get(container)
            .with_context(|| format!("{container_qname} not found"))?;
        self.read(hash)
    }

    pub fn create_technical_struct(
        &self,
        parent_qname: Option<&str>,
        namespace_qname: Option<&str>,
        name: &str,
    ) -> Result<(SymbolHash, ObjectHash)> {
        validate_local_name(name)?;
        let CodeTypeOwner {
            owner_qname,
            field,
            parent,
            namespace,
            qname_text,
        } = self.code_type_owner(parent_qname, namespace_qname, name, "types")?;
        let mut snapshot = self.editable_worktree_snapshot()?;
        if snapshot.get(SymbolHash::of(&qname_text)).is_some() {
            bail!("object {qname_text} already exists");
        }
        let qname = self.intern(&qname_text)?;
        let object = Object::TechnicalStruct(TechnicalStruct {
            qname,
            name: self.intern(name)?,
            parent,
            namespace,
            file: SymbolHash::ZERO,
            module: SymbolHash::ZERO,
            source: SourceSpan::default(),
            dependencies: Vec::new(),
            method: ObjectHash::ZERO,
            types: ObjectHash::ZERO,
            constants: ObjectHash::ZERO,
            members: ObjectHash::ZERO,
            position: ObjectHash::ZERO,
            invariants: Vec::new(),
        });
        let hash = self.save_object(&object)?;
        self.append_to_list(&mut snapshot, &owner_qname, field, hash)?;
        snapshot.insert(qname, hash);
        self.write_snapshot(SnapshotName::Worktree, &snapshot)?;
        Ok((qname, hash))
    }

    pub fn create_technical_enum(
        &self,
        parent_qname: Option<&str>,
        namespace_qname: Option<&str>,
        name: &str,
    ) -> Result<(SymbolHash, ObjectHash)> {
        validate_local_name(name)?;
        let CodeTypeOwner {
            owner_qname,
            field,
            parent,
            namespace,
            qname_text,
        } = self.code_type_owner(parent_qname, namespace_qname, name, "types")?;
        let mut snapshot = self.editable_worktree_snapshot()?;
        if snapshot.get(SymbolHash::of(&qname_text)).is_some() {
            bail!("object {qname_text} already exists");
        }
        let qname = self.intern(&qname_text)?;
        let object = Object::TechnicalEnum(TechnicalEnum {
            qname,
            name: self.intern(name)?,
            parent,
            namespace,
            file: SymbolHash::ZERO,
            module: SymbolHash::ZERO,
            source: SourceSpan::default(),
            dependencies: Vec::new(),
            values: ObjectHash::ZERO,
            position: ObjectHash::ZERO,
        });
        let hash = self.save_object(&object)?;
        self.append_to_list(&mut snapshot, &owner_qname, field, hash)?;
        snapshot.insert(qname, hash);
        self.write_snapshot(SnapshotName::Worktree, &snapshot)?;
        Ok((qname, hash))
    }

    pub fn create_technical_interface(
        &self,
        parent_qname: Option<&str>,
        namespace_qname: Option<&str>,
        name: &str,
    ) -> Result<(SymbolHash, ObjectHash)> {
        validate_local_name(name)?;
        let CodeTypeOwner {
            owner_qname,
            field,
            parent,
            namespace,
            qname_text,
        } = self.code_type_owner(parent_qname, namespace_qname, name, "types")?;
        let mut snapshot = self.editable_worktree_snapshot()?;
        if snapshot.get(SymbolHash::of(&qname_text)).is_some() {
            bail!("object {qname_text} already exists");
        }
        let qname = self.intern(&qname_text)?;
        let object = Object::TechnicalInterface(TechnicalInterface {
            qname,
            name: self.intern(name)?,
            parent,
            namespace,
            file: SymbolHash::ZERO,
            module: SymbolHash::ZERO,
            source: SourceSpan::default(),
            extends: SymbolHash::ZERO,
            dependencies: Vec::new(),
            methods: ObjectHash::ZERO,
            position: ObjectHash::ZERO,
            responsibilities: Vec::new(),
            non_responsibilities: Vec::new(),
            features: Vec::new(),
            non_features: Vec::new(),
            invariants: Vec::new(),
            usage: TopicList::default(),
            design_points: TopicList::default(),
        });
        let hash = self.save_object(&object)?;
        self.append_to_list(&mut snapshot, &owner_qname, field, hash)?;
        snapshot.insert(qname, hash);
        self.write_snapshot(SnapshotName::Worktree, &snapshot)?;
        Ok((qname, hash))
    }

    pub fn create_technical_mixin(
        &self,
        parent_qname: Option<&str>,
        namespace_qname: Option<&str>,
        name: &str,
    ) -> Result<(SymbolHash, ObjectHash)> {
        validate_local_name(name)?;
        let CodeTypeOwner {
            owner_qname,
            field,
            parent,
            namespace,
            qname_text,
        } = self.code_type_owner(parent_qname, namespace_qname, name, "types")?;
        let mut snapshot = self.editable_worktree_snapshot()?;
        if snapshot.get(SymbolHash::of(&qname_text)).is_some() {
            bail!("object {qname_text} already exists");
        }
        let qname = self.intern(&qname_text)?;
        let object = Object::TechnicalMixin(TechnicalMixin {
            qname,
            name: self.intern(name)?,
            parent,
            namespace,
            file: SymbolHash::ZERO,
            module: SymbolHash::ZERO,
            source: SourceSpan::default(),
            on: Vec::new(),
            superclass: SymbolHash::ZERO,
            interfaces: Vec::new(),
            mixins: Vec::new(),
            explicit_dependencies: Vec::new(),
            implicit_dependencies: Vec::new(),
            methods: ObjectHash::ZERO,
            types: ObjectHash::ZERO,
            position: ObjectHash::ZERO,
            responsibilities: Vec::new(),
            non_responsibilities: Vec::new(),
            features: Vec::new(),
            non_features: Vec::new(),
            invariants: Vec::new(),
            usage: TopicList::default(),
            design_points: TopicList::default(),
        });
        let hash = self.save_object(&object)?;
        self.append_to_list(&mut snapshot, &owner_qname, field, hash)?;
        snapshot.insert(qname, hash);
        self.write_snapshot(SnapshotName::Worktree, &snapshot)?;
        Ok((qname, hash))
    }

    pub fn create_technical_function(
        &self,
        namespace_qname: &str,
        name: &str,
    ) -> Result<(SymbolHash, ObjectHash)> {
        validate_local_name(name)?;
        let namespace = self.intern(namespace_qname)?;
        self.require_kind(
            namespace_qname,
            namespace,
            |object| matches!(object, Object::TechnicalNamespace(_)),
            "a technical namespace",
        )?;
        let qname_text = format!("{namespace_qname}/{name}");
        let mut snapshot = self.editable_worktree_snapshot()?;
        if snapshot.get(SymbolHash::of(&qname_text)).is_some() {
            bail!("object {qname_text} already exists");
        }
        let qname = self.intern(&qname_text)?;
        let object = Object::TechnicalFunction(TechnicalFunction {
            qname,
            name: self.intern(name)?,
            parent: namespace,
            namespace,
            file: SymbolHash::ZERO,
            module: SymbolHash::ZERO,
            source: SourceSpan::default(),
            is_async: false,
            explicit_dependencies: Vec::new(),
            implicit_dependencies: Vec::new(),
            position: ObjectHash::ZERO,
            arguments: ObjectHash::ZERO,
            return_value: ObjectHash::ZERO,
            usage: TopicList::default(),
            design_points: TopicList::default(),
        });
        let hash = self.save_object(&object)?;
        // A function is a direct member of the namespace, like the other code types
        // (`code_type_owner` lists them in `entities`): `children` holds the *sub*
        // namespaces, so a function written there was read back as one - a reader walking
        // `children` descended into a function and one enumerating `entities` never found it.
        self.append_to_list(&mut snapshot, namespace_qname, "entities", hash)?;
        snapshot.insert(qname, hash);
        self.write_snapshot(SnapshotName::Worktree, &snapshot)?;
        Ok((qname, hash))
    }

    pub fn create_technical_method(
        &self,
        parent_qname: &str,
        prototype: &str,
    ) -> Result<(SymbolHash, ObjectHash)> {
        validate_paragraph(prototype, "prototype")?;
        if prototype.trim().is_empty() {
            bail!("method prototype must not be empty");
        }
        if let Some(visibility) = prototype.split_whitespace().find(|token| {
            matches!(
                *token,
                "pub" | "public" | "private" | "protected" | "internal"
            )
        }) {
            bail!("method prototype must not include visibility modifier {visibility}");
        }
        let parent = self.intern(parent_qname)?;
        self.require_container(parent_qname, parent, "method", "method")?;
        let name = self.intern(prototype)?;
        let qname_text = format!("{parent_qname}/{prototype}");
        let mut snapshot = self.editable_worktree_snapshot()?;
        if snapshot.get(SymbolHash::of(&qname_text)).is_some() {
            bail!("object {qname_text} already exists");
        }
        let qname = self.intern(&qname_text)?;
        let object = Object::TechnicalMethod(TechnicalMethod {
            qname,
            name,
            parent,
            source: SourceSpan::default(),
            is_static: false,
            is_async: false,
            is_abstract: false,
            is_const: false,
            overrides: SymbolHash::ZERO,
            explicit_dependencies: Vec::new(),
            implicit_dependencies: Vec::new(),
            position: ObjectHash::ZERO,
            arguments: ObjectHash::ZERO,
            return_value: ObjectHash::ZERO,
            usage: TopicList::default(),
            design_points: TopicList::default(),
        });
        let hash = self.save_object(&object)?;
        self.append_to_list(&mut snapshot, parent_qname, "method", hash)?;
        snapshot.insert(qname, hash);
        self.write_snapshot(SnapshotName::Worktree, &snapshot)?;
        Ok((qname, hash))
    }

    fn parse_source_span(&self, text: &str) -> Result<SourceSpan> {
        let (path, range) = text
            .rsplit_once(':')
            .with_context(|| format!("source span {text} must be path:start-end"))?;
        let (start, end) = range
            .split_once('-')
            .with_context(|| format!("source span {text} must be path:start-end"))?;
        let start = start.parse::<u32>()?;
        let end = end.parse::<u32>()?;
        if start > end {
            bail!("source span {text} has start after end");
        }
        Ok(SourceSpan {
            path: self.intern(path)?,
            start,
            end,
        })
    }

    pub fn create_technical_part(
        &self,
        parent_qname: &str,
        source_path: &str,
    ) -> Result<(SymbolHash, ObjectHash)> {
        if source_path.trim().is_empty() {
            bail!("part source must not be empty");
        }
        self.require_container(parent_qname, self.intern(parent_qname)?, "parts", "part")?;
        let source = self.parse_source_span(source_path)?;
        let object = Object::new_technical_part(
            self,
            parent_qname,
            None,
            source,
            Vec::new(),
            Vec::new(),
            ObjectHash::ZERO,
            ObjectHash::ZERO,
            ObjectHash::ZERO,
        )?;
        let qname = object.qname();
        let mut snapshot = self.editable_worktree_snapshot()?;
        if snapshot.get(qname).is_some() {
            bail!("object {} already exists", self.resolve(qname)?);
        }
        let hash = self.save_object(&object)?;
        self.append_to_list(&mut snapshot, parent_qname, "parts", hash)?;
        snapshot.insert(qname, hash);
        self.write_snapshot(SnapshotName::Worktree, &snapshot)?;
        Ok((qname, hash))
    }

    /// Create a requirement persona with a role-representative local id and a
    /// display name. The id is the qname key (`requirement/user/<id>`);
    /// display_name carries the fictional persona's personal name.
    pub fn create_requirement_user(
        &self,
        name_text: &str,
        display_name: &str,
    ) -> Result<(SymbolHash, ObjectHash)> {
        validate_local_name(name_text)?;
        let qname_text = format!("requirement/user/{name_text}");
        let qname = self.intern(&qname_text)?;
        let name = self.intern(name_text)?;
        let parent = self.intern("requirement")?;
        let mut snapshot = self.editable_worktree_snapshot()?;
        if snapshot.get(qname).is_some() {
            bail!("object {qname_text} already exists");
        }
        let object = Object::RequirementUser(RequirementUser {
            qname,
            name,
            parent,
            display_name: display_name.to_owned(),
            age: String::new(),
            occupation: String::new(),
            situations: Vec::new(),
            hobbies: Vec::new(),
            needs: Vec::new(),
            priority: 0,
            stories: Vec::new(),
        });
        let hash = self.save_object(&object)?;
        self.append_child(&mut snapshot, parent, ListField::Users, hash)?;
        snapshot.insert(qname, hash);
        self.write_snapshot(SnapshotName::Worktree, &snapshot)?;
        Ok((qname, hash))
    }

    pub fn create_requirement_story(&self, name: &str) -> Result<(SymbolHash, ObjectHash)> {
        validate_requirement_name(name)?;
        let parent = self.intern("requirement")?;
        let qname_text = format!("requirement/story/{name}");
        let qname = self.intern(&qname_text)?;
        let mut snapshot = self.editable_worktree_snapshot()?;
        if snapshot.get(qname).is_some() {
            bail!("object {qname_text} already exists");
        }
        let object = Object::RequirementStory(RequirementStory {
            qname,
            name: self.intern(name)?,
            parent,
            display_name: String::new(),
            preconditions: Vec::new(),
            frequency: 0,
            narrative: ObjectHash::ZERO,
            requirement: Vec::new(),
            supporters: Vec::new(),
            functions: Vec::new(),
            protagonist: SymbolHash::ZERO,
        });
        let hash = self.save_object(&object)?;
        self.append_child(&mut snapshot, parent, ListField::Stories, hash)?;
        snapshot.insert(qname, hash);
        self.write_snapshot(SnapshotName::Worktree, &snapshot)?;
        Ok((qname, hash))
    }

    pub fn create_requirement_system(&self, name: &str) -> Result<(SymbolHash, ObjectHash)> {
        validate_requirement_name(name)?;
        let parent = self.intern("requirement")?;
        let qname_text = format!("requirement/system/{name}");
        let qname = self.intern(&qname_text)?;
        let mut snapshot = self.editable_worktree_snapshot()?;
        if snapshot.get(qname).is_some() {
            bail!("object {qname_text} already exists");
        }
        let object = Object::RequirementSystem(RequirementSystem {
            qname,
            name: self.intern(name)?,
            parent,
            display_name: String::new(),
            position: ObjectHash::ZERO,
            app_form: ObjectHash::ZERO,
            users: Vec::new(),
            modules: ObjectHash::ZERO,
        });
        let hash = self.save_object(&object)?;
        self.append_child(&mut snapshot, parent, ListField::Systems, hash)?;
        snapshot.insert(qname, hash);
        self.write_snapshot(SnapshotName::Worktree, &snapshot)?;
        Ok((qname, hash))
    }

    pub fn create_requirement_module(
        &self,
        parent_qname: &str,
        name: &str,
    ) -> Result<(SymbolHash, ObjectHash)> {
        validate_requirement_name(name)?;
        let parent = self.intern(parent_qname)?;
        let qname_text = format!("{parent_qname}/{name}");
        let qname = self.intern(&qname_text)?;
        let mut snapshot = self.editable_worktree_snapshot()?;
        if snapshot.get(qname).is_some() {
            bail!("object {qname_text} already exists");
        }
        let parent_hash = snapshot
            .get(parent)
            .with_context(|| format!("{parent_qname} not found"))?;
        if !matches!(self.read(parent_hash)?, Object::RequirementSystem(_)) {
            bail!("{parent_qname} is not a RequirementSystem");
        }
        let object = Object::RequirementModule(RequirementModule {
            qname,
            name: self.intern(name)?,
            parent,
            display_name: String::new(),
            position: ObjectHash::ZERO,
            functions: ObjectHash::ZERO,
        });
        let hash = self.save_object(&object)?;
        self.append_child(&mut snapshot, parent, ListField::Modules, hash)?;
        snapshot.insert(qname, hash);
        self.write_snapshot(SnapshotName::Worktree, &snapshot)?;
        Ok((qname, hash))
    }

    pub fn create_requirement_function(
        &self,
        parent_qname: &str,
        name: &str,
    ) -> Result<(SymbolHash, ObjectHash)> {
        validate_requirement_name(name)?;
        let parent = self.intern(parent_qname)?;
        let qname_text = format!("{parent_qname}/{name}");
        let qname = self.intern(&qname_text)?;
        let mut snapshot = self.editable_worktree_snapshot()?;
        if snapshot.get(qname).is_some() {
            bail!("object {qname_text} already exists");
        }
        let parent_hash = snapshot
            .get(parent)
            .with_context(|| format!("{parent_qname} not found"))?;
        if !matches!(self.read(parent_hash)?, Object::RequirementModule(_)) {
            bail!("{parent_qname} is not a RequirementModule");
        }
        let object = Object::RequirementFunction(RequirementFunction {
            qname,
            name: self.intern(name)?,
            parent,
            display_name: String::new(),
            function_type: 0,
            position: ObjectHash::ZERO,
            preconditions: Vec::new(),
            inputs: Vec::new(),
            outputs: Vec::new(),
            effects: Vec::new(),
        });
        let hash = self.save_object(&object)?;
        self.append_child(&mut snapshot, parent, ListField::Functions, hash)?;
        snapshot.insert(qname, hash);
        self.write_snapshot(SnapshotName::Worktree, &snapshot)?;
        Ok((qname, hash))
    }

    pub fn create_interaction_system(
        &self,
        name: &str,
        requirement_system: &str,
        medium: u8,
    ) -> Result<(SymbolHash, ObjectHash)> {
        validate_local_name(name)?;
        if medium != 1 && medium != 2 {
            bail!("interaction medium must be 1 (ui) or 2 (cli)");
        }
        let qname_text = format!("interaction/system/{name}");
        let qname = self.intern(&qname_text)?;
        let parent = self.intern("interaction/system")?;
        let mut snapshot = self.editable_worktree_snapshot()?;
        if snapshot.get(qname).is_some() {
            bail!("object {qname_text} already exists");
        }
        let requirement = self.intern(requirement_system)?;
        let requirement_hash = snapshot
            .get(requirement)
            .with_context(|| format!("{requirement_system} not found"))?;
        if !matches!(self.read(requirement_hash)?, Object::RequirementSystem(_)) {
            bail!("{requirement_system} is not a RequirementSystem");
        }
        let object = Object::InteractionSystem(InteractionSystem {
            qname,
            name: self.intern(name)?,
            parent,
            requirement_system: requirement,
            medium,
            top_level: Vec::new(),
            entry: SymbolHash::ZERO,
        });
        let hash = self.save_object(&object)?;
        let root_hash = snapshot
            .get(parent)
            .context("interaction/system root not found")?;
        let mut root = self.read(root_hash)?;
        let Object::InteractionSystemRoot(value) = &mut root else {
            bail!("interaction/system is not an InteractionSystemRoot");
        };
        value.systems.push(hash);
        let root_hash = self.save_object(&root)?;
        snapshot.insert(parent, root_hash);
        snapshot.insert(qname, hash);
        self.write_snapshot(SnapshotName::Worktree, &snapshot)?;
        Ok((qname, hash))
    }

    pub fn create_interaction_page(
        &self,
        system_qname: &str,
        name: &str,
        display_name: &str,
    ) -> Result<(SymbolHash, ObjectHash)> {
        self.create_interaction_titled_container(system_qname, "page", name, display_name, true)
    }

    pub fn create_interaction_panel(
        &self,
        host_qname: &str,
        name: &str,
        display_name: &str,
    ) -> Result<(SymbolHash, ObjectHash)> {
        self.create_interaction_titled_container(host_qname, "panel", name, display_name, true)
    }

    fn create_interaction_titled_container(
        &self,
        host_qname: &str,
        segment: &str,
        name: &str,
        display_name: &str,
        append_child: bool,
    ) -> Result<(SymbolHash, ObjectHash)> {
        validate_local_name(name)?;
        let host = self.intern(host_qname)?;
        let qname_text = format!("{host_qname}/{segment}/{name}");
        let qname = self.intern(&qname_text)?;
        let mut snapshot = self.editable_worktree_snapshot()?;
        if snapshot.get(qname).is_some() {
            bail!("object {qname_text} already exists");
        }
        let host_hash = snapshot
            .get(host)
            .with_context(|| format!("{host_qname} not found"))?;
        let host_object = self.read(host_hash)?;
        match segment {
            "page" => {
                if !matches!(host_object, Object::InteractionSystem(_)) {
                    bail!("{host_qname} is not an InteractionSystem");
                }
            }
            "panel" => {
                let kind = match &host_object {
                    Object::InteractionElement(value) => Some(value.kind()),
                    _ => None,
                };
                if !matches!(
                    kind,
                    Some(
                        InteractionElementKind::Page
                            | InteractionElementKind::Panel
                            | InteractionElementKind::Dialog
                    )
                ) {
                    bail!("{host_qname} is not a page, panel or dialog");
                }
            }
            _ => bail!("unsupported interaction container segment {segment}"),
        }
        let kind = InteractionElementKind::from_str(segment)
            .ok_or_else(|| anyhow::anyhow!("invalid interaction kind {segment}"))?;
        let common = InteractionElementCommon {
            qname,
            name: self.intern(name)?,
            parent: host,
            display_name: display_name.to_owned(),
            position: String::new(),
            notes: Vec::new(),
            children: Vec::new(),
            ui_mockups: TopicList::default(),
        };
        let object = Object::InteractionElement(InteractionElement::new(
            common,
            InteractionElementData::default_for(kind),
        ));
        let hash = self.save_object(&object)?;
        if append_child {
            self.append_interaction_child(&mut snapshot, host, hash)?;
        }
        snapshot.insert(qname, hash);
        self.write_snapshot(SnapshotName::Worktree, &snapshot)?;
        Ok((qname, hash))
    }

    pub fn create_interaction_dialog(
        &self,
        system_qname: &str,
        name: &str,
        display_name: &str,
        modal: bool,
    ) -> Result<(SymbolHash, ObjectHash)> {
        validate_local_name(name)?;
        let parent = self.intern(system_qname)?;
        let qname_text = format!("{system_qname}/dialog/{name}");
        let qname = self.intern(&qname_text)?;
        let mut snapshot = self.editable_worktree_snapshot()?;
        if snapshot.get(qname).is_some() {
            bail!("object {qname_text} already exists");
        }
        let parent_hash = snapshot
            .get(parent)
            .with_context(|| format!("{system_qname} not found"))?;
        if !matches!(self.read(parent_hash)?, Object::InteractionSystem(_)) {
            bail!("{system_qname} is not an InteractionSystem");
        }
        let common = InteractionElementCommon {
            qname,
            name: self.intern(name)?,
            parent,
            display_name: display_name.to_owned(),
            position: String::new(),
            notes: Vec::new(),
            children: Vec::new(),
            ui_mockups: TopicList::default(),
        };
        let object = Object::InteractionElement(InteractionElement::new(
            common,
            InteractionElementData::Dialog(InteractionDialogData { modal }),
        ));
        let hash = self.save_object(&object)?;
        self.append_interaction_child(&mut snapshot, parent, hash)?;
        snapshot.insert(qname, hash);
        self.write_snapshot(SnapshotName::Worktree, &snapshot)?;
        Ok((qname, hash))
    }

    pub fn create_interaction_menu(
        &self,
        host_qname: &str,
        name: &str,
    ) -> Result<(SymbolHash, ObjectHash)> {
        self.create_interaction_overlay(host_qname, "menu", name)
    }

    pub fn create_interaction_notification(
        &self,
        host_qname: &str,
        name: &str,
    ) -> Result<(SymbolHash, ObjectHash)> {
        self.create_interaction_overlay(host_qname, "notification", name)
    }

    fn create_interaction_overlay(
        &self,
        host_qname: &str,
        segment: &str,
        name: &str,
    ) -> Result<(SymbolHash, ObjectHash)> {
        validate_local_name(name)?;
        let parent = self.intern(host_qname)?;
        let qname_text = format!("{host_qname}/{segment}/{name}");
        let qname = self.intern(&qname_text)?;
        let mut snapshot = self.editable_worktree_snapshot()?;
        if snapshot.get(qname).is_some() {
            bail!("object {qname_text} already exists");
        }
        let host_hash = snapshot
            .get(parent)
            .with_context(|| format!("{host_qname} not found"))?;
        let host_object = self.read(host_hash)?;
        let host_kind = match &host_object {
            Object::InteractionElement(value) => Some(value.kind()),
            _ => None,
        };
        if !matches!(
            host_kind,
            Some(
                InteractionElementKind::Page
                    | InteractionElementKind::Panel
                    | InteractionElementKind::Dialog
            )
        ) {
            bail!("{host_qname} is not a page, panel or dialog");
        }
        let kind = InteractionElementKind::from_str(segment)
            .ok_or_else(|| anyhow::anyhow!("invalid interaction kind {segment}"))?;
        let common = InteractionElementCommon {
            qname,
            name: self.intern(name)?,
            parent,
            display_name: String::new(),
            position: String::new(),
            notes: Vec::new(),
            children: Vec::new(),
            ui_mockups: TopicList::default(),
        };
        let object = Object::InteractionElement(InteractionElement::new(
            common,
            InteractionElementData::default_for(kind),
        ));
        let hash = self.save_object(&object)?;
        snapshot.insert(qname, hash);
        self.write_snapshot(SnapshotName::Worktree, &snapshot)?;
        Ok((qname, hash))
    }

    pub fn create_interaction_tooltip(
        &self,
        host_qname: &str,
        name: &str,
        anchor_qname: &str,
    ) -> Result<(SymbolHash, ObjectHash)> {
        validate_local_name(name)?;
        let parent = self.intern(host_qname)?;
        let anchor = self.intern(anchor_qname)?;
        let qname_text = format!("{host_qname}/tooltip/{name}");
        let qname = self.intern(&qname_text)?;
        let mut snapshot = self.editable_worktree_snapshot()?;
        if snapshot.get(qname).is_some() {
            bail!("object {qname_text} already exists");
        }
        let anchor_hash = snapshot
            .get(anchor)
            .with_context(|| format!("{anchor_qname} not found"))?;
        if !matches!(self.read(anchor_hash)?, Object::InteractionElement(_)) {
            bail!("{anchor_qname} is not an interaction object");
        }
        // The documentation says a tooltip's host is a page, panel or dialog, and that its
        // anchor is an element of the same interaction system. Neither was checked, so a
        // tooltip could be created under a qname that names nothing (or under a leaf
        // element) and point at another system's element, `arche check interaction` said
        // nothing about either, and every reader that places a tooltip by its parent/anchor
        // pair put it in the wrong place.
        let host_hash = snapshot
            .get(parent)
            .with_context(|| format!("{host_qname} not found"))?;
        let host_kind = match self.read(host_hash)? {
            Object::InteractionElement(host) => Some(host.kind()),
            _ => None,
        };
        if !matches!(
            host_kind,
            Some(
                InteractionElementKind::Page
                    | InteractionElementKind::Panel
                    | InteractionElementKind::Dialog
            )
        ) {
            bail!("{host_qname} cannot host a tooltip: the host must be a page, panel or dialog");
        }
        match interaction_system_of(host_qname) {
            Some(host_system) if Some(host_system) != interaction_system_of(anchor_qname) => {
                bail!("{anchor_qname} belongs to another interaction system");
            }
            _ => {}
        }
        let common = InteractionElementCommon {
            qname,
            name: self.intern(name)?,
            parent,
            display_name: String::new(),
            position: String::new(),
            notes: Vec::new(),
            children: Vec::new(),
            ui_mockups: TopicList::default(),
        };
        let object = Object::InteractionElement(InteractionElement::new(
            common,
            InteractionElementData::Tooltip(InteractionTooltipData {
                anchor: anchor_qname.to_owned(),
            }),
        ));
        let hash = self.save_object(&object)?;
        snapshot.insert(qname, hash);
        self.write_snapshot(SnapshotName::Worktree, &snapshot)?;
        Ok((qname, hash))
    }

    pub fn create_interaction_element(
        &self,
        parent_qname: &str,
        name: &str,
        kind: &str,
    ) -> Result<(SymbolHash, ObjectHash)> {
        validate_local_name(name)?;
        let parent = self.intern(parent_qname)?;
        let parent_hash = self
            .worktree_snapshot()?
            .get(parent)
            .with_context(|| format!("{parent_qname} not found"))?;
        let parent_object = self.read(parent_hash)?;
        let parent_kind = match &parent_object {
            Object::InteractionElement(value) => Some(value.kind()),
            _ => None,
        };
        let element_kind = InteractionElementKind::from_str(kind)
            .ok_or_else(|| anyhow::anyhow!("invalid interaction kind {kind}"))?;
        let qname_text = match &parent_object {
            Object::InteractionSystem(_) => match element_kind {
                InteractionElementKind::Command => format!("{parent_qname}/command/{name}"),
                InteractionElementKind::Mode => format!("{parent_qname}/mode/{name}"),
                _ => bail!("top-level elements must be command or mode"),
            },
            Object::InteractionElement(_) => match parent_kind {
                Some(InteractionElementKind::Command) => format!("{parent_qname}/{name}"),
                Some(
                    InteractionElementKind::Page
                    | InteractionElementKind::Panel
                    | InteractionElementKind::Dialog
                    | InteractionElementKind::Menu
                    | InteractionElementKind::Notification
                    | InteractionElementKind::Tooltip,
                ) => format!("{parent_qname}/element/{name}"),
                _ => bail!("{parent_qname} cannot contain an element"),
            },
            _ => bail!("{parent_qname} cannot contain an interaction object"),
        };
        let qname = self.intern(&qname_text)?;
        let mut snapshot = self.editable_worktree_snapshot()?;
        if snapshot.get(qname).is_some() {
            bail!("object {qname_text} already exists");
        }
        let common = InteractionElementCommon {
            qname,
            name: self.intern(name)?,
            parent,
            display_name: String::new(),
            position: String::new(),
            notes: Vec::new(),
            children: Vec::new(),
            ui_mockups: TopicList::default(),
        };
        let object = Object::InteractionElement(InteractionElement::new(
            common,
            InteractionElementData::default_for(element_kind),
        ));
        let hash = self.save_object(&object)?;
        if parent_kind != Some(InteractionElementKind::Command) {
            self.append_interaction_child(&mut snapshot, parent, hash)?;
        }
        if parent_kind == Some(InteractionElementKind::Command) {
            // Subcommands are stored in the parent's typed properties.
            let mut parent_object = self.read(parent_hash)?;
            if let Object::InteractionElement(value) = &mut parent_object
                && let InteractionElementData::Command(command) = &mut value.data
            {
                command.subcommands.push(qname_text.clone());
                let parent_hash = self.save_object(&parent_object)?;
                snapshot.insert(parent, parent_hash);
            }
        }
        snapshot.insert(qname, hash);
        self.write_snapshot(SnapshotName::Worktree, &snapshot)?;
        Ok((qname, hash))
    }

    fn append_interaction_child(
        &self,
        snapshot: &mut Snapshot,
        parent: SymbolHash,
        child: ObjectHash,
    ) -> Result<()> {
        let parent_hash = snapshot
            .get(parent)
            .with_context(|| format!("parent {} not found", parent.to_hex()))?;
        let mut object = self.read(parent_hash)?;
        match &mut object {
            Object::InteractionSystem(value) => value.top_level.push(child),
            Object::InteractionElement(value) => value.common.children.push(child),
            _ => bail!("parent does not accept interaction children"),
        }
        let hash = self.save_object(&object)?;
        snapshot.insert(parent, hash);
        Ok(())
    }

    pub fn create_interaction_flow_directory(
        &self,
        parent_qname: &str,
        name: &str,
    ) -> Result<(SymbolHash, ObjectHash)> {
        validate_local_name(name)?;
        let parent = self.intern(parent_qname)?;
        let qname_text = format!("{parent_qname}/{name}");
        let qname = self.intern(&qname_text)?;
        let mut snapshot = self.editable_worktree_snapshot()?;
        if snapshot.get(qname).is_some() {
            bail!("object {qname_text} already exists");
        }
        let parent_hash = snapshot
            .get(parent)
            .with_context(|| format!("{parent_qname} not found"))?;
        if !matches!(
            self.read(parent_hash)?,
            Object::InteractionFlowRoot(_) | Object::InteractionFlowDirectory(_)
        ) {
            bail!("{parent_qname} is not a flow root or directory");
        }
        let object = Object::InteractionFlowDirectory(InteractionFlowDirectory {
            qname,
            name: self.intern(name)?,
            parent,
            directories: Vec::new(),
            flows: Vec::new(),
        });
        let hash = self.save_object(&object)?;
        self.append_flow_member(&mut snapshot, parent, hash, true)?;
        snapshot.insert(qname, hash);
        self.write_snapshot(SnapshotName::Worktree, &snapshot)?;
        Ok((qname, hash))
    }

    pub fn create_interaction_flow(
        &self,
        parent_qname: &str,
        function_qname: &str,
        description: &str,
    ) -> Result<(SymbolHash, ObjectHash)> {
        let function = self.intern(function_qname)?;
        let function_text = function_qname.rsplit('/').next().unwrap_or(function_qname);
        validate_requirement_name(function_text)?;
        let parent = self.intern(parent_qname)?;
        let qname_text = format!("{parent_qname}/{function_text}");
        let qname = self.intern(&qname_text)?;
        let mut snapshot = self.editable_worktree_snapshot()?;
        if snapshot.get(qname).is_some() {
            bail!("object {qname_text} already exists");
        }
        let parent_hash = snapshot
            .get(parent)
            .with_context(|| format!("{parent_qname} not found"))?;
        if !matches!(
            self.read(parent_hash)?,
            Object::InteractionFlowRoot(_) | Object::InteractionFlowDirectory(_)
        ) {
            bail!("{parent_qname} is not a flow root or directory");
        }
        // A flow's system is the requirement system of its function (`flow_system` in the
        // interaction checker), so "the function exists" is not enough: a flow whose
        // `--function` names a technical object, a concept or a persona keeps the same
        // `not a RequirementFunction` diagnostic in `arche check interaction`, where it also
        // silences that check's "elements belong to this system" half, and no display name.
        // The kind is part of what the caller has to get right, like the anchor of a tooltip.
        let function_hash = snapshot
            .get(function)
            .with_context(|| format!("{function_qname} not found"))?;
        if !matches!(self.read(function_hash)?, Object::RequirementFunction(_)) {
            bail!("{function_qname} is not a requirement function");
        }
        let object = Object::InteractionFlow(InteractionFlow {
            qname,
            name: self.intern(function_text)?,
            parent,
            function,
            elements: Vec::new(),
            description: description.to_owned(),
        });
        let hash = self.save_object(&object)?;
        self.append_flow_member(&mut snapshot, parent, hash, false)?;
        snapshot.insert(qname, hash);
        self.write_snapshot(SnapshotName::Worktree, &snapshot)?;
        Ok((qname, hash))
    }

    fn append_flow_member(
        &self,
        snapshot: &mut Snapshot,
        parent: SymbolHash,
        child: ObjectHash,
        directory: bool,
    ) -> Result<()> {
        let parent_hash = snapshot
            .get(parent)
            .with_context(|| format!("parent {} not found", parent.to_hex()))?;
        let mut object = self.read(parent_hash)?;
        match &mut object {
            Object::InteractionFlowRoot(value) => {
                if directory {
                    value.directories.push(child);
                } else {
                    value.flows.push(child);
                }
            }
            Object::InteractionFlowDirectory(value) => {
                if directory {
                    value.directories.push(child);
                } else {
                    value.flows.push(child);
                }
            }
            _ => bail!("parent is not a flow root or directory"),
        }
        let hash = self.save_object(&object)?;
        snapshot.insert(parent, hash);
        Ok(())
    }

    fn append_child(
        &self,
        snapshot: &mut Snapshot,
        parent: SymbolHash,
        field: ListField,
        child: ObjectHash,
    ) -> Result<()> {
        let parent_hash = snapshot
            .get(parent)
            .with_context(|| format!("parent {} not found", parent.to_hex()))?;
        let mut parent_object = self.read(parent_hash)?;
        let mut list_hash = field.get(&parent_object)?;
        if list_hash.is_zero() {
            let parent_text = self.resolve(parent)?;
            let list_qname = self.intern(&format!("{parent_text}/{}", field.name()))?;
            let list = ObjectList {
                qname: list_qname,
                name: self.intern(field.name())?,
                parent,
                items: Vec::new(),
            };
            list_hash = self.save_object(&Object::ObjectList(list))?;
            field.set(&mut parent_object, list_hash)?;
            let parent_hash = self.save_object(&parent_object)?;
            snapshot.insert(parent, parent_hash);
            snapshot.insert(list_qname, list_hash);
        }
        let mut list = match self.read(list_hash)? {
            Object::ObjectList(value) => value,
            other => bail!("list is {}", other.kind().name()),
        };
        let list_qname = list.qname;
        if !list.items.contains(&child) {
            list.items.push(child);
        }
        let list_hash = self.save_object(&Object::ObjectList(list))?;
        snapshot.insert(list_qname, list_hash);
        field.set(&mut parent_object, list_hash)?;
        let parent_hash = self.save_object(&parent_object)?;
        snapshot.insert(parent, parent_hash);
        Ok(())
    }

    /// Move an already-mounted child to an anchor inside its parent.
    ///
    /// Anchor forms:
    /// - `parent/field`: a list field qname (the virtual element after the last
    ///   item, so the child is placed at the end) or an empty single-value
    ///   object field;
    /// - any object qname in the same list: the child is inserted before it.
    pub fn place_child(
        &self,
        parent_qname: &str,
        child_qname: &str,
        anchor_qname: &str,
    ) -> Result<()> {
        let mut snapshot = self.editable_worktree_snapshot()?;
        let parent_name = self.intern(parent_qname)?;
        let parent_hash = snapshot
            .get(parent_name)
            .with_context(|| format!("{parent_qname} not found"))?;
        let child_name = self.intern(child_qname)?;
        let child_hash = snapshot
            .get(child_name)
            .with_context(|| format!("{child_qname} not found"))?;
        let anchor_hash = snapshot.get(self.intern(anchor_qname)?);
        let mut parent = self.read(parent_hash)?;

        let fields = parent.properties();
        for spec in &fields {
            let field_qname = format!("{parent_qname}/{}", spec.name);
            match parent.get_property(&spec.name) {
                Ok(PropertyValue::ObjectRef(list_hash)) if !list_hash.is_zero() => {
                    let Object::ObjectList(mut list) = self.read(list_hash)? else {
                        continue;
                    };
                    let Some(index) = list.items.iter().position(|item| *item == child_hash) else {
                        continue;
                    };
                    if anchor_qname == field_qname {
                        list.items.remove(index);
                        list.items.push(child_hash);
                    } else {
                        let anchor_hash = anchor_hash.with_context(|| {
                            format!("anchor {anchor_qname} not found for {field_qname}")
                        })?;
                        let Some(target) = list.items.iter().position(|item| *item == anchor_hash)
                        else {
                            bail!("anchor {anchor_qname} is not in {field_qname}");
                        };
                        if target == index {
                            return Ok(());
                        }
                        list.items.remove(index);
                        let target = list
                            .items
                            .iter()
                            .position(|item| *item == anchor_hash)
                            .expect("anchor remains in the list");
                        list.items.insert(target, child_hash);
                    }
                    let list_qname = list.qname;
                    let list_hash = self.save_object(&Object::ObjectList(list))?;
                    snapshot.insert(list_qname, list_hash);
                    parent.set_property(&spec.name, PropertyValue::ObjectRef(list_hash))?;
                    let parent_hash = self.save_object(&parent)?;
                    snapshot.insert(parent_name, parent_hash);
                    self.write_snapshot(SnapshotName::Worktree, &snapshot)?;
                    return Ok(());
                }
                Ok(PropertyValue::ObjectRefList(values)) => {
                    let Some(index) = values.iter().position(|item| *item == child_hash) else {
                        continue;
                    };
                    let mut items = values.as_slice().to_vec();
                    if anchor_qname == field_qname {
                        items.remove(index);
                        items.push(child_hash);
                    } else {
                        let anchor_hash = anchor_hash.with_context(|| {
                            format!("anchor {anchor_qname} not found for {field_qname}")
                        })?;
                        let Some(target) = items.iter().position(|item| *item == anchor_hash)
                        else {
                            bail!("anchor {anchor_qname} is not in {field_qname}");
                        };
                        if target == index {
                            return Ok(());
                        }
                        items.remove(index);
                        let target = items
                            .iter()
                            .position(|item| *item == anchor_hash)
                            .expect("anchor remains in the list");
                        items.insert(target, child_hash);
                    }
                    parent.set_property(
                        &spec.name,
                        PropertyValue::ObjectRefList(crate::refs::ObjectRefList(items)),
                    )?;
                    let parent_hash = self.save_object(&parent)?;
                    snapshot.insert(parent_name, parent_hash);
                    self.write_snapshot(SnapshotName::Worktree, &snapshot)?;
                    return Ok(());
                }
                _ => {}
            }
        }

        // The child may have been mounted in a single-value object field. The
        // anchor is that field itself; it must not already hold another object.
        for spec in &fields {
            if anchor_qname != format!("{parent_qname}/{}", spec.name) {
                continue;
            }
            if let Ok(PropertyValue::ObjectRef(current)) = parent.get_property(&spec.name) {
                if current == child_hash {
                    return Ok(());
                }
                if !current.is_zero() {
                    bail!("{anchor_qname} already has a value; use update to replace it");
                }
                parent.set_property(&spec.name, PropertyValue::ObjectRef(child_hash))?;
                let parent_hash = self.save_object(&parent)?;
                snapshot.insert(parent_name, parent_hash);
                self.write_snapshot(SnapshotName::Worktree, &snapshot)?;
                return Ok(());
            }
        }

        bail!(
            "{child_qname} is not mounted in a list of {parent_qname} and anchor {anchor_qname} is not an empty object field"
        )
    }

    /// Every filter is applied together: `--text` used to be a second mode of the CLI
    /// that dropped `query`, `--kind` and `--has-design`, so an accepted flag silently had
    /// no effect and the answer was a different set of objects (document owners instead of
    /// matching objects).
    pub fn search(
        &self,
        query: Option<&str>,
        kinds: &[String],
        has_design: bool,
        text: Option<&str>,
    ) -> Result<Vec<(ObjectHash, Object)>> {
        let normalized_kinds = kinds
            .iter()
            .map(|kind| kind.to_lowercase().replace('-', ""))
            .collect::<Vec<_>>();
        let snapshot = self.worktree_snapshot()?;
        let mut result = Vec::new();
        for (qname, hash) in snapshot.entries() {
            let object = self.read(*hash)?;
            let kind = object.kind().name().to_lowercase();
            let concrete_kind = match &object {
                Object::InteractionElement(value) => {
                    Some(format!("interaction{}", value.kind_str()).replace('-', ""))
                }
                _ => None,
            };
            if !normalized_kinds.is_empty()
                && !normalized_kinds.contains(&kind)
                && !concrete_kind
                    .as_deref()
                    .is_some_and(|kind| normalized_kinds.iter().any(|k| k == kind))
            {
                continue;
            }
            if has_design
                && !doc_fields(&object)
                    .iter()
                    .any(|(_, value)| !value.is_empty())
            {
                continue;
            }
            if let Some(query) = query {
                let qname_text = self.resolve(*qname)?;
                let name = object.name();
                let name_text = if name.is_zero() {
                    String::new()
                } else {
                    self.resolve(name)?
                };
                if !qname_text.contains(query) && !name_text.contains(query) {
                    continue;
                }
            }
            if let Some(text) = text
                && !self.document_contains(&object, text)?
            {
                continue;
            }
            result.push((*hash, object));
        }
        Ok(result)
    }

    /// Whether any document text this object owns contains `text`.
    ///
    /// The words live in document objects: an owner's field is a reference to one, and a
    /// paragraph/topic body is inline. Searching only the owner's own fields would miss
    /// every design field, which is where the text actually is.
    fn document_contains(&self, object: &Object, text: &str) -> Result<bool> {
        match object {
            Object::DocumentText(value) => return Ok(value.content().contains(text)),
            Object::DocumentTopic(value) => return Ok(value.title().contains(text)),
            Object::DocumentCode(value) => return Ok(value.source().contains(text)),
            Object::DocumentMermaid(value) => return Ok(value.source().contains(text)),
            Object::DocumentHtml(value) => return Ok(value.source().contains(text)),
            _ => {}
        }
        for (_, value) in doc_fields(object) {
            let found = match value {
                DocFieldValue::Ref(hash) if !hash.is_zero() => {
                    self.document_contains(&self.read(hash)?, text)?
                }
                DocFieldValue::Ref(_) => false,
                DocFieldValue::Texts(values) => values.iter().any(|value| value.contains(text)),
                DocFieldValue::Paragraphs(list) => {
                    list.items().iter().any(|value| value.contains(text))
                }
                DocFieldValue::Topics(list) => list.items().iter().any(|topic| {
                    topic.title().contains(text)
                        || topic
                            .body()
                            .items()
                            .iter()
                            .any(|value| value.contains(text))
                }),
            };
            if found {
                return Ok(true);
            }
        }
        Ok(false)
    }

    #[allow(clippy::collapsible_if)]
    /// Set one scalar property (String, bool or integer) from a CLI string.
    pub fn set_scalar(&self, qname_text: &str, field: &str, text: &str) -> Result<()> {
        let mut snapshot = self.editable_worktree_snapshot()?;
        let qname = self.intern(qname_text)?;
        let hash = snapshot
            .get(qname)
            .with_context(|| format!("{qname_text} not found"))?;
        let mut object = self.read(hash)?;
        let kind = object
            .get_property(field)
            .map_err(|error| anyhow::anyhow!("{qname_text}.{field}: {error}"))?
            .kind();
        let value = match kind {
            ValueKind::String => PropertyValue::String(text.to_owned()),
            ValueKind::Bool => PropertyValue::Bool(match text {
                "true" => true,
                "false" => false,
                _ => bail!("{qname_text}.{field} expects true or false"),
            }),
            ValueKind::Int => PropertyValue::Int(
                text.parse()
                    .with_context(|| format!("{qname_text}.{field} expects an integer"))?,
            ),
            other => bail!("{qname_text}.{field} is {other:?}, not a scalar property"),
        };
        object
            .set_property(field, value)
            .map_err(|error| anyhow::anyhow!("{qname_text}.{field}: {error}"))?;
        let hash = self.save_object(&object)?;
        snapshot.insert(qname, hash);
        self.write_snapshot(SnapshotName::Worktree, &snapshot)?;
        Ok(())
    }

    pub fn set_object_refs(&self, qname_text: &str, field: &str, targets: &[String]) -> Result<()> {
        let mut snapshot = self.editable_worktree_snapshot()?;
        let qname = self.intern(qname_text)?;
        let hash = snapshot
            .get(qname)
            .with_context(|| format!("{qname_text} not found"))?;
        let mut object = self.read(hash)?;
        let kind = object
            .get_property(field)
            .map_err(|error| anyhow::anyhow!("{qname_text}.{field}: {error}"))?
            .kind();
        if kind != ValueKind::ObjectRefList {
            bail!("{qname_text}.{field} is {kind:?}, not an object reference list");
        }
        let mut values = Vec::with_capacity(targets.len());
        for target in targets {
            let symbol = self.intern(target)?;
            let target_hash = snapshot
                .get(symbol)
                .with_context(|| format!("{target} not found"))?;
            values.push(target_hash);
        }
        object
            .set_property(
                field,
                PropertyValue::ObjectRefList(crate::refs::ObjectRefList(values)),
            )
            .map_err(|error| anyhow::anyhow!("{qname_text}.{field}: {error}"))?;
        let hash = self.save_object(&object)?;
        snapshot.insert(qname, hash);
        self.write_snapshot(SnapshotName::Worktree, &snapshot)?;
        Ok(())
    }

    pub fn set_strings(&self, qname_text: &str, field: &str, values: &[String]) -> Result<()> {
        let mut snapshot = self.editable_worktree_snapshot()?;
        let qname = self.intern(qname_text)?;
        let hash = snapshot
            .get(qname)
            .with_context(|| format!("{qname_text} not found"))?;
        let mut object = self.read(hash)?;
        let kind = object
            .get_property(field)
            .map_err(|error| anyhow::anyhow!("{qname_text}.{field}: {error}"))?
            .kind();
        let value = match kind {
            ValueKind::StringList => PropertyValue::StringList(values.to_vec()),
            other => bail!("{qname_text}.{field} is {other:?}, not a string list"),
        };
        object
            .set_property(field, value)
            .map_err(|error| anyhow::anyhow!("{qname_text}.{field}: {error}"))?;
        let hash = self.save_object(&object)?;
        snapshot.insert(qname, hash);
        self.write_snapshot(SnapshotName::Worktree, &snapshot)?;
        Ok(())
    }

    /// Set `position` whether the object stores it as a string or a
    /// DocumentText object.
    pub fn set_position(&self, qname_text: &str, text: &str) -> Result<()> {
        let snapshot = self.worktree_snapshot()?;
        let qname = self.intern(qname_text)?;
        let hash = snapshot
            .get(qname)
            .with_context(|| format!("{qname_text} not found"))?;
        let object = self.read(hash)?;
        match object.get_property("position").map(|value| value.kind()) {
            Ok(ValueKind::String) => self.set_scalar(qname_text, "position", text),
            Ok(ValueKind::ObjectRef) => self
                .set_document_text(qname_text, "position", text)
                .map(|_| ()),
            Ok(other) => bail!("{qname_text}.position is {other:?}"),
            // Some requirement objects expose position only as a document field.
            Err(_) => self
                .set_document_text(qname_text, "position", text)
                .map(|_| ()),
        }
    }

    pub fn import_doc_json(&self, owner_qname: &str, text: &str) -> Result<usize> {
        let value: Value = serde_json::from_str(text).context("parse document JSON")?;
        let Some(fields) = value
            .get("fields")
            .and_then(Value::as_object)
            .or_else(|| value.as_object())
        else {
            bail!("document JSON must contain an object of fields");
        };
        let owner_symbol = self.intern(owner_qname)?;
        let mut snapshot = self.editable_worktree_snapshot()?;
        let owner_hash = snapshot
            .get(owner_symbol)
            .with_context(|| format!("{owner_qname} not found"))?;
        let mut owner = self.read(owner_hash)?;
        let mut count = 0;
        // Scalar properties (display_name, priority, ...) are not document
        // fields, but batch/import callers expect to set them in the same
        // fields object. Apply them first so the later document writes see a
        // fresh owner with both scalar and document fields.
        let mut documents = Vec::new();
        let mut scalar_changed = false;
        for (field, spec) in fields {
            let kind = match doc_field_kind(&owner, field) {
                Ok(kind) => kind,
                Err(document_error) => {
                    let property = owner.get_property(field).map_err(|_| document_error)?;
                    let value = Self::scalar_property_value(field, spec, property.kind())?;
                    owner
                        .set_property(field, value)
                        .map_err(|error| anyhow::anyhow!("{owner_qname}.{field}: {error}"))?;
                    scalar_changed = true;
                    count += 1;
                    continue;
                }
            };
            let field = normalize_doc_field(&owner, field).to_owned();
            documents.push((field, spec.clone(), kind));
        }
        if scalar_changed {
            let hash = self.save_object(&owner)?;
            snapshot.insert(owner_symbol, hash);
        }
        for (field, spec, kind) in documents {
            let field = field.as_str();
            let spec = &spec;
            if let Some(hash) = snapshot.get(owner_symbol) {
                owner = self.read(hash)?;
            }
            let property_kind = owner.get_property(field).map(|value| value.kind()).ok();
            if let Some(property_kind) = property_kind {
                let inline = match property_kind {
                    ValueKind::StringList => Some(PropertyValue::StringList(inline_texts(spec)?)),
                    ValueKind::ParagraphList => {
                        Some(PropertyValue::ParagraphList(inline_paragraphs(spec)?))
                    }
                    ValueKind::TopicList => {
                        Some(PropertyValue::TopicList(inline_topics(self, spec)?))
                    }
                    _ => None,
                };
                if let Some(value) = inline {
                    owner
                        .set_property(field, value)
                        .map_err(|error| anyhow::anyhow!("{owner_qname}.{field}: {error}"))?;
                    let hash = self.save_object(&owner)?;
                    snapshot.insert(owner_symbol, hash);
                    count += 1;
                    continue;
                }
            }
            match kind {
                DocFieldKind::Text => {
                    let text = document_text(spec)?;
                    validate_paragraph(&text, field)?;
                    let document = Object::new_document_text(self, owner_qname, Some(field), text)?;
                    self.replace_doc_container(&mut snapshot, owner_qname, field, document)?;
                }
                DocFieldKind::List => {
                    let items = self.import_list_items(&mut snapshot, owner_qname, spec)?;
                    let document = Object::DocumentList(DocumentList {
                        qname: self.intern(&format!("{owner_qname}/{field}"))?,
                        name: self.intern(field)?,
                        parent: owner_symbol,
                        items,
                    });
                    self.replace_doc_container(&mut snapshot, owner_qname, field, document)?;
                }
                DocFieldKind::ParagraphList => {
                    let items = self.import_paragraph_items(&mut snapshot, owner_qname, spec)?;
                    let document = Object::DocumentParagraphList(DocumentParagraphList {
                        qname: self.intern(&format!("{owner_qname}/{field}"))?,
                        name: self.intern(field)?,
                        parent: owner_symbol,
                        items,
                    });
                    self.replace_doc_container(&mut snapshot, owner_qname, field, document)?;
                }
                DocFieldKind::TopicList => {
                    let value = inline_topics(self, spec)?;
                    owner
                        .set_property(field, PropertyValue::TopicList(value))
                        .map_err(|error| anyhow::anyhow!("{owner_qname}.{field}: {error}"))?;
                    let hash = self.save_object(&owner)?;
                    snapshot.insert(owner_symbol, hash);
                }
                DocFieldKind::Mermaid => {
                    let source = document_source(spec)?;
                    let document = Object::DocumentMermaid(DocumentMermaid {
                        qname: self.intern(&format!("{owner_qname}/{field}"))?,
                        name: self.intern(field)?,
                        parent: owner_symbol,
                        source,
                    });
                    self.replace_doc_container(&mut snapshot, owner_qname, field, document)?;
                }
            }
            count += 1;
        }
        self.write_snapshot(SnapshotName::Worktree, &snapshot)?;
        Ok(count)
    }

    fn scalar_property_value(field: &str, spec: &Value, kind: ValueKind) -> Result<PropertyValue> {
        Ok(match kind {
            ValueKind::String => PropertyValue::String(
                spec.as_str()
                    .with_context(|| format!("{field} expects a string"))?
                    .to_owned(),
            ),
            ValueKind::Bool => PropertyValue::Bool(
                spec.as_bool()
                    .with_context(|| format!("{field} expects true or false"))?,
            ),
            ValueKind::Int => PropertyValue::Int(
                spec.as_i64()
                    .with_context(|| format!("{field} expects an integer"))?,
            ),
            other => bail!("{field} is {other:?}, not a scalar property"),
        })
    }

    fn import_list_items(
        &self,
        snapshot: &mut Snapshot,
        owner_qname: &str,
        spec: &Value,
    ) -> Result<Vec<ObjectHash>> {
        let items = spec
            .get("items")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut hashes = Vec::new();
        for item in items {
            let text = document_text(&item)?;
            let object = Object::new_document_text(self, owner_qname, None, text)?;
            let qname = object.qname();
            let hash = self.save_object(&object)?;
            snapshot.insert(qname, hash);
            hashes.push(hash);
        }
        Ok(hashes)
    }

    fn import_paragraph_items(
        &self,
        snapshot: &mut Snapshot,
        owner_qname: &str,
        spec: &Value,
    ) -> Result<Vec<ObjectHash>> {
        if spec.is_null() {
            return Ok(Vec::new());
        }
        if let Some(items) = spec.get("items").and_then(Value::as_array) {
            let mut hashes = Vec::new();
            for item in items {
                hashes.push(self.import_block(snapshot, owner_qname, item)?);
            }
            return Ok(hashes);
        }
        Ok(vec![self.import_block(snapshot, owner_qname, spec)?])
    }

    fn import_block(
        &self,
        snapshot: &mut Snapshot,
        owner_qname: &str,
        spec: &Value,
    ) -> Result<ObjectHash> {
        let kind = spec.get("type").and_then(Value::as_str).unwrap_or("text");
        let object = match kind {
            "text" | "DocumentText" => {
                Object::new_document_text(self, owner_qname, None, document_text(spec)?)?
            }
            "list" | "DocumentList" => {
                let (qname, name, parent) =
                    crate::construct::new_identity(self, owner_qname, None)?;
                Object::DocumentList(DocumentList {
                    qname,
                    name,
                    parent,
                    items: self.import_list_items(snapshot, owner_qname, spec)?,
                })
            }
            "topic" => {
                let title = document_text(spec.get("title").unwrap_or(&Value::Null))?;
                let mut topic =
                    Object::new_document_topic(self, owner_qname, None, title, ObjectHash::ZERO)?;
                let topic_qname = topic.qname();
                let body_qname = self.intern(&format!("{}/body", self.resolve(topic_qname)?))?;
                let body = Object::DocumentParagraphList(DocumentParagraphList {
                    qname: body_qname,
                    name: self.intern("body")?,
                    parent: topic_qname,
                    items: self.import_paragraph_items(
                        snapshot,
                        owner_qname,
                        spec.get("body").unwrap_or(&Value::Null),
                    )?,
                });
                let body_hash = self.save_object(&body)?;
                if let Object::DocumentTopic(value) = &mut topic {
                    value.body = body_hash;
                }
                snapshot.insert(body_qname, body_hash);
                topic
            }
            "code" | "DocumentCode" => {
                let language = spec
                    .get("language")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                Object::new_document_code(
                    self,
                    owner_qname,
                    None,
                    language.to_owned(),
                    document_source(spec)?,
                )?
            }
            "mermaid" | "DocumentMermaid" => {
                let (qname, name, parent) =
                    crate::construct::new_identity(self, owner_qname, None)?;
                Object::DocumentMermaid(DocumentMermaid {
                    qname,
                    name,
                    parent,
                    source: document_source(spec)?,
                })
            }
            "html" | "DocumentHtml" => {
                Object::new_document_html(self, owner_qname, None, document_source(spec)?)?
            }
            other => bail!("unsupported document block type {other}"),
        };
        let qname = object.qname();
        let hash = self.save_object(&object)?;
        snapshot.insert(qname, hash);
        Ok(hash)
    }

    pub fn doc_lint(&self) -> Result<Vec<String>> {
        let mut errors = Vec::new();
        for (_, hash) in self.worktree_snapshot()?.entries() {
            match self.read(*hash)? {
                Object::DocumentText(value) => {
                    if value.content.contains('\n') || value.content.contains('\r') {
                        errors.push(format!(
                            "{}: text must be a single paragraph",
                            self.resolve(value.qname)?
                        ));
                    }
                }
                Object::DocumentTopic(value) => {
                    if value.title.contains('\n') || value.title.contains('\r') {
                        errors.push(format!(
                            "{}: topic title must be a single line",
                            self.resolve(value.qname)?
                        ));
                    }
                }
                _ => {}
            }
        }
        errors.sort();
        Ok(errors)
    }

    pub fn check(&self) -> Result<Vec<String>> {
        let snapshot = self.worktree_snapshot()?;
        let mut errors = Vec::new();
        for (_, hash) in snapshot.entries() {
            let object = self.read(*hash)?;
            let qname = self.resolve(object.qname())?;
            // Hash verification is intentionally disabled for now. It needs a
            // raw-record check so old object versions can be read without
            // retaining legacy fields in the current model.
            for (field, value) in doc_fields(&object) {
                let DocFieldValue::Ref(value) = value else {
                    continue;
                };
                if value.is_zero() {
                    continue;
                }
                if self.read(value).is_err() {
                    errors.push(format!("{qname}: field {field} target is missing"));
                    continue;
                }
                let field_object = self.read(value)?;
                let kind = doc_field_kind(&object, field)?;
                let expected = expected_doc_kind(kind);
                if field_object.kind() != expected
                    && !is_legacy_doc_field(&object, field, &field_object)
                {
                    errors.push(format!(
                        "{qname}: field {field} must be {}, found {}",
                        expected.name(),
                        field_object.kind().name()
                    ));
                }
            }
            match &object {
                Object::ObjectList(value) => {
                    for item in &value.items {
                        if self.read(*item).is_err() {
                            errors.push(format!("{qname}: list item {} is missing", item.to_hex()));
                        }
                    }
                }
                Object::DocumentList(value) => {
                    for item in &value.items {
                        if self.read(*item).is_err() {
                            errors.push(format!("{qname}: item {} is missing", item.to_hex()));
                        }
                    }
                }
                Object::DocumentParagraphList(value) => {
                    for item in &value.items {
                        if self.read(*item).is_err() {
                            errors.push(format!("{qname}: item {} is missing", item.to_hex()));
                        }
                    }
                }
                Object::DocumentTopic(value) => {
                    if self.read(value.body).is_err() {
                        errors.push(format!("{qname}: topic body is missing"));
                    }
                }
                Object::RequirementStory(value) => {
                    for user in &value.supporters {
                        let Ok(user_qname) = self.resolve(*user) else {
                            errors.push(format!("{qname}: supporter {} is missing", user.to_hex()));
                            continue;
                        };
                        match self.find_by_qname(&user_qname) {
                            Ok(hash) if matches!(self.read(hash)?, Object::RequirementUser(_)) => {}
                            Ok(_) => errors
                                .push(format!("{qname}: {user_qname} is not a RequirementUser")),
                            Err(_) => errors.push(format!("{qname}: {user_qname} is missing")),
                        }
                    }
                    for function in &value.functions {
                        let Ok(function_qname) = self.resolve(*function) else {
                            errors.push(format!(
                                "{qname}: function {} is missing",
                                function.to_hex()
                            ));
                            continue;
                        };
                        match self.find_by_qname(&function_qname) {
                            Ok(hash)
                                if matches!(self.read(hash)?, Object::RequirementFunction(_)) => {}
                            Ok(_) => errors.push(format!(
                                "{qname}: {function_qname} is not a RequirementFunction"
                            )),
                            Err(_) => errors.push(format!("{qname}: {function_qname} is missing")),
                        }
                    }
                    if !value.protagonist.is_zero() {
                        match self.find_by_qname(&self.resolve(value.protagonist)?) {
                            Ok(hash) if matches!(self.read(hash)?, Object::RequirementUser(_)) => {
                                if value.supporters.contains(&value.protagonist) {
                                    errors.push(format!(
                                        "{qname}: protagonist must not be in supporters"
                                    ));
                                }
                            }
                            Ok(_) => errors.push(format!(
                                "{qname}: protagonist {} is not a RequirementUser",
                                value.protagonist.to_hex()
                            )),
                            Err(_) => errors.push(format!(
                                "{qname}: protagonist {} is missing",
                                value.protagonist.to_hex()
                            )),
                        }
                    }
                }
                Object::RequirementFunction(value) => {
                    if matches!(value.function_type(), 2 | 4) && !value.inputs().is_empty() {
                        errors.push(format!(
                            "{qname}: action and notification functions must not have inputs"
                        ));
                    }
                    if value.function_type() == 2 && !value.outputs().is_empty() {
                        errors.push(format!("{qname}: action functions must not have outputs"));
                    }
                    if matches!(value.function_type(), 3 | 4) && !value.effects().is_empty() {
                        errors.push(format!(
                            "{qname}: display and notification functions must not have effects"
                        ));
                    }
                }
                Object::RequirementSystem(value) => {
                    if !value.modules.is_zero()
                        && let Ok(Object::ObjectList(list)) = self.read(value.modules)
                    {
                        for item in list.items {
                            if !matches!(self.read(item)?, Object::RequirementModule(_)) {
                                errors.push(format!(
                                    "{qname}: module {} has wrong kind",
                                    item.to_hex()
                                ));
                            }
                        }
                    }
                }
                Object::RequirementModule(value) => {
                    if !value.functions.is_zero()
                        && let Ok(Object::ObjectList(list)) = self.read(value.functions)
                    {
                        for item in list.items {
                            if !matches!(self.read(item)?, Object::RequirementFunction(_)) {
                                errors.push(format!(
                                    "{qname}: function {} has wrong kind",
                                    item.to_hex()
                                ));
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        errors.extend(self.doc_lint()?);
        errors.extend(self.doc_check()?);
        errors.sort();
        Ok(errors)
    }

    /// Validate every object and field in the requirement space.
    ///
    /// Required fields must be present and non-empty, references must point to
    /// the documented object kinds, and enum-like values must be in range.
    /// Diagnostics are formatted for the compiler-like CLI output.
    pub fn check_interaction_space(&self) -> Result<Vec<String>> {
        self.check_interaction_space_inner(false)
    }

    /// `require_ui` additionally requires every UI element to have at least one
    /// mockup topic. The interaction-design stage uses the plain check so it can
    /// finish before the UI-design stage creates images.
    pub fn check_interaction_space_with_ui(&self, require_ui: bool) -> Result<Vec<String>> {
        self.check_interaction_space_inner(require_ui)
    }

    fn check_interaction_space_inner(&self, require_ui: bool) -> Result<Vec<String>> {
        let mut errors = Vec::new();
        let mut flow_functions = HashMap::new();
        let objects = self.list_objects()?;
        // A flow directory names its container with one reference, so a chain of
        // directories can return to one it already passed: nothing in the record
        // structure prevents it (a pushed set can carry any shape), and every walk over
        // the space - `show --recursive`, the flow listing - would then never terminate.
        let mut directory_parents: HashMap<String, String> = HashMap::new();
        // Which interaction system realises which requirement system: this is what
        // tells a Flow (which lives under `interaction/flow/`) which system its
        // elements have to belong to.
        let mut systems_by_requirement: HashMap<String, String> = HashMap::new();
        for (_hash, object) in &objects {
            if let Object::InteractionSystem(value) = object {
                let qname = self.resolve(object.qname())?;
                let requirement = self.resolve(value.requirement_system())?;
                // The name, not the qname: that is what `interaction_system_of`
                // answers for an element.
                let name = interaction_system_of(&qname).unwrap_or(qname.as_str());
                // One requirement system is realised by one interaction system. A second
                // one used to be dropped silently by `or_insert_with`, and every Flow of
                // the system that lost then named the surviving system in its
                // "belongs to interaction system ..." diagnostic - a message about a
                // system the design was not in. The duplicate is named here instead.
                match systems_by_requirement.get(&requirement) {
                    Some(first) if first != name => errors.push(format!(
                        "{qname}.requirement_system: {requirement} is already realised by \
                         interaction system {first}; a requirement system has one interaction \
                         system"
                    )),
                    _ => {
                        systems_by_requirement
                            .entry(requirement)
                            .or_insert_with(|| name.to_string());
                    }
                }
            }
        }
        for (_hash, object) in &objects {
            let qname = self.resolve(object.qname())?;
            match object {
                Object::InteractionRoot(value) => {
                    for (label, hash, expected) in [
                        (
                            "system",
                            value.system().get(),
                            ObjectKind::InteractionSystemRoot,
                        ),
                        ("flow", value.flow().get(), ObjectKind::InteractionFlowRoot),
                    ] {
                        if hash.is_zero() {
                            errors.push(format!("{qname}.{label}: missing"));
                        } else if let Ok(target) = self.read(hash)
                            && target.kind() != expected
                        {
                            errors.push(format!("{qname}.{label}: expected {}", expected.name()));
                        }
                    }
                    if self.resolve(value.parent())? != "root" {
                        errors.push(format!("{qname}.parent: expected root"));
                    }
                }
                Object::InteractionSystemRoot(value) => {
                    if self.resolve(value.parent())? != "interaction" {
                        errors.push(format!("{qname}.parent: expected interaction"));
                    }
                    for hash in value.systems() {
                        match self.read(*hash) {
                            Ok(Object::InteractionSystem(_)) => {}
                            Ok(_) => errors.push(format!("{qname}.systems: non-system member")),
                            Err(_) => errors.push(format!("{qname}.systems: dangling reference")),
                        }
                    }
                }
                Object::InteractionFlowRoot(value) => {
                    if self.resolve(value.parent())? != "interaction" {
                        errors.push(format!("{qname}.parent: expected interaction"));
                    }
                    for hash in value.directories() {
                        if !matches!(self.read(*hash), Ok(Object::InteractionFlowDirectory(_))) {
                            errors.push(format!("{qname}.directories: non-directory member"));
                        }
                    }
                    for hash in value.flows() {
                        if !matches!(self.read(*hash), Ok(Object::InteractionFlow(_))) {
                            errors.push(format!("{qname}.flows: non-flow member"));
                        }
                    }
                }
                Object::InteractionFlowDirectory(value) => {
                    let parent = self.resolve(value.parent())?;
                    directory_parents.insert(qname.clone(), parent.clone());
                    let parent_ok = self
                        .find_by_qname(&parent)
                        .ok()
                        .and_then(|hash| self.read(hash).ok())
                        .is_some_and(|object| {
                            matches!(
                                object,
                                Object::InteractionFlowRoot(_)
                                    | Object::InteractionFlowDirectory(_)
                            )
                        });
                    if !parent_ok {
                        errors.push(format!("{qname}.parent: invalid flow container"));
                    }
                    for hash in value.directories() {
                        if !matches!(self.read(*hash), Ok(Object::InteractionFlowDirectory(_))) {
                            errors.push(format!("{qname}.directories: non-directory member"));
                        }
                    }
                    for hash in value.flows() {
                        if !matches!(self.read(*hash), Ok(Object::InteractionFlow(_))) {
                            errors.push(format!("{qname}.flows: non-flow member"));
                        }
                    }
                }
                Object::InteractionSystem(value) => {
                    if self.resolve(value.parent())? != "interaction/system" {
                        errors.push(format!("{qname}.parent: expected interaction/system"));
                    }
                    if value.medium() != 1 && value.medium() != 2 {
                        errors.push(format!("{qname}.medium: must be ui or cli"));
                    }
                    if value.requirement_system().is_zero() {
                        errors.push(format!("{qname}.requirement_system: missing"));
                    } else {
                        let target = self.resolve(value.requirement_system())?;
                        match self.find_by_qname(&target) {
                            Ok(hash)
                                if matches!(self.read(hash), Ok(Object::RequirementSystem(_))) => {}
                            _ => errors.push(format!(
                                "{qname}.requirement_system: not a RequirementSystem"
                            )),
                        }
                        // The interaction system is named after the requirement system it
                        // realises (`help/interaction-system.md`); a different name is what
                        // made the one-to-one map above unreadable to the designer.
                        let requirement_name = target.rsplit('/').next().unwrap_or("");
                        if self.resolve(value.name())? != requirement_name {
                            errors.push(format!(
                                "{qname}.name: must equal the requirement system name \
                                 {requirement_name}"
                            ));
                        }
                    }
                    for hash in value.top_level() {
                        match self.read(*hash) {
                            Ok(Object::InteractionElement(element)) => {
                                let kind = element.kind();
                                let ok = match value.medium() {
                                    1 => {
                                        kind == InteractionElementKind::Page
                                            || kind == InteractionElementKind::Dialog
                                    }
                                    2 => {
                                        kind == InteractionElementKind::Command
                                            || kind == InteractionElementKind::Mode
                                    }
                                    _ => false,
                                };
                                if !ok {
                                    errors.push(format!(
                                        "{qname}.top_level: {} does not match medium",
                                        kind.as_str()
                                    ));
                                }
                            }
                            Ok(_) => errors
                                .push(format!("{qname}.top_level: object does not match medium")),
                            Err(_) => errors.push(format!("{qname}.top_level: dangling reference")),
                        }
                    }
                    if value.entry().is_zero() {
                        errors.push(format!("{qname}.entry: missing"));
                    } else {
                        // The entry is where a visitor (or `arche show`) opens this system, so
                        // it has to be an interaction object of this same system: existence
                        // alone accepted a Flow, a requirement object and another system's
                        // page, all of which `help/interaction-system.md` names as errors.
                        let entry = self.resolve(value.entry())?;
                        match self.find_by_qname(&entry) {
                            Err(_) => errors.push(format!("{qname}.entry: missing {entry}")),
                            Ok(hash) => match self.read(hash) {
                                Ok(Object::InteractionElement(element)) => {
                                    let host = interaction_system_of(&qname);
                                    let target =
                                        self.resolve(element.qname()).ok().and_then(|qname| {
                                            interaction_system_of(&qname).map(str::to_string)
                                        });
                                    match (host, target.as_deref()) {
                                        (Some(host), Some(target)) if host == target => {}
                                        (Some(host), Some(target)) => errors.push(format!(
                                            "{qname}.entry: {entry} belongs to interaction system \
                                             {target}, not {host}"
                                        )),
                                        (Some(_), None) => errors.push(format!(
                                            "{qname}.entry: {entry} is not an element of an \
                                             interaction system"
                                        )),
                                        (None, _) => {}
                                    }
                                }
                                Ok(_) => errors.push(format!(
                                    "{qname}.entry: {entry} is not an interaction element"
                                )),
                                Err(_) => errors.push(format!("{qname}.entry: missing {entry}")),
                            },
                        }
                    }
                }
                Object::InteractionElement(value) => {
                    let kind = value.kind();
                    let data = value.element_data();
                    if let Some(required) = interaction_element_required(kind.as_str()) {
                        for field in required {
                            if !data.has_field(field) {
                                errors.push(format!(
                                    "{qname}.properties.{field}: missing for kind {}",
                                    kind.as_str()
                                ));
                            }
                        }
                    }
                    if let InteractionElementData::Tooltip(tooltip) = data {
                        match self.find_by_qname(&tooltip.anchor) {
                            Err(_) => errors.push(format!(
                                "{qname}.properties.anchor: missing {}",
                                tooltip.anchor
                            )),
                            Ok(hash) => {
                                // The anchor is the element the tooltip explains, so it has
                                // to be an interaction object of this same interaction
                                // system: a qname that resolves to a requirement object (or to
                                // another system's element) left the tooltip pointing outside
                                // the space it belongs to, and the design read back from the
                                // parent/anchor pair was wrong with no diagnostic.
                                match self.read(hash) {
                                    Ok(Object::InteractionElement(_)) => {
                                        let host_system = interaction_system_of(&qname);
                                        let anchor_system =
                                            interaction_system_of(&tooltip.anchor);
                                        if host_system.is_some() && host_system != anchor_system {
                                            errors.push(format!(
                                                "{qname}.properties.anchor: {} belongs to another \
                                                 interaction system",
                                                tooltip.anchor
                                            ));
                                        }
                                    }
                                    _ => errors.push(format!(
                                        "{qname}.properties.anchor: {} is not an interaction object",
                                        tooltip.anchor
                                    )),
                                }
                            }
                        }
                    }
                    if matches!(
                        kind,
                        InteractionElementKind::Menu
                            | InteractionElementKind::Notification
                            | InteractionElementKind::Tooltip
                    ) {
                        let parent = self.resolve(value.parent())?;
                        let parent_kind = self
                            .find_by_qname(&parent)
                            .ok()
                            .and_then(|hash| self.read(hash).ok())
                            .and_then(|object| match object {
                                Object::InteractionElement(element) => Some(element.kind()),
                                _ => None,
                            });
                        if !matches!(
                            parent_kind,
                            Some(
                                InteractionElementKind::Page
                                    | InteractionElementKind::Panel
                                    | InteractionElementKind::Dialog
                            )
                        ) {
                            errors.push(format!(
                                "{qname}.parent: menu/notification/tooltip host must be a page, \
                                 panel or dialog"
                            ));
                        }
                    }
                    let allow_panel = matches!(
                        kind,
                        InteractionElementKind::Page
                            | InteractionElementKind::Panel
                            | InteractionElementKind::Dialog
                    );
                    self.check_interaction_children(
                        &qname,
                        value.children(),
                        allow_panel,
                        &mut errors,
                    );
                    if value.display_name().trim().is_empty() {
                        errors.push(format!("{qname}.display_name: must not be empty"));
                    }
                    if !kind.is_container() && !value.children().is_empty() {
                        errors.push(format!(
                            "{qname}.children: non-container kind must not have children"
                        ));
                    }
                    if value.position().trim().is_empty() {
                        errors.push(format!("{qname}.position: must not be empty"));
                    }
                    self.check_ui_mockups(&qname, value, require_ui, &mut errors);
                }
                Object::InteractionFlow(value) => {
                    let function = self.resolve(value.function())?;
                    if flow_functions
                        .insert(value.function(), qname.clone())
                        .is_some()
                    {
                        errors.push(format!("{qname}: duplicate Flow for function {function}"));
                    }
                    let function_name = function.rsplit('/').next().unwrap_or("");
                    if self.resolve(value.name())? != function_name {
                        errors.push(format!(
                            "{qname}.name: must equal function name {function_name}"
                        ));
                    }
                    if qname.rsplit('/').next().unwrap_or("") != function_name {
                        errors.push(format!(
                            "{qname}: last qname segment must equal function name"
                        ));
                    }
                    match self.find_by_qname(&function) {
                        Ok(hash)
                            if matches!(self.read(hash), Ok(Object::RequirementFunction(_))) => {}
                        _ => errors.push(format!("{qname}.function: not a RequirementFunction")),
                    }
                    if value.elements().is_empty() {
                        errors.push(format!("{qname}.elements: must not be empty"));
                    }
                    if value.description().trim().is_empty() {
                        errors.push(format!("{qname}.description: must not be empty"));
                    }
                    let mut has_element = false;
                    // The system this Flow belongs to comes from its function's
                    // requirement system, not from its own qname: a Flow is never
                    // inside an InteractionSystem, so comparing
                    // `interaction_system_of(flow qname)` answered `None` and every
                    // cross-system element passed.
                    let flow_system = requirement_system_of(&function)
                        .and_then(|system| systems_by_requirement.get(&system).cloned());
                    let mut element_systems: Vec<String> = Vec::new();
                    for hash in value.elements() {
                        match self.read(*hash) {
                            Ok(Object::InteractionElement(element)) => {
                                // The Flow and the elements it names are one design: an
                                // element of another interaction system (or a requirement
                                // object, which the `Ok(_)` arm below sees) left the Flow
                                // describing behaviour that belongs to a different system,
                                // and `arche check interaction` said nothing about it.
                                if let Ok(element_qname) = self.resolve(element.qname())
                                    && let Some(element_system) =
                                        interaction_system_of(&element_qname)
                                {
                                    element_systems.push(element_system.to_string());
                                    if let Some(flow_system) = &flow_system
                                        && flow_system.as_str() != element_system
                                    {
                                        errors.push(format!(
                                            "{qname}.elements: {element_qname} belongs to \
                                             interaction system {element_system}, not {flow_system}"
                                        ));
                                    }
                                }
                                if !element.kind().is_container() {
                                    has_element = true;
                                }
                            }
                            Ok(
                                Object::InteractionFlow(_) | Object::InteractionFlowDirectory(_),
                            ) => {
                                errors.push(format!("{qname}.elements: structural reference"));
                            }
                            // Every target of `elements` has to be an interaction object of
                            // this Flow's system. Anything else (a requirement object, a
                            // Root, an object list, ...) used to pass unmentioned here while
                            // `show --recursive` and every other consumer read it as one of
                            // this Flow's interaction objects.
                            Ok(other) => errors.push(format!(
                                "{qname}.elements: {} is a {}, not an interaction element",
                                self.resolve(other.qname())?,
                                other.kind().name()
                            )),
                            Err(_) => errors.push(format!("{qname}.elements: dangling reference")),
                        }
                    }
                    // Whatever the function says, one Flow describes one system.
                    if let Some(first) = element_systems.first()
                        && element_systems.iter().any(|system| system != first)
                    {
                        errors.push(format!(
                            "{qname}.elements: names elements of more than one interaction \
                             system ({first} and another)"
                        ));
                    }
                    if !has_element {
                        errors.push(format!("{qname}.elements: must include a basic element"));
                    }
                }
                _ => {}
            }
        }
        // A chain of flow directories that returns to one it already passed is a cycle:
        // each directory names its container with a single reference, so the walks over
        // the space would not terminate. Reachable from a pushed set alone - the record
        // structure says nothing about the shape the references make.
        for qname in directory_parents.keys() {
            let mut seen = HashSet::new();
            let mut current = qname.clone();
            loop {
                if !seen.insert(current.clone()) {
                    errors.push(format!("{qname}.parent: flow directories form a cycle"));
                    break;
                }
                match directory_parents.get(&current) {
                    Some(parent) => current = parent.clone(),
                    None => break,
                }
            }
        }
        errors.sort();
        Ok(errors)
    }

    fn check_ui_mockups(
        &self,
        qname: &str,
        element: &InteractionElement,
        require_ui: bool,
        errors: &mut Vec<String>,
    ) {
        let mockups = element.ui_mockups();
        if mockups.is_empty() {
            if require_ui && element.kind().is_ui() {
                errors.push(format!("{qname}.ui_mockups: missing"));
            }
            return;
        }
        for (index, topic) in mockups.items().iter().enumerate() {
            if topic.title().trim().is_empty() {
                errors.push(format!(
                    "{qname}.ui_mockups[{index}]: topic title must not be empty"
                ));
            }
            match topic.image() {
                Some(hash) => match self.read(hash) {
                    Ok(Object::DocumentImage(image)) => {
                        if image.media_type() != "image/png" {
                            errors.push(format!(
                                "{qname}.ui_mockups[{index}]: image must be image/png"
                            ));
                        }
                        if image.data().is_empty() {
                            errors.push(format!(
                                "{qname}.ui_mockups[{index}]: image data must not be empty"
                            ));
                        }
                    }
                    Ok(other) => errors.push(format!(
                        "{qname}.ui_mockups[{index}]: must contain a DocumentImage, got {}",
                        other.kind().name()
                    )),
                    Err(_) => errors.push(format!(
                        "{qname}.ui_mockups[{index}]: dangling image reference"
                    )),
                },
                None => errors.push(format!(
                    "{qname}.ui_mockups[{index}]: topic must contain a DocumentImage"
                )),
            }
        }
    }

    fn check_interaction_children(
        &self,
        qname: &str,
        children: &[ObjectHash],
        allow_panel: bool,
        errors: &mut Vec<String>,
    ) {
        let mut seen = HashSet::new();
        for hash in children {
            if !seen.insert(*hash) {
                errors.push(format!("{qname}.children: duplicate reference"));
            }
            match self.read(*hash) {
                Ok(Object::InteractionElement(child)) => {
                    let kind = child.kind();
                    if matches!(
                        kind,
                        InteractionElementKind::Command | InteractionElementKind::Mode
                    ) {
                        errors.push(format!(
                            "{qname}.children: {} cannot be nested",
                            kind.as_str()
                        ));
                    } else if kind == InteractionElementKind::Panel && !allow_panel {
                        errors.push(format!("{qname}.children: panel not allowed"));
                    } else if matches!(
                        kind,
                        InteractionElementKind::Page
                            | InteractionElementKind::Dialog
                            | InteractionElementKind::Menu
                            | InteractionElementKind::Notification
                            | InteractionElementKind::Tooltip
                    ) {
                        errors.push(format!(
                            "{qname}.children: {} cannot be a child",
                            kind.as_str()
                        ));
                    }
                }
                Ok(_) => errors.push(format!("{qname}.children: invalid child type")),
                Err(_) => errors.push(format!("{qname}.children: dangling reference")),
            }
        }
    }

    pub fn check_requirement_space(&self) -> Result<Vec<String>> {
        crate::requirement_check::check(self)
    }

    /// Update one string-reference field (for example `file` or `module`) and
    /// re-save the object. References to the old object are rewritten by the
    /// worktree snapshot normalizer.
    pub fn set_string_ref(&self, qname_text: &str, field: &str, target_qname: &str) -> Result<()> {
        let mut snapshot = self.editable_worktree_snapshot()?;
        let qname = self.intern(qname_text)?;
        let hash = snapshot
            .get(qname)
            .with_context(|| format!("{qname_text} not found"))?;
        let mut object = self.read(hash)?;
        let target = self.intern(target_qname)?;
        object
            .set_property(field, PropertyValue::StringRef(target))
            .map_err(|error| anyhow::anyhow!("{qname_text}.{field}: {error}"))?;
        let hash = self.save_object(&object)?;
        snapshot.insert(qname, hash);
        self.write_snapshot(SnapshotName::Worktree, &snapshot)?;
        Ok(())
    }

    /// Project non-document attributes (String, integer, bool, name/qname
    /// references and reference lists) for display. Document fields and
    /// object references are rendered separately by their field renderer.
    pub fn object_attributes(&self, object: &Object) -> Result<Vec<(String, String)>> {
        let mut attributes = Vec::new();
        for spec in object.properties() {
            if matches!(spec.name.as_str(), "qname" | "name" | "parent") {
                continue;
            }
            // Document fields are rendered separately by their field renderer.
            if doc_field_kind(object, &spec.name).is_ok() {
                continue;
            }
            let value = match object.get_property(&spec.name) {
                Ok(value) => value,
                Err(_) => continue,
            };
            let rendered = match value {
                PropertyValue::String(value) if !value.is_empty() => value,
                PropertyValue::Bool(value) => value.to_string(),
                PropertyValue::Int(value) if value != 0 => value.to_string(),
                PropertyValue::GitCommit(value) => value.to_hex(),
                PropertyValue::StringRef(value) if !value.is_zero() => self.resolve(value)?,
                PropertyValue::StringRefList(values) if !values.is_empty() => values
                    .as_slice()
                    .iter()
                    .map(|value| self.resolve(*value))
                    .collect::<Result<Vec<_>>>()?
                    .join("、"),
                PropertyValue::StringList(values) if !values.is_empty() => values.join("、"),
                PropertyValue::ObjectRef(value) if !value.is_zero() => {
                    self.resolve(self.read(value)?.qname())?
                }
                PropertyValue::ObjectRefList(values) if !values.is_empty() => values
                    .as_slice()
                    .iter()
                    .map(|value| self.resolve(self.read(*value)?.qname()))
                    .collect::<Result<Vec<String>>>()?
                    .join("、"),
                _ => continue,
            };
            attributes.push((spec.name, rendered));
        }
        Ok(attributes)
    }

    /// Replace a string-reference field with one or more qnames. Single
    /// references accept at most one target; list references accept any
    /// number, including zero to clear the list.
    pub fn set_refs(&self, qname_text: &str, field: &str, targets: &[String]) -> Result<()> {
        let mut snapshot = self.editable_worktree_snapshot()?;
        let qname = self.intern(qname_text)?;
        let hash = snapshot
            .get(qname)
            .with_context(|| format!("{qname_text} not found"))?;
        let mut object = self.read(hash)?;
        // Accept pre-rename field names for stories.
        let field = if matches!(object, Object::RequirementStory(_))
            && matches!(field, "users" | "supporting_users")
        {
            "supporters"
        } else {
            field
        };
        let kind = object
            .get_property(field)
            .map_err(|error| anyhow::anyhow!("{qname_text}.{field}: {error}"))?
            .kind();
        let value = match kind {
            ValueKind::StringRef => {
                if targets.len() > 1 {
                    bail!("{qname_text}.{field} is a single reference");
                }
                let target = match targets.first() {
                    Some(target) => self.intern(target)?,
                    None => SymbolHash::ZERO,
                };
                PropertyValue::StringRef(target)
            }
            ValueKind::StringRefList => {
                let mut values = Vec::with_capacity(targets.len());
                for target in targets {
                    values.push(self.intern(target)?);
                }
                PropertyValue::StringRefList(StringRefList(values))
            }
            other => bail!("{qname_text}.{field} is {other:?}, not a reference"),
        };
        object
            .set_property(field, value)
            .map_err(|error| anyhow::anyhow!("{qname_text}.{field}: {error}"))?;
        let hash = self.save_object(&object)?;
        snapshot.insert(qname, hash);
        self.write_snapshot(SnapshotName::Worktree, &snapshot)?;
        Ok(())
    }

    /// Set the source span of a code object from `path:start-end`.
    pub fn set_source(&self, qname_text: &str, source_text: &str) -> Result<()> {
        let span = self.parse_source_span(source_text)?;
        let mut snapshot = self.editable_worktree_snapshot()?;
        let qname = self.intern(qname_text)?;
        let hash = snapshot
            .get(qname)
            .with_context(|| format!("{qname_text} not found"))?;
        let mut object = self.read(hash)?;
        object
            .set_property("source", PropertyValue::SourceSpan(span))
            .map_err(|error| anyhow::anyhow!("{qname_text}.source: {error}"))?;
        let hash = self.save_object(&object)?;
        snapshot.insert(qname, hash);
        self.write_snapshot(SnapshotName::Worktree, &snapshot)?;
        Ok(())
    }

    /// Assign a top-level code element to exactly one system, module, or layer.
    pub fn assign_member(&self, member_qname: &str, parent_qname: &str) -> Result<()> {
        let mut snapshot = self.editable_worktree_snapshot()?;
        let member_symbol = self.intern(member_qname)?;
        let member_hash = snapshot
            .get(member_symbol)
            .with_context(|| format!("{member_qname} not found"))?;
        let member = self.read(member_hash)?;
        if !is_assignable(&member) {
            bail!("{member_qname} is not a system/module-level design element");
        }
        let parent_symbol = self.intern(parent_qname)?;
        let parent_hash = snapshot
            .get(parent_symbol)
            .with_context(|| format!("{parent_qname} not found"))?;
        let parent = self.read(parent_hash)?;
        if !matches!(
            parent,
            Object::TechnicalSystem(_) | Object::TechnicalModule(_) | Object::TechnicalLayer(_)
        ) {
            bail!("{parent_qname} is not a system, module, or layer");
        }
        self.remove_member(&mut snapshot, member_hash, parent_qname)?;
        self.append_to_list(&mut snapshot, parent_qname, "members", member_hash)?;
        self.write_snapshot(SnapshotName::Worktree, &snapshot)?;
        Ok(())
    }

    fn remove_member(
        &self,
        snapshot: &mut Snapshot,
        member: ObjectHash,
        keep_owner: &str,
    ) -> Result<()> {
        for (qname, hash) in snapshot.entries().to_vec() {
            let qname_text = self.resolve(qname)?;
            let Some(owner_qname) = qname_text.strip_suffix("/members") else {
                continue;
            };
            if owner_qname == keep_owner {
                continue;
            }
            let owner_symbol = SymbolHash::of(owner_qname);
            let Some(owner_hash) = snapshot.get(owner_symbol) else {
                continue;
            };
            let mut owner = self.read(owner_hash)?;
            if !matches!(
                owner,
                Object::TechnicalSystem(_) | Object::TechnicalModule(_) | Object::TechnicalLayer(_)
            ) {
                continue;
            }
            let mut list = match self.read(hash)? {
                Object::ObjectList(value) => value,
                _ => continue,
            };
            if !list.items.contains(&member) {
                continue;
            }
            list.items.retain(|item| *item != member);
            let list_hash = self.save_object(&Object::ObjectList(list))?;
            snapshot.insert(qname, list_hash);
            set_object_list_field(&mut owner, "members", list_hash)?;
            let owner_hash = self.save_object(&owner)?;
            snapshot.insert(owner_symbol, owner_hash);
        }
        Ok(())
    }

    fn list_has_items(&self, hash: ObjectHash) -> Result<bool> {
        if hash.is_zero() {
            return Ok(false);
        }
        Ok(match self.read(hash)? {
            Object::ObjectList(value) => !value.items.is_empty(),
            _ => false,
        })
    }

    fn membership_lists(&self, snapshot: &Snapshot) -> Result<Vec<(String, Vec<ObjectHash>)>> {
        let mut lists = Vec::new();
        for (qname, hash) in snapshot.entries() {
            let object = self.read(*hash)?;
            if !matches!(
                object,
                Object::TechnicalSystem(_) | Object::TechnicalModule(_) | Object::TechnicalLayer(_)
            ) {
                continue;
            }
            let members = object_list_field(&object, "members")?;
            let items = if members.is_zero() {
                Vec::new()
            } else {
                match self.read(members)? {
                    Object::ObjectList(value) => value.items,
                    other => bail!(
                        "{} members is {}",
                        self.resolve(*qname)?,
                        other.kind().name()
                    ),
                }
            };
            lists.push((self.resolve(*qname)?, items));
        }
        Ok(lists)
    }

    /// Systems, modules, layers and their direct members.
    pub fn structure_list(&self) -> Result<Vec<(String, Vec<String>)>> {
        let snapshot = self.worktree_snapshot()?;
        let mut out = Vec::new();
        for (owner, items) in self.membership_lists(&snapshot)? {
            let mut names = Vec::new();
            for item in items {
                names.push(self.resolve(self.read(item)?.qname())?);
            }
            names.sort();
            out.push((owner, names));
        }
        out.sort_by(|left, right| left.0.cmp(&right.0));
        Ok(out)
    }

    /// Top-level code elements that are not assigned to any system or module.
    pub fn unassigned_members(&self) -> Result<Vec<String>> {
        let snapshot = self.worktree_snapshot()?;
        let assigned = self
            .membership_lists(&snapshot)?
            .into_iter()
            .flat_map(|(_, items)| items)
            .collect::<HashSet<_>>();
        let mut out = Vec::new();
        for (qname, hash) in snapshot.entries() {
            let object = self.read(*hash)?;
            if is_assignable(&object) && !assigned.contains(hash) {
                out.push(self.resolve(*qname)?);
            }
        }
        out.sort();
        Ok(out)
    }

    /// Validate that every top-level code element has exactly one owner and
    /// that every membership list points at an existing object.
    pub fn membership_check(&self) -> Result<Vec<String>> {
        let snapshot = self.worktree_snapshot()?;
        let lists = self.membership_lists(&snapshot)?;
        let mut counts: HashMap<ObjectHash, usize> = HashMap::new();
        let mut errors = Vec::new();
        for (owner, items) in &lists {
            if items.is_empty() {
                let owner_hash = snapshot
                    .get(SymbolHash::of(owner))
                    .with_context(|| format!("{owner} not found"))?;
                let has_children = match self.read(owner_hash)? {
                    Object::TechnicalSystem(value) => {
                        self.list_has_items(value.modules)? || self.list_has_items(value.layers)?
                    }
                    _ => false,
                };
                if !has_children {
                    errors.push(format!("{owner}: has no members"));
                }
            }
            for item in items {
                *counts.entry(*item).or_default() += 1;
                if self.read(*item).is_err() {
                    errors.push(format!("{owner}: member {} is missing", item.to_hex()));
                }
            }
        }
        for (qname, hash) in snapshot.entries() {
            let object = self.read(*hash)?;
            if !is_assignable(&object) {
                continue;
            }
            let qname = self.resolve(*qname)?;
            match counts.get(hash).copied().unwrap_or(0) {
                0 => errors.push(format!("{qname}: not assigned to a system or module")),
                n if n > 1 => errors.push(format!("{qname}: assigned to {n} owners")),
                _ => {}
            }
        }
        errors.sort();
        Ok(errors)
    }

    /// Report design objects that carry no document fields at all.
    pub fn doc_check(&self) -> Result<Vec<String>> {
        let snapshot = self.worktree_snapshot()?;
        let mut errors = Vec::new();
        for (qname, hash) in snapshot.entries() {
            let object = self.read(*hash)?;
            if !requires_design(&object) {
                continue;
            }
            if matches!(object, Object::TechnicalMethod(_)) {
                let parent = object.parent();
                if let Some(parent_hash) = snapshot.get(parent)
                    && matches!(self.read(parent_hash)?, Object::TechnicalPart(_))
                {
                    continue;
                }
            }
            if doc_fields(&object)
                .iter()
                .all(|(_, value)| value.is_empty())
            {
                errors.push(format!("{}: missing design fields", self.resolve(*qname)?));
            }
        }
        errors.sort();
        Ok(errors)
    }

    pub fn show_qname(&self, qname: &str) -> Result<(ObjectHash, Object)> {
        let hash = self.find_by_qname(qname)?;
        let object = self.read(hash)?;
        Ok((hash, object))
    }

    fn ensure_interaction_root(&self) -> Result<()> {
        let root_qname = self.intern("root")?;
        // Opening a repository must not queue for the worktree lock only to find
        // the skeleton already in place, which is what every checkout written by
        // this version has.
        if self.interaction_root_present(root_qname)? {
            return Ok(());
        }
        // The skeleton is missing: the edit makes the root, the interaction root
        // and its two lists one publish, so no other writer can see the root
        // pointing at an interaction space that is not there yet.
        let mut snapshot = self.editable_worktree_snapshot()?;
        let Some(root_hash) = snapshot.get(root_qname) else {
            return Ok(());
        };
        let Object::Root(mut root) = self.read(root_hash)? else {
            return Ok(());
        };
        if !root.interaction.is_zero() {
            // Another writer added the skeleton while this one waited for the lock.
            return Ok(());
        }
        let skeleton = self.interaction_skeleton(root_qname)?;
        root.interaction = skeleton.interaction_hash;
        let root_hash = self.save_object(&Object::Root(root))?;
        snapshot.insert(skeleton.system_qname, skeleton.system_hash);
        snapshot.insert(skeleton.flow_qname, skeleton.flow_hash);
        snapshot.insert(skeleton.interaction_qname, skeleton.interaction_hash);
        snapshot.insert(root_qname, root_hash);
        self.write_snapshot(SnapshotName::Worktree, &snapshot)?;
        Ok(())
    }

    /// Whether the worktree root already points at an interaction root, read
    /// without taking the worktree's publish lock.
    fn interaction_root_present(&self, root_qname: SymbolHash) -> Result<bool> {
        let Some(root_hash) = self.worktree_snapshot()?.get(root_qname) else {
            return Ok(false);
        };
        Ok(match self.read(root_hash)? {
            Object::Root(root) => !root.interaction.is_zero(),
            _ => false,
        })
    }

    /// Add the interaction space skeleton to `branch` as a new commit.
    ///
    /// Repositories created before the interaction space existed only get the
    /// roots injected into their worktree by [`Self::open`]. Branch readers
    /// (the console, clones) never see those, so this writes the same roots
    /// into a real commit. Returns the new commit, or `None` when the branch
    /// already has the skeleton or does not exist.
    pub fn ensure_interaction_skeleton_commit(
        &self,
        branch: &str,
        author: &str,
    ) -> Result<Option<CommitHash>> {
        // The skeleton objects are saved before the commit that lists them, which
        // is the only thing that makes them reachable.
        let _write = self.write_guard()?;
        let branch_ref = format!("refs/heads/{branch}");
        let Some(current) = self.ref_hash(&branch_ref)? else {
            return Ok(None);
        };
        let commit = self.read_commit(current)?;
        let root_qname = self.intern("root")?;
        let Some(root_hash) = commit
            .objects
            .iter()
            .find(|(qname, _)| *qname == root_qname)
            .map(|(_, hash)| *hash)
        else {
            return Ok(None);
        };
        let Object::Root(mut root) = self.read(root_hash)? else {
            return Ok(None);
        };
        if !root.interaction.is_zero() {
            return Ok(None);
        }
        let skeleton = self.interaction_skeleton(root_qname)?;
        root.interaction = skeleton.interaction_hash;
        let root_hash = self.save_object(&Object::Root(root))?;
        let mut snapshot = Snapshot::from_entries(commit.objects.clone());
        snapshot.insert(skeleton.system_qname, skeleton.system_hash);
        snapshot.insert(skeleton.flow_qname, skeleton.flow_hash);
        snapshot.insert(skeleton.interaction_qname, skeleton.interaction_hash);
        snapshot.insert(root_qname, root_hash);
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_secs() as i64)
            .unwrap_or_default();
        let new_commit = Commit {
            parent: Some(current),
            root: root_hash,
            message: "Add interaction space skeleton".to_owned(),
            author: author.to_owned(),
            timestamp,
            objects: snapshot.entries().to_vec(),
        };
        let new_hash = self.commits.write(&new_commit)?;
        self.update_ref_checked(&branch_ref, Some(current), new_hash, false)?;
        Ok(Some(new_hash))
    }

    fn interaction_skeleton(&self, root_qname: SymbolHash) -> Result<InteractionSkeleton> {
        let interaction_qname = self.intern("interaction")?;
        let system_qname = self.intern("interaction/system")?;
        let flow_qname = self.intern("interaction/flow")?;
        let system_hash =
            self.save_object(&Object::InteractionSystemRoot(InteractionSystemRoot {
                qname: system_qname,
                name: self.intern("system")?,
                parent: interaction_qname,
                systems: Vec::new(),
            }))?;
        let flow_hash = self.save_object(&Object::InteractionFlowRoot(InteractionFlowRoot {
            qname: flow_qname,
            name: self.intern("flow")?,
            parent: interaction_qname,
            directories: Vec::new(),
            flows: Vec::new(),
        }))?;
        let interaction_hash = self.save_object(&Object::InteractionRoot(InteractionRoot {
            qname: interaction_qname,
            name: interaction_qname,
            parent: root_qname,
            system: system_hash,
            flow: flow_hash,
        }))?;
        Ok(InteractionSkeleton {
            system_qname,
            system_hash,
            flow_qname,
            flow_hash,
            interaction_qname,
            interaction_hash,
        })
    }

    pub(crate) fn bootstrap(&self) -> Result<()> {
        // The whole initial skeleton is saved object by object and committed at
        // the end, so a collection pass must not see the repository in between.
        let _write = self.write_guard()?;
        let mut config = String::from("format = 2\n");
        if let Some(source_url) = &self.source_url {
            config.push_str(&format!("source={source_url}\n"));
        }
        if let Some(remote_url) = &self.remote_url {
            config.push_str(&format!("remote={remote_url}\n"));
        }
        write_atomic(&self.dir.join("config"), config.as_bytes(), &self.tmp)
            .with_context(|| "write Arche config")?;
        write_head_file(&self.dir, &format!("ref: refs/heads/{DEFAULT_BRANCH}\n"))
            .with_context(|| "write HEAD")?;

        let technical_name = self.intern("technical")?;
        let requirements_name = self.intern("requirement")?;
        let concepts_name = self.intern("concept")?;
        let root_name = self.intern("root")?;

        let (technical_systems, technical_systems_hash) =
            self.create_list("technical/system", technical_name)?;
        let (technical_files, technical_files_hash) =
            self.create_list("technical/file", technical_name)?;
        let (technical_directories, technical_directories_hash) =
            self.create_list("technical/directory", technical_name)?;
        let (technical_namespaces, technical_namespaces_hash) =
            self.create_list("technical/namespace", technical_name)?;
        let technical = Object::TechnicalRoot(TechnicalRoot {
            qname: technical_name,
            name: technical_name,
            parent: root_name,
            file: technical_files_hash,
            directory: technical_directories_hash,
            namespace: technical_namespaces_hash,
            system: technical_systems_hash,
        });
        let _ = (
            technical_systems,
            technical_files,
            technical_directories,
            technical_namespaces,
        );
        let technical_hash = self.save_object(&technical)?;

        let (requirement_users, requirement_users_hash) =
            self.create_list("requirement/user", requirements_name)?;
        let (requirement_stories, requirement_stories_hash) =
            self.create_list("requirement/story", requirements_name)?;
        let (requirement_systems, requirement_systems_hash) =
            self.create_list("requirement/system", requirements_name)?;
        let requirement = Object::RequirementRoot(RequirementRoot {
            qname: requirements_name,
            name: requirements_name,
            parent: root_name,
            user: requirement_users_hash,
            story: requirement_stories_hash,
            system: requirement_systems_hash,
        });
        let _ = (requirement_users, requirement_stories, requirement_systems);
        let requirements_hash = self.save_object(&requirement)?;

        let concepts_domain = self.intern("concept/domain")?;
        let concepts_requirements = self.intern("concept/requirement")?;
        let concepts_technical = self.intern("concept/technical")?;
        let (_, domain_directories_hash) =
            self.create_list("concept/domain/directories", concepts_domain)?;
        let (_, domain_concepts_hash) =
            self.create_list("concept/domain/concepts", concepts_domain)?;
        let domain = Object::ConceptDirectory(ConceptDirectory {
            qname: concepts_domain,
            name: self.intern("domain")?,
            parent: concepts_name,
            directories: domain_directories_hash,
            concepts: domain_concepts_hash,
        });
        let domain_hash = self.save_object(&domain)?;
        let (_, requirement_directories_hash) =
            self.create_list("concept/requirement/directories", concepts_requirements)?;
        let (_, requirement_concepts_hash) =
            self.create_list("concept/requirement/concepts", concepts_requirements)?;
        let requirement_concepts = Object::ConceptDirectory(ConceptDirectory {
            qname: concepts_requirements,
            name: self.intern("requirement")?,
            parent: concepts_name,
            directories: requirement_directories_hash,
            concepts: requirement_concepts_hash,
        });
        let requirements_concepts_hash = self.save_object(&requirement_concepts)?;
        let (_, technical_directories_hash) =
            self.create_list("concept/technical/directories", concepts_technical)?;
        let (_, technical_concepts_hash) =
            self.create_list("concept/technical/concepts", concepts_technical)?;
        let technical_concepts = Object::ConceptDirectory(ConceptDirectory {
            qname: concepts_technical,
            name: self.intern("technical")?,
            parent: concepts_name,
            directories: technical_directories_hash,
            concepts: technical_concepts_hash,
        });
        let technical_concepts_hash = self.save_object(&technical_concepts)?;
        let (_, concept_directories_hash) = self.create_list_with_items(
            "concept/directories",
            concepts_name,
            vec![
                domain_hash,
                requirements_concepts_hash,
                technical_concepts_hash,
            ],
        )?;
        let (_, concept_concepts_hash) = self.create_list("concept/concepts", concepts_name)?;
        let concept = Object::ConceptDirectory(ConceptDirectory {
            qname: concepts_name,
            name: concepts_name,
            parent: root_name,
            directories: concept_directories_hash,
            concepts: concept_concepts_hash,
        });
        let concepts_hash = self.save_object(&concept)?;

        self.bootstrap_project(root_name)?;

        let interaction_name = self.intern("interaction")?;
        let interaction_system_root_name = self.intern("interaction/system")?;
        let interaction_flow_root_name = self.intern("interaction/flow")?;
        let interaction_system_root = Object::InteractionSystemRoot(InteractionSystemRoot {
            qname: interaction_system_root_name,
            name: self.intern("system")?,
            parent: interaction_name,
            systems: Vec::new(),
        });
        let interaction_system_root_hash = self.save_object(&interaction_system_root)?;
        let interaction_flow_root = Object::InteractionFlowRoot(InteractionFlowRoot {
            qname: interaction_flow_root_name,
            name: self.intern("flow")?,
            parent: interaction_name,
            directories: Vec::new(),
            flows: Vec::new(),
        });
        let interaction_flow_root_hash = self.save_object(&interaction_flow_root)?;
        let interaction = Object::InteractionRoot(InteractionRoot {
            qname: interaction_name,
            name: interaction_name,
            parent: root_name,
            system: interaction_system_root_hash,
            flow: interaction_flow_root_hash,
        });
        let interaction_hash = self.save_object(&interaction)?;

        let root = Object::Root(Root {
            qname: root_name,
            name: root_name,
            source_commit: GitCommit::ZERO,
            technical: technical_hash,
            requirement: requirements_hash,
            concept: concepts_hash,
            interaction: interaction_hash,
        });
        let root_hash = self.save_object(&root)?;
        let snapshot = self.snapshot_from_store()?;
        self.commit(None, root_hash, "init".to_owned(), "arche", &snapshot)?;
        self.write_snapshot(SnapshotName::Index, &snapshot)?;
        self.write_snapshot(SnapshotName::Worktree, &snapshot)?;
        Ok(())
    }

    fn bootstrap_project(&self, root_name: SymbolHash) -> Result<()> {
        let project_name = self.intern("project")?;
        let project_document_qname = self.intern("project/document")?;
        let document_qname = "project/document/document";

        let positioning = self.bootstrap_doc_topic(
            document_qname,
            "positioning",
            "定位",
            vec![
                self.bootstrap_doc_topic(
                    "project/document/document/positioning/body",
                    "what_is",
                    "是什么",
                    vec![self.bootstrap_doc_text(
                        "project/document/document/positioning/body/what_is/body",
                        "text",
                        "",
                    )?],
                )?,
                self.bootstrap_doc_topic(
                    "project/document/document/positioning/body",
                    "what_is_not",
                    "不是什么",
                    vec![self.bootstrap_doc_list(
                        "project/document/document/positioning/body/what_is_not/body",
                        "list",
                    )?],
                )?,
            ],
        )?;
        let background = self.bootstrap_doc_topic(
            document_qname,
            "background",
            "背景",
            vec![
                self.bootstrap_doc_topic(
                    "project/document/document/background/body",
                    "context",
                    "现状",
                    vec![self.bootstrap_doc_text(
                        "project/document/document/background/body/context/body",
                        "text",
                        "",
                    )?],
                )?,
                self.bootstrap_doc_topic(
                    "project/document/document/background/body",
                    "problems",
                    "问题",
                    vec![self.bootstrap_doc_list(
                        "project/document/document/background/body/problems/body",
                        "list",
                    )?],
                )?,
            ],
        )?;
        let goals = self.bootstrap_doc_topic(
            document_qname,
            "goals",
            "目标",
            vec![self.bootstrap_doc_list("project/document/document/goals/body", "list")?],
        )?;
        let non_goals = self.bootstrap_doc_topic(
            document_qname,
            "non_goals",
            "非目标",
            vec![self.bootstrap_doc_list("project/document/document/non_goals/body", "list")?],
        )?;
        let phasing_plan = self.bootstrap_doc_topic(
            document_qname,
            "phasing_plan",
            "分期计划",
            vec![self.bootstrap_doc_list("project/document/document/phasing_plan/body", "list")?],
        )?;
        let constraints = self.bootstrap_doc_topic(
            document_qname,
            "constraints",
            "约束",
            vec![self.bootstrap_doc_list("project/document/document/constraints/body", "list")?],
        )?;
        let risks = self.bootstrap_doc_topic(
            document_qname,
            "risks",
            "风险",
            vec![self.bootstrap_doc_list("project/document/document/risks/body", "list")?],
        )?;

        let document = Object::new_document_paragraph_list(
            self.intern(document_qname)?,
            self.intern("document")?,
            project_document_qname,
            vec![
                positioning,
                background,
                goals,
                non_goals,
                phasing_plan,
                constraints,
                risks,
            ],
        );
        let document_hash = self.save_object(&document)?;
        let project_document = Object::new_project_document(
            project_document_qname,
            self.intern("项目说明书")?,
            project_name,
            document_hash,
        );
        let project_document_hash = self.save_object(&project_document)?;
        let project = Object::new_project_root(
            project_name,
            self.intern("项目空间")?,
            root_name,
            project_document_hash,
        );
        self.save_object(&project)?;
        Ok(())
    }

    fn bootstrap_doc_topic(
        &self,
        parent_qname: &str,
        name: &str,
        title: &str,
        body_items: Vec<ObjectHash>,
    ) -> Result<ObjectHash> {
        let topic_qname_text = format!("{parent_qname}/{name}");
        let topic_qname = self.intern(&topic_qname_text)?;
        let body_qname = self.intern(&format!("{topic_qname_text}/body"))?;
        let body = Object::new_document_paragraph_list(
            body_qname,
            self.intern("body")?,
            topic_qname,
            body_items,
        );
        let body_hash = self.save_object(&body)?;
        let topic = Object::new_document_topic(
            self,
            parent_qname,
            Some(name),
            title.to_owned(),
            body_hash,
        )?;
        self.save_object(&topic)
    }

    fn bootstrap_doc_text(
        &self,
        parent_qname: &str,
        name: &str,
        content: &str,
    ) -> Result<ObjectHash> {
        let text = Object::new_document_text(self, parent_qname, Some(name), content.to_owned())?;
        self.save_object(&text)
    }

    fn bootstrap_doc_list(&self, parent_qname: &str, name: &str) -> Result<ObjectHash> {
        let qname = self.intern(&format!("{parent_qname}/{name}"))?;
        let list = Object::new_document_list(
            qname,
            self.intern(name)?,
            self.intern(parent_qname)?,
            Vec::new(),
        );
        self.save_object(&list)
    }

    fn snapshot_from_store(&self) -> Result<Snapshot> {
        let mut snapshot = Snapshot::default();
        for (hash, object) in self.objects.all(self)? {
            snapshot.insert(object.qname(), hash);
        }
        Ok(snapshot)
    }

    fn create_list(
        &self,
        qname_text: &str,
        owner_text: SymbolHash,
    ) -> Result<(SymbolHash, ObjectHash)> {
        self.create_list_with_items(qname_text, owner_text, Vec::new())
    }

    fn create_list_with_items(
        &self,
        qname_text: &str,
        owner_text: SymbolHash,
        items: Vec<ObjectHash>,
    ) -> Result<(SymbolHash, ObjectHash)> {
        let qname = self.intern(qname_text)?;
        let name = self.intern(qname_text.rsplit('/').next().unwrap_or(qname_text))?;
        let object = Object::ObjectList(ObjectList {
            qname,
            name,
            parent: owner_text,
            items,
        });
        let hash = self.save_object(&object)?;
        Ok((qname, hash))
    }

    pub fn add_all(&self) -> Result<()> {
        let snapshot = self.worktree_snapshot()?;
        // The index is replaced by the worktree table as a whole, not edited.
        self.write_snapshot(SnapshotName::Index, snapshot.as_ref())
    }

    pub fn add(&self, qnames: &[String]) -> Result<()> {
        if qnames.is_empty() {
            return self.add_all();
        }
        let worktree = self.worktree_snapshot()?;
        let mut index = self.editable_index_snapshot()?;
        for qname in qnames {
            let qname = SymbolHash::of(qname);
            match worktree.get(qname) {
                Some(hash) => index.insert(qname, hash),
                None => {
                    index.remove(qname);
                }
            }
        }
        self.write_snapshot(SnapshotName::Index, &index)
    }

    pub fn unstage(&self, qnames: &[String]) -> Result<()> {
        let head = self.head_snapshot()?;
        if qnames.is_empty() {
            return self.write_snapshot(SnapshotName::Index, &head);
        }
        let mut index = self.editable_index_snapshot()?;
        for qname in qnames {
            let qname = SymbolHash::of(qname);
            match head.get(qname) {
                Some(hash) => index.insert(qname, hash),
                None => {
                    index.remove(qname);
                }
            }
        }
        self.write_snapshot(SnapshotName::Index, &index)
    }

    /// Restore the given qnames, from the index, and - with `hard` - in the worktree too.
    ///
    /// `arche reset --hard <qname>` used to accept the flag and then run `unstage` only: the
    /// exit code said the worktree was back at HEAD while `status --porcelain` still listed
    /// the qname, and the next `checkout` then failed on "local changes".
    pub fn reset_paths(&self, qnames: &[String], hard: bool) -> Result<()> {
        self.unstage(qnames)?;
        if !hard || qnames.is_empty() {
            return Ok(());
        }
        let index = self.index_snapshot()?;
        let mut worktree = self.editable_worktree_snapshot()?;
        for qname in qnames {
            let qname = SymbolHash::of(qname);
            match index.get(qname) {
                Some(hash) => worktree.insert(qname, hash),
                None => {
                    worktree.remove(qname);
                }
            }
        }
        self.write_snapshot(SnapshotName::Worktree, &worktree)
    }

    pub fn remove_objects(&self, qnames: &[String], force: bool, recursive: bool) -> Result<()> {
        let mut snapshot = self.editable_worktree_snapshot()?;
        let mut targets = BTreeSet::new();
        for qname in qnames {
            if matches!(
                qname.as_str(),
                "root" | "technical" | "requirement" | "concept"
            ) {
                bail!("root object {qname} cannot be removed");
            }
            let symbol = self.intern(qname)?;
            if snapshot.get(symbol).is_none() {
                bail!("object {qname} not found");
            }
            targets.insert(symbol);
        }

        let mut children: BTreeMap<SymbolHash, Vec<SymbolHash>> = BTreeMap::new();
        for (qname, hash) in snapshot.entries() {
            let parent = self.read(*hash)?.parent();
            if !parent.is_zero() {
                children.entry(parent).or_default().push(*qname);
            }
        }
        if recursive {
            let mut queue = targets.iter().copied().collect::<Vec<_>>();
            while let Some(qname) = queue.pop() {
                for child in children.get(&qname).cloned().unwrap_or_default() {
                    if targets.insert(child) {
                        queue.push(child);
                    }
                }
            }
        } else {
            for qname in &targets {
                if children.contains_key(qname) {
                    bail!(
                        "object {} has children; use --recursive",
                        self.resolve(*qname)?
                    );
                }
            }
        }

        let target_hashes = targets
            .iter()
            .filter_map(|qname| snapshot.get(*qname))
            .collect::<HashSet<_>>();

        let mut referrers = Vec::new();
        let mut containers = Vec::new();
        for (qname, hash) in snapshot.entries() {
            if targets.contains(qname) {
                continue;
            }
            let object = self.read(*hash)?;
            if object
                .references()
                .iter()
                .any(|reference| target_hashes.contains(reference))
            {
                match &object {
                    Object::ObjectList(_)
                    | Object::DocumentList(_)
                    | Object::DocumentParagraphList(_) => containers.push((*qname, object)),
                    _ => referrers.push((*qname, object)),
                }
            }
        }
        if !referrers.is_empty() && !force {
            let names = referrers
                .iter()
                .map(|(qname, _)| self.resolve(*qname))
                .collect::<Result<Vec<_>>>()?;
            bail!("objects are still referenced by: {}", names.join(", "));
        }
        for (qname, mut object) in referrers.into_iter().chain(containers) {
            for reference in target_hashes.iter().copied() {
                object.replace_reference(reference, ObjectHash::ZERO);
            }
            clean_zero_items(&mut object);
            let hash = self.save_object(&object)?;
            snapshot.insert(qname, hash);
        }

        for qname in targets {
            snapshot.remove(qname);
        }
        self.write_snapshot(SnapshotName::Worktree, &snapshot)?;
        Ok(())
    }

    pub fn reset(&self, hard: bool) -> Result<()> {
        let head = self.head_snapshot()?;
        self.write_snapshot(SnapshotName::Index, &head)?;
        if hard {
            self.write_snapshot(SnapshotName::Worktree, &head)?;
        }
        Ok(())
    }

    pub fn commit_index(&self, message: &str, allow_empty: bool) -> Result<CommitHash> {
        self.commit_index_as(message, allow_empty, "arche")
    }

    pub fn commit_index_as(
        &self,
        message: &str,
        allow_empty: bool,
        author: &str,
    ) -> Result<CommitHash> {
        let head = self.head()?;
        let head_snapshot = Snapshot::from_entries(head.objects.clone());
        let mut index = self.editable_index_snapshot()?;
        if *index == head_snapshot && !allow_empty {
            bail!("nothing to commit");
        }
        let qname = SymbolHash::of;
        let technical = index
            .get(qname("technical"))
            .context("missing technical root")?;
        let requirement = index
            .get(qname("requirement"))
            .context("missing requirement root")?;
        let concept = index
            .get(qname("concept"))
            .context("missing concept root")?;
        let interaction = index
            .get(qname("interaction"))
            .context("missing interaction root")?;
        let source_commit = match self
            .worktree_snapshot()?
            .get(qname("root"))
            .and_then(|hash| self.read(hash).ok())
        {
            Some(Object::Root(value)) => value.source_commit,
            _ => match self.read(head.root)? {
                Object::Root(value) => value.source_commit,
                _ => GitCommit::ZERO,
            },
        };
        let root = Object::Root(Root {
            qname: qname("root"),
            name: qname("root"),
            source_commit,
            technical,
            requirement,
            concept,
            interaction,
        });
        let root_hash = self.save_object(&root)?;
        index.insert(qname("root"), root_hash);
        let commit = self.commit(
            Some(self.head_commit()?),
            root_hash,
            message.to_owned(),
            author,
            &index,
        )?;
        self.write_snapshot(SnapshotName::Index, &index)?;
        let mut worktree = self.editable_worktree_snapshot()?;
        worktree.insert(qname("root"), root_hash);
        self.write_snapshot(SnapshotName::Worktree, &worktree)?;
        Ok(commit)
    }

    fn commit(
        &self,
        parent: Option<CommitHash>,
        root: ObjectHash,
        message: String,
        author: &str,
        objects: &Snapshot,
    ) -> Result<CommitHash> {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_secs() as i64)
            .unwrap_or_default();
        let commit = Commit {
            parent,
            root,
            message,
            author: author.to_owned(),
            timestamp,
            objects: objects.entries().to_vec(),
        };
        let hash = self.commits.write(&commit)?;
        // The branch moves under `refs.lock`, the same lock a push compares `expected` under:
        // a commit that wrote its ref outside it could land between that comparison and its
        // write, and the push would then publish the value it computed over the commit,
        // silently dropping it.
        let _lock = self.lock_refs()?;
        let branch = self.current_branch()?;
        self.write_ref(&format!("refs/heads/{branch}"), hash)?;
        Ok(hash)
    }

    fn write_ref(&self, name: &str, hash: CommitHash) -> Result<()> {
        let path = self.dir.join(name);
        write_atomic(&path, format!("{}\n", hash.to_hex()).as_bytes(), &self.tmp)
    }
}

/// Remove a ref transaction journal, tolerating one that is already gone.
///
/// The caller holds `refs.lock`, so this is not a race with another process: a
/// journal that is missing here was removed outside Arche, and recovery has
/// already applied what it held.
fn remove_journal(journal: &Path) -> Result<()> {
    match fs::remove_file(journal) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn run_git(mut command: Command, label: &str) -> Result<()> {
    let output = command.output().with_context(|| format!("run {label}"))?;
    if !output.status.success() {
        bail!(
            "{label} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

fn validate_concept_path(path: &str, _directory: bool) -> Result<()> {
    let segments: Vec<&str> = path.split('/').collect();
    if segments.len() < 3 || segments[0] != "concept" {
        bail!("concept path must be concept/<domain|requirement|technical>/...");
    }
    if !matches!(segments[1], "domain" | "requirement" | "technical") {
        bail!(
            "concept path must be under concept/domain, concept/requirement, or concept/technical"
        );
    }
    if segments.iter().any(|segment| segment.is_empty()) {
        bail!("concept path contains an empty segment");
    }
    Ok(())
}

fn object_file(object: &Object) -> Option<SymbolHash> {
    let file = match object {
        Object::TechnicalClass(value) => value.file().get(),
        Object::TechnicalStruct(value) => value.file().get(),
        Object::TechnicalEnum(value) => value.file().get(),
        Object::TechnicalInterface(value) => value.file().get(),
        Object::TechnicalFunction(value) => value.file().get(),
        Object::TechnicalMixin(value) => value.file().get(),
        _ => return None,
    };
    (!file.is_zero()).then_some(file)
}

fn object_source_path(object: &Object) -> Option<SymbolHash> {
    let path = match object {
        Object::TechnicalDirectory(value) => value.source().path,
        Object::TechnicalFile(value) => value.source().path,
        Object::TechnicalClass(value) => value.source().path,
        Object::TechnicalStruct(value) => value.source().path,
        Object::TechnicalEnum(value) => value.source().path,
        Object::TechnicalInterface(value) => value.source().path,
        Object::TechnicalMethod(value) => value.source().path,
        Object::TechnicalFunction(value) => value.source().path,
        Object::TechnicalMixin(value) => value.source().path,
        Object::TechnicalPart(value) => value.source().path,
        Object::TechnicalVariable(value) => value.source().path,
        Object::TechnicalConstant(value) => value.source().path,
        Object::TechnicalMember(value) => value.source().path,
        Object::TechnicalEnumValue(value) => value.source().path,
        Object::TechnicalArgument(value) => value.source().path,
        Object::TechnicalReturnValue(value) => value.source().path,
        _ => return None,
    };
    (!path.is_zero()).then_some(path)
}

fn parent_path(path: &str) -> Option<&str> {
    path.rsplit_once('/').map(|(parent, _)| parent)
}

fn parse_git_commit(text: &str) -> Result<GitCommit> {
    if !text.len().is_multiple_of(2) || !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        bail!("invalid git commit {text}");
    }
    let raw = (0..text.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&text[index..index + 2], 16))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if raw.len() != 20 && raw.len() != 32 {
        bail!("git commit {text} must be a SHA-1 or SHA-256 object id");
    }
    let mut bytes = [0u8; 32];
    bytes[..raw.len()].copy_from_slice(&raw);
    Ok(GitCommit(Hash32::from_bytes(bytes)))
}

fn git_commit_hex(commit: GitCommit) -> String {
    let bytes = commit.0.as_bytes();
    let length = if bytes[20..].iter().all(|byte| *byte == 0) {
        20
    } else {
        32
    };
    let mut text = String::with_capacity(length * 2);
    for byte in &bytes[..length] {
        text.push_str(&format!("{byte:02x}"));
    }
    text
}

fn inline_texts(value: &Value) -> Result<Vec<String>> {
    match value {
        Value::Null => Ok(Vec::new()),
        Value::String(text) => Ok(vec![text.clone()]),
        Value::Array(items) => items.iter().map(document_text).collect(),
        Value::Object(map) => {
            if let Some(items) = map.get("items").and_then(Value::as_array) {
                items.iter().map(document_text).collect()
            } else {
                Ok(vec![document_text(value)?])
            }
        }
        _ => bail!("list field requires a string or an array"),
    }
}

fn inline_paragraphs(value: &Value) -> Result<ParagraphList> {
    Ok(ParagraphList::new(inline_texts(value)?))
}

fn inline_topics(repo: &Repository, value: &Value) -> Result<TopicList> {
    let items = match value {
        Value::Null => Vec::new(),
        Value::Array(items) => items.clone(),
        Value::Object(map) => map
            .get("items")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_else(|| vec![value.clone()]),
        other => vec![other.clone()],
    };
    let mut topics = Vec::new();
    for item in items {
        if let Some(text) = item.as_str() {
            topics.push(Topic::new(text.to_owned(), ParagraphList::default()));
            continue;
        }
        // An item that names a `title` is a topic even without the explicit `"type"`
        // tag: the shape the documentation uses for an inline topic list is
        // `{title, body}`, and reading it as a document block made every topic written
        // that way fail with "document block has no text". The tag stays supported so a
        // mixed list keeps its meaning.
        let is_topic = match item.get("type").and_then(Value::as_str) {
            Some("topic") => true,
            Some(_) => false,
            None => item.get("title").is_some(),
        };
        match item.get("type").and_then(Value::as_str) {
            _ if is_topic => {
                let title = document_text(item.get("title").unwrap_or(&Value::Null))?;
                let (body, body_image) =
                    inline_topic_body(repo, item.get("body").unwrap_or(&Value::Null))?;
                let image = match item.get("image").and_then(Value::as_str) {
                    Some(qname) => Some(repo.find_by_qname(qname)?),
                    None => body_image,
                };
                topics.push(match image {
                    Some(image) => Topic::with_image(title, body, image),
                    None => Topic::new(title, body),
                });
            }
            Some("image") | Some("DocumentImage") => {
                if let Some(image) = item.get("qname").and_then(Value::as_str) {
                    let image = repo.find_by_qname(image)?;
                    topics.push(Topic::with_image(
                        "图像".to_owned(),
                        ParagraphList::default(),
                        image,
                    ));
                }
            }
            _ => topics.push(Topic::new(document_text(&item)?, ParagraphList::default())),
        }
    }
    Ok(TopicList::new(topics))
}

fn inline_topic_body(
    repo: &Repository,
    value: &Value,
) -> Result<(ParagraphList, Option<ObjectHash>)> {
    if let Some(items) = value.get("items").and_then(Value::as_array) {
        let mut paragraphs = Vec::new();
        let mut image = None;
        for item in items {
            match item.get("type").and_then(Value::as_str) {
                Some("image") | Some("DocumentImage") if image.is_none() => {
                    if let Some(qname) = item.get("qname").and_then(Value::as_str) {
                        image = Some(repo.find_by_qname(qname)?);
                    }
                }
                Some("image") | Some("DocumentImage") => {}
                _ => paragraphs.push(document_text(item)?),
            }
        }
        return Ok((ParagraphList::new(paragraphs), image));
    }
    Ok((inline_paragraphs(value)?, None))
}

fn document_text(value: &Value) -> Result<String> {
    match value {
        Value::String(text) => Ok(text.clone()),
        Value::Null => Ok(String::new()),
        Value::Object(map) => {
            if let Some(text) = map.get("text").and_then(Value::as_str) {
                return Ok(text.to_owned());
            }
            if let Some(content) = map.get("content").and_then(Value::as_array) {
                return content.iter().map(document_text).collect();
            }
            if let Some(items) = map.get("items").and_then(Value::as_array) {
                return items.iter().map(document_text).collect();
            }
            bail!("document block has no text")
        }
        _ => bail!("document block must be text"),
    }
}

fn document_source(value: &Value) -> Result<String> {
    match value {
        Value::String(text) => Ok(text.clone()),
        Value::Object(map) => {
            if let Some(source) = map.get("source").and_then(Value::as_str) {
                return Ok(source.to_owned());
            }
            document_text(value)
        }
        _ => document_text(value),
    }
}

fn validate_paragraph(text: &str, what: &str) -> Result<()> {
    if text.contains('\n') || text.contains('\r') {
        bail!("{what} must be a single paragraph without line breaks");
    }
    Ok(())
}

fn validate_local_name(name: &str) -> Result<()> {
    if name.is_empty() {
        bail!("name must not be empty");
    }
    if name.contains('/') || name.contains('.') || name.chars().any(char::is_whitespace) {
        bail!("name must not contain '/', '.', or whitespace");
    }
    Ok(())
}

fn validate_requirement_name(name: &str) -> Result<()> {
    if name.trim().is_empty() {
        bail!("name must not be empty");
    }
    if name.contains('/') || name.contains('.') {
        bail!("name must not contain '/' or '.'");
    }
    Ok(())
}

impl Store for Repository {
    fn open_object(&self, hash: ObjectHash) -> Result<Box<dyn InputObject>> {
        self.objects.open(hash)
    }

    fn create_object(&self, version: u8, kind: ObjectKind) -> Result<Box<dyn OutputObject + '_>> {
        Ok(self.objects.create(version, kind))
    }

    fn read_symbol(&self, hash: SymbolHash) -> Result<String> {
        self.symbols.resolve(hash)
    }

    fn find_symbol(&self, text: &str) -> Result<SymbolHash> {
        self.symbols.find(text)
    }

    fn intern_symbol(&self, text: &str) -> Result<SymbolHash> {
        self.symbols.intern(text)
    }
}

#[cfg(test)]
#[path = "repo_tests/mod.rs"]
mod tests;
