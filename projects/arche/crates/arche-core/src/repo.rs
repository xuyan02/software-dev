use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde_json::Value;

use crate::comment::{Comment, CommentStore};
use crate::commit::Commit;
use crate::data::{InputObject, OutputObject};
use crate::hash::{CommitHash, GitCommit, Hash32, ObjectHash, SymbolHash};
use crate::object::{
    Concept, ConceptDirectory, DocumentList, DocumentMermaid, DocumentParagraphList,
    InteractionDialogData, InteractionElement, InteractionElementCommon, InteractionElementData,
    InteractionElementKind, InteractionFlow, InteractionFlowDirectory, InteractionFlowRoot,
    InteractionRoot, InteractionSystem, InteractionSystemRoot, InteractionTooltipData, Object,
    ObjectKind, ObjectList, ParagraphList, RequirementFunction, RequirementModule, RequirementRoot,
    RequirementStory, RequirementSystem, RequirementUser, Root, TechnicalClass, TechnicalDirectory,
    TechnicalEnum, TechnicalFile, TechnicalFunction, TechnicalInterface, TechnicalLayer,
    TechnicalMethod, TechnicalMixin, TechnicalNamespace, TechnicalRoot, TechnicalStruct,
    TechnicalSystem, Topic, TopicList,
};
use crate::pack::{PackKind, PackRecord};
use crate::property::{PropertyAccess, PropertyValue, ValueKind};
use crate::protocol::{
    read_ref_file, read_ref_file_if_present, refs_under, valid_record_path, valid_ref_name,
    validate_branch_name, write_head_file, write_ref_file,
};
use crate::refs::StringRefList;
use crate::snapshot::{Snapshot, SnapshotCache, SnapshotEdit, SnapshotName};
use crate::source::{SourcePath, SourceSpan};
use crate::store::{CommitStore, LooseObjectStore, Store};
use crate::symbol::SymbolStore;
use crate::util::{
    FileLock, fanout_path, list_files, lock_file, lock_file_shared, lock_path, try_lock_file,
    write_atomic,
};

/// Name prefix of the staging areas a client fetch creates under `incoming/`.
///
/// A transfer names its area after itself (`fetch-<pid>-<nanos>-<counter>`) and
/// leases it, which is what lets [`Repository::sweep_incoming`] tell an abandoned
/// transfer from one that is still writing. The name comes from
/// [`Repository::lease_incoming_session`], which is also what checks that no other
/// session holds it.
pub const TRANSFER_SESSION_PREFIX: &str = "fetch-";

/// Name prefix of the staging areas a server push session creates under
/// `incoming/`.
///
/// A push session names its area here - never after the name the client used -
/// and leases it exactly like a fetch does, so both kinds of session are the same
/// thing to [`Repository::sweep_incoming`]: an area whose lease is free has lost
/// its owner.
pub const PUSH_SESSION_PREFIX: &str = "push-";

/// Every prefix a staging area in `incoming/` is named with.
///
/// Only these are sessions: the directory is otherwise a plain place under
/// `.arche`, and a sweep deletes what it finds there.
const SESSION_PREFIXES: [&str; 2] = [TRANSFER_SESSION_PREFIX, PUSH_SESSION_PREFIX];

/// Suffix of the lease file that sits next to a session's staging area.
const LEASE_SUFFIX: &str = ".lock";

/// How many names one session tries before giving up on finding a free area.
///
/// [`Repository::lease_incoming_session`] generates a name that no other session
/// in the process shares, so a collision means the name is held by a session in
/// another process with the same pid - or a leftover whose owner is gone. Either
/// way the answer is another name, never a wait.
const INCOMING_NAME_ATTEMPTS: usize = 16;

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

type CodeTypeOwner = (String, &'static str, SymbolHash, SymbolHash, String);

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
/// and the repository-wide lock that keeps [`Repository::gc`] out
/// ([`Repository::write_guard`]) from the moment the operation starts changing
/// things until it publishes the table. Both are needed: the table lock makes the
/// entries of one operation reach the file together, and the maintenance lock
/// covers what the table cannot - the objects, commits and records the operation
/// saved *before* it publishes the entries that point at them, which `gc` would
/// otherwise collect as unreferenced.
///
/// The table is read and written through [`Deref`]/[`DerefMut`], so an operation
/// keeps using its edit like a [`Snapshot`]; publishing it goes through
/// [`Repository::write_snapshot`], which is the last step of the operation.
struct RepositoryEdit {
    edit: SnapshotEdit,
    /// Held until the edit is published or dropped, see [`Repository::write_guard`].
    _write: FileLock,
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

/// The records a repository stores, keyed by what each one is.
type PackRecords = HashMap<(PackKind, Hash32), PackRecord>;

pub const ARCHE_DIR: &str = ".arche";
const MAIN_REF: &str = "refs/heads/main";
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
    comments: CommentStore,
    /// Decoded snapshot files, keyed by the file they came from.
    ///
    /// Every qname lookup, listing and validation pass used to read and decode
    /// the snapshot file again, so resolving `n` references in a repository
    /// with `n` objects cost quadratic I/O and decoding. The cache lives in
    /// [`crate::snapshot`], next to the file format it validates against.
    snapshots: SnapshotCache,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocFieldKind {
    Text,
    List,
    ParagraphList,
    TopicList,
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

fn relative_record(directory: &str, hash: Hash32) -> String {
    let hex = hash.to_hex();
    format!("{directory}/{}/{}/{}", &hex[..2], &hex[2..4], hex)
}

/// The kind of record a record path names, and the hash that name spells.
///
/// Every record tree is content addressed and every record name is a hash: an
/// object, symbol or commit is stored under the hash of its content and a pack
/// under the hash of the bytes it was written from. The name is the only thing
/// that points at a record, so the pair is what a record that arrives from another
/// end is checked against before it is stored under it.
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
/// A pack is the one kind whose file name is not a hash of its current bytes -
/// appending to a pack keeps its name - so for a pack the check is that it is a
/// pack at all ([`crate::pack::check_file`]).
fn check_record_content(kind: PackKind, hash: Hash32, bytes: &[u8]) -> Result<()> {
    match kind {
        PackKind::Object => {
            if crate::store::object_record_name(bytes)?.0 != hash {
                bail!(
                    "object {} is not the content its name is the hash of",
                    hash.to_hex()
                );
            }
        }
        PackKind::Symbol => {
            let text = std::str::from_utf8(bytes).context("symbol is not UTF-8")?;
            if SymbolStore::hash(text).0 != hash {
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

/// Name of the lease an initialisation holds on the `.arche` directory it claimed.
///
/// Its presence marks the directory as a claim rather than a repository; the lock
/// on it says whether the claim still has an owner. See [`Initialisation`].
const INITIALISATION_LEASE: &str = "init.lock";

/// What a `.arche` that is already there holds for an initialisation.
///
/// A finished build ends with the bootstrap commit - the head ref that names what
/// it wrote - and the two snapshot tables published after it, and only then does
/// it take its lease down ([`Initialisation::fill`]). That order is what makes the
/// lease the evidence a kill cannot fake: a directory that still carries its lease
/// and does not hold all three is an initialisation that never finished, whichever
/// of the three it was writing when the process ended. It is also why a kill
/// between the commit and the tables - head ref and objects written, `index` and
/// `worktree` still missing - does not have to be confused with a repository: a
/// build that got that far had not taken its lease down yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Occupancy {
    /// The repository a finished initialisation left: head ref, `index` and
    /// `worktree`, nothing a killed build leaves behind. Filling it again would take
    /// its history with it, whether or not a lease file outlived the build that
    /// failed to remove it.
    Repository,
    /// The leftover of an initialisation that never finished. Its lease is the
    /// marker; a directory with nothing in it at all - a kill between `create_dir`
    /// and the lease - has no history to lose and is filled the same way.
    Unfinished,
    /// A repository that lost part of what a finished build publishes - a head ref
    /// or a snapshot table - after that build took its lease down. Nothing says it
    /// is a claim, so no initialisation may fill it: what is gone is not the
    /// leftover of a build but damage to a repository.
    Damaged,
}

fn occupancy(dir: &Path) -> Occupancy {
    let head = head_ref(dir);
    let index = dir.join("index").is_file();
    let worktree = dir.join("worktree").is_file();
    if head && index && worktree {
        return Occupancy::Repository;
    }
    if dir.join(INITIALISATION_LEASE).is_file() {
        // The build takes its lease down after the tables, so a lease that is
        // still here is a build that never got that far.
        return Occupancy::Unfinished;
    }
    if head || index || worktree {
        Occupancy::Damaged
    } else {
        // Nothing at all, and no lease to say why: nothing to lose either, so a
        // rerun may fill it.
        Occupancy::Unfinished
    }
}

/// Whether `dir` names a branch head, the first thing a finished build publishes.
fn head_ref(dir: &Path) -> bool {
    let Ok(text) = fs::read_to_string(dir.join("HEAD")) else {
        return false;
    };
    let Some(branch) = text.trim().strip_prefix("ref: refs/heads/") else {
        return false;
    };
    dir.join("refs/heads").join(branch).is_file()
}

/// Whether an `.arche` that is already there is a claim an initialisation may fill.
fn is_claim(dir: &Path) -> bool {
    dir.is_dir() && occupancy(dir) == Occupancy::Unfinished
}

/// The `.arche` directory an initialisation made, while that initialisation may
/// still fail.
///
/// A repository directory is published whole or not at all: every error a failed
/// `arche init` / `arche clone` returns asks the caller to run the command again,
/// and a rerun only works in a directory that holds no repository. `init` answers
/// `already exists` about one, and a half-built `.arche` still opens as a repository
/// ([`Repository::open`] fills in what is missing), so nothing tells the leftover of
/// a failed initialisation apart from a finished one - the directory can only be
/// cleaned by hand.
///
/// The claim is the atomic `create_dir` that makes the directory together with the
/// lease taken inside it ([`INITIALISATION_LEASE`]), so the initialisation that
/// removes it is the one that made it: a second initialiser - another clone, an
/// `arche init`, a retry started next to a hand-run clone - finds the lease held
/// and is answered `Ok(None)` and removes nothing. And the guard owns the whole
/// build: every step after the claim happens inside [`Self::fill`], so a step that
/// fails returns the error and drops the guard, and only a finished build gives it
/// up.
///
/// The lease is also what makes a claim its process never came back for
/// recognisable: it is an operating-system lock, so the kernel releases it when the
/// process ends, however it ends. A `.arche` whose lease is free and which is not
/// a finished repository ([`occupancy`]) is therefore a claim that was never filled.
/// That is what an initialisation killed (`SIGKILL`, an out-of-memory kill, a
/// stopped container) at any point of [`Self::fill`] leaves, the window between its
/// bootstrap commit and the two tables included, and [`Self::claim`] fills it again:
/// the rerun the caller is asked for. [`Repository::open`] reports the same
/// directory as an unfinished initialisation instead of failing on a head that was
/// never written.
struct Initialisation {
    /// The `.arche` directory this initialisation claimed.
    dir: PathBuf,
    /// The lease, held until the build finishes and released by the kernel if the
    /// process ends first.
    lease: Option<FileLock>,
    /// Whether the build gave the directory up as a repository.
    finished: bool,
}

impl Initialisation {
    /// Claim `root/.arche`, unless a repository or another initialisation is there.
    ///
    /// A directory that is already there is taken over only as the one thing that
    /// is nobody's: a claim whose lease is free - the process that held it is gone -
    /// and which never became a repository ([`occupancy`]), which is what a killed
    /// initialisation leaves. A repository is answered `Ok(None)` and not touched,
    /// and so is a claim another initialisation is still holding.
    ///
    /// The directory is looked at before anything is written in it, so a repository
    /// this initialisation is not going to fill answers `already exists` even when it
    /// cannot be written - a read-only checkout, a shared mirror - instead of failing
    /// to open a lease next to a store nobody was going to change. The look is
    /// repeated once the lease is held, because the initialisation that was filling
    /// the directory may have finished in between.
    fn claim(root: &Path) -> Result<Option<Self>> {
        let dir = root.join(ARCHE_DIR);
        let lease_path = dir.join(INITIALISATION_LEASE);
        let made = match fs::create_dir(&dir) {
            Ok(()) => true,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => false,
            Err(error) => return Err(error).with_context(|| format!("create {}", dir.display())),
        };
        if !made && !is_claim(&dir) {
            // Either a repository this claim may not fill, or something that is not
            // a directory at all.
            return Ok(None);
        }
        let leased = lease_path.is_file();
        let lease = match try_lock_file(&lease_path) {
            Ok(Some(lease)) => lease,
            // Another initialisation holds the claim right now.
            Ok(None) => return Ok(None),
            Err(error) => {
                // A claim that cannot take its lease cannot fill the directory
                // either, and what it made is exactly what a rerun would be blocked
                // by.
                if made {
                    let _ = fs::remove_dir_all(&dir);
                }
                return Err(error);
            }
        };
        if !made && !is_claim(&dir) {
            // The owner gave the directory up as a repository while this claim was
            // waiting for the lease.
            drop(lease);
            if !leased {
                // The lease file is this attempt's; it does not belong in a
                // repository this claim never made.
                let _ = fs::remove_file(&lease_path);
            }
            return Ok(None);
        }
        Ok(Some(Self {
            dir,
            lease: Some(lease),
            finished: false,
        }))
    }

    fn dir(&self) -> &Path {
        &self.dir
    }

    /// Build the repository in the claimed directory.
    ///
    /// Anything this returns as an error takes the claim back with it; the
    /// repository it returns keeps the directory, because a finished build gives the
    /// guard up - and with it the lease that marked the directory as a claim.
    fn fill(mut self, root: &Path, source_url: Option<&str>) -> Result<Repository> {
        let dir = self.dir().to_path_buf();
        let tmp = dir.join("tmp");
        for child in ["objects", "symbols", "commits", "refs/heads", "tmp"] {
            fs::create_dir_all(dir.join(child))
                .with_context(|| format!("create {}", dir.join(child).display()))?;
        }
        let repo = Repository {
            symbols: SymbolStore::new(dir.join("symbols"), tmp.clone()),
            objects: LooseObjectStore::new(dir.join("objects"), tmp.clone()),
            commits: CommitStore::new(dir.join("commits"), tmp.clone()),
            comments: CommentStore::new(&dir, tmp.clone()),
            snapshots: SnapshotCache::new(),
            root: root.to_path_buf(),
            dir: dir.clone(),
            tmp,
            source_url: source_url.map(str::to_owned),
            remote_url: None,
        };
        repo.bootstrap()?;
        // The build is finished, and the directory is a repository from here on: the
        // bootstrap commit and both tables are published, which is what
        // [`occupancy`] reads as a repository even if removing the lease below fails.
        // The lease is taken down only after that, so a kill anywhere earlier leaves
        // a directory that carries it and stays a claim.
        self.finished = true;
        let _ = fs::remove_file(dir.join(INITIALISATION_LEASE));
        Ok(repo)
    }
}

impl Drop for Initialisation {
    fn drop(&mut self) {
        // The error the caller reads is the one that made this initialisation fail:
        // a directory that cannot be removed leaves what a failed initialisation left
        // before this guard existed. The lease outlives the removal, so no other
        // initialisation takes over the directory while it is being taken back. A
        // claim the process is killed under never reaches this point at all: the
        // kernel releases the lease, and `claim` fills the directory again.
        if !self.finished {
            let _ = fs::remove_dir_all(&self.dir);
        }
        // The lease is given up last, once the directory it protects is gone.
        self.lease = None;
    }
}

impl Repository {
    pub fn init(path: impl AsRef<Path>) -> Result<Self> {
        Self::init_with_source(path, None)
    }

    pub fn init_with_source(path: impl AsRef<Path>, source_url: Option<&str>) -> Result<Self> {
        match Self::init_claiming(path.as_ref(), source_url)? {
            Some(repo) => Ok(repo),
            None => bail!("{} already exists", path.as_ref().join(ARCHE_DIR).display()),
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
    /// The claim also owns the build: an initialisation that fails after it made
    /// `.arche` - a skeleton directory or the bootstrap commit cannot be written -
    /// takes that `.arche` back before it returns, so the failure never leaves a
    /// directory that a rerun cannot get past.
    ///
    /// The one `.arche` an initialisation does take over is the leftover of an
    /// initialisation that was killed before it finished: its lease is free (the
    /// kernel released it with the process) and it is not a finished repository
    /// ([`occupancy`]), so it is nobody's repository - whether the kill came before
    /// its bootstrap commit or between that commit and the tables published after it.
    /// Filling it again is the rerun the killed command's caller is asked for; see
    /// [`Initialisation`].
    pub fn init_claiming(path: impl AsRef<Path>, source_url: Option<&str>) -> Result<Option<Self>> {
        let root = path.as_ref().to_path_buf();
        fs::create_dir_all(&root)
            .with_context(|| format!("create repository root {}", root.display()))?;
        let Some(claim) = Initialisation::claim(&root)? else {
            return Ok(None);
        };
        Ok(Some(claim.fill(&root, source_url)?))
    }

    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let root = path.as_ref().to_path_buf();
        let dir = root.join(ARCHE_DIR);
        if !dir.is_dir() {
            bail!("{} is not an Arche repository", root.display());
        }
        // An initialisation that was killed leaves the `.arche` it claimed but never
        // filled, and opening that as a repository reports a head that was never
        // written from every command - or reads the tables it never published as
        // empty. Say what the directory is once, here: rerunning the initialisation
        // fills it (`Initialisation::claim`). A repository that lost part of itself
        // is opened as before - it is not a claim, and the commands that need what is
        // gone say so.
        if is_claim(&dir) {
            bail!(
                "{} holds an initialisation that never finished; run arche init or arche clone there again",
                root.display()
            );
        }
        let tmp = dir.join("tmp");
        let config = fs::read_to_string(dir.join("config")).unwrap_or_default();
        let source_url = config
            .lines()
            .find_map(|line| line.strip_prefix("source=").map(str::to_owned));
        let remote_url = config
            .lines()
            .find_map(|line| line.strip_prefix("remote=").map(str::to_owned));
        let repo = Self {
            symbols: SymbolStore::new(dir.join("symbols"), tmp.clone()),
            objects: LooseObjectStore::new(dir.join("objects"), tmp.clone()),
            commits: CommitStore::new(dir.join("commits"), tmp.clone()),
            comments: CommentStore::new(&dir, tmp.clone()),
            snapshots: SnapshotCache::new(),
            root,
            dir,
            tmp,
            source_url,
            remote_url,
        };
        repo.migrate_source_cache()?;
        repo.recover_ref_transaction()?;
        repo.ensure_interaction_root()?;
        // A writer killed inside a whole-file publish leaves what it was filling
        // under `tmp/` - a pack rewrite is the largest thing one operation writes -
        // and nothing else looks there. A file that still has a writer is held, so
        // only what has no writer left is removed: see `util::sweep_temporary`.
        //
        // Sweeping is maintenance, not part of opening, so it is best effort here: a
        // repository mounted or checked out read-only - the source of a local
        // `arche clone`, a shared mirror - cannot take the sweep lock or remove what
        // it finds, and neither may make the repository unreadable. `gc` runs the
        // same sweep and is where a sweep that fails is reported.
        let _ = crate::util::sweep_temporary(&repo.tmp);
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
    pub fn set_ref(&self, name: &str, hash: CommitHash) -> Result<()> {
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
    pub fn has_record(&self, kind: PackKind, hash: Hash32) -> Result<bool> {
        let root = match kind {
            PackKind::Object => self.dir.join("objects"),
            PackKind::Symbol => self.dir.join("symbols"),
            PackKind::Commit => self.dir.join("commits"),
            PackKind::Pack => return Ok(false),
        };
        if fanout_path(&root, hash).is_file() {
            return Ok(true);
        }
        self.has_packed_record(kind, hash)
    }

    /// Read a transferable record, falling back to packed records.
    ///
    /// Auto-repack can remove a loose file between `LIST` and `GET`. The
    /// fallback keeps an in-flight fetch working when that happens, and it is
    /// always a lookup by the name the request came in with - object, symbol,
    /// commit and pack are all addressed by their hash - never "some record of
    /// that kind": a name nothing is stored under is answered as absent, so a
    /// fetch cannot take another record's bytes under this one's name.
    pub fn record_bytes(&self, relative: &str) -> Result<Option<Vec<u8>>> {
        match fs::read(self.dir.join(relative)) {
            Ok(bytes) => return Ok(Some(bytes)),
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                return Err(error.into());
            }
            Err(_) => {}
        }
        let name = relative.rsplit('/').next().unwrap_or(relative);
        if relative.starts_with("objects/") {
            let Ok(hash) = ObjectHash::from_hex(name) else {
                return Ok(None);
            };
            if let Some(payload) = crate::pack::find(&self.dir, PackKind::Object, hash.0)? {
                let mut bytes = b"DSO2".to_vec();
                bytes.extend_from_slice(&payload);
                return Ok(Some(bytes));
            }
        } else if relative.starts_with("symbols/") {
            let Ok(hash) = SymbolHash::from_hex(name) else {
                return Ok(None);
            };
            if let Some(payload) = crate::pack::find(&self.dir, PackKind::Symbol, hash.0)? {
                return Ok(Some(payload));
            }
        } else if relative.starts_with("commits/") {
            let Ok(hash) = CommitHash::from_hex(name) else {
                return Ok(None);
            };
            if let Some(payload) = crate::pack::find(&self.dir, PackKind::Commit, hash.0)? {
                return Ok(Some(payload));
            }
        } else if let Some(hex) = relative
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
                return Ok(None);
            };
            if let Some(payload) = crate::pack::find(&self.dir, PackKind::Pack, hash)? {
                return Ok(Some(payload));
            }
        }
        Ok(None)
    }

    /// Transferable record paths needed by one branch.
    ///
    /// Only the branch commit chain, its snapshot objects and the symbol store
    /// are listed. Pack files are intentionally omitted: objects that live in a
    /// pack are served through their virtual loose path by `record_bytes`.
    ///
    /// All three kinds are therefore listed by hash, not by scanning the directory
    /// they are stored in: a repack moves loose records into a pack and removes
    /// them - every push repacks - so a scan of `symbols/` only sees the records
    /// that happen to still be loose. `record_bytes` serves a packed record
    /// through the same virtual path, which is what makes the listing usable by a
    /// fetch.
    ///
    /// The branch is read once, here: `None` is the answer "this repository has no
    /// such branch", and it is the listing that gives it. A caller that checked the
    /// ref itself before asking would read it twice, and a branch another client
    /// deletes between the two reads - Foundry deletes one after every merge -
    /// would then turn a `pull` of that branch into a failed request instead of the
    /// "nothing of it to carry" the same event means in the ref listing
    /// ([`crate::protocol::BRANCH_NOT_FOUND`]). An error is therefore only about
    /// records that could not be read, and never about a branch that is gone.
    pub fn branch_record_files(&self, branch: &str) -> Result<Option<Vec<String>>> {
        let Some(head) = self.ref_hash(&format!("refs/heads/{branch}"))? else {
            return Ok(None);
        };
        let mut commits = HashSet::new();
        let mut objects = HashSet::new();
        let mut cursor = Some(head);
        while let Some(commit_hash) = cursor {
            if !commits.insert(commit_hash) {
                break;
            }
            let commit = self.read_commit(commit_hash)?;
            for (_, object) in commit.objects {
                objects.insert(object);
            }
            cursor = commit.parent;
        }
        let mut files = Vec::with_capacity(commits.len() + objects.len());
        for hash in commits {
            files.push(relative_record("commits", hash.0));
        }
        for hash in objects {
            files.push(relative_record("objects", hash.0));
        }
        for hash in self.symbol_hashes()? {
            files.push(relative_record("symbols", hash));
        }
        files.sort();
        files.dedup();
        Ok(Some(files))
    }

    /// Every record this repository can serve a transfer, under the path it is
    /// asked for.
    ///
    /// A record is named after its content - objects, symbols and commits by their
    /// hash - and a pack is only the file the records are stored in: every push
    /// repacks, which moves the records into the pack and removes the files they
    /// were stored under. A listing of the files on disk therefore names the pack
    /// rather than the records inside it, and a pack's name is the hash of the
    /// record *set* it holds, not a list of it - nothing can be asked whether one
    /// of its records is here. What a transfer has to answer is exactly that
    /// question, so every record is listed under its own name, loose or packed, and
    /// served through that same path by [`Self::record_bytes`].
    ///
    /// Packs are not listed: a pack that is not a record of its own (one a bundle
    /// carried) is not something a fetch can use, and the records of the pack this
    /// repository stores are named here individually.
    pub fn all_record_files(&self) -> Result<Vec<String>> {
        let mut files = Vec::new();
        for (directory, kind) in [
            ("objects", PackKind::Object),
            ("symbols", PackKind::Symbol),
            ("commits", PackKind::Commit),
        ] {
            for hash in self.record_hashes(directory, kind)? {
                files.push(relative_record(directory, hash));
            }
        }
        files.sort();
        files.dedup();
        Ok(files)
    }

    /// Every symbol record this repository holds, loose or packed.
    ///
    /// The symbol store is content-addressed like the object and commit stores,
    /// so the set is the hashes of the files under `symbols/` plus the hashes the
    /// packs hold.
    fn symbol_hashes(&self) -> Result<Vec<Hash32>> {
        Ok(self
            .record_hashes("symbols", PackKind::Symbol)?
            .into_iter()
            .collect())
    }

    /// The hashes of the records of `kind` stored under `directory`, loose or in a
    /// pack.
    ///
    /// A record tree is scanned for the names of the files in it, and the packs are
    /// asked for the records of that kind they hold: a repack moves loose records
    /// into a pack and removes them, so the files under `directory` are only the
    /// records that happen to still be loose.
    fn record_hashes(&self, directory: &str, kind: PackKind) -> Result<HashSet<Hash32>> {
        let mut hashes = HashSet::new();
        for path in list_files(&self.dir.join(directory))? {
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if let Ok(hash) = Hash32::from_hex(name) {
                hashes.insert(hash);
            }
        }
        hashes.extend(crate::pack::hashes(&self.dir, kind)?);
        Ok(hashes)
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
        let mut object = object.clone();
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

    /// Path of the lock that separates writing records from collecting them.
    ///
    /// An operation in this crate writes before it points: it saves the objects,
    /// commits and records it produces and publishes the entries that make them
    /// reachable afterwards. [`Self::gc`] deletes every object no table or commit
    /// mentions, and the bytes it deletes cannot be recovered, so a pass that runs
    /// inside that window breaks the repository - the entry that lands afterwards
    /// points at nothing.
    ///
    /// One lock covers the whole window for every producer: an operation holds it
    /// shared ([`Self::write_guard`]) from the moment it starts changing things
    /// until its last reference is published, and `gc` holds it exclusively
    /// ([`Self::collection_guard`]) for its whole pass. The snapshot locks
    /// ([`Self::lock_snapshot`]) only cover editors of one table, which is why
    /// this lock exists as well.
    fn maintenance_lock(&self) -> PathBuf {
        self.dir.join("maintenance.lock")
    }

    /// Hold collection off while this operation saves records it has not
    /// published a reference to yet.
    ///
    /// Every entry point that can leave records behind unreferenced takes this:
    /// a table edit ([`RepositoryEdit`]) and the whole-table publish that
    /// normalises the worktree ([`Self::write_snapshot`]), a rebase or a
    /// skeleton bootstrap that writes objects before its commit,
    /// [`Self::publish_incoming`] while it moves a bundle into place,
    /// [`Self::repack`] while it rewrites where the records live, and the
    /// transports while they copy record trees and only then move a ref
    /// (`arche-client`). The lock is shared, so operations still run in
    /// parallel with each other and only a collection pass queues.
    ///
    /// The wait is unbounded, like every lock in this crate: a collection pass
    /// queues behind an in-flight operation instead of failing, because the
    /// alternative - deleting a record an operation is about to reference - is
    /// the failure it exists to prevent.
    pub fn write_guard(&self) -> Result<FileLock> {
        lock_file_shared(&self.maintenance_lock())
    }

    /// The exclusive side of [`Self::maintenance_lock`], for a pass that deletes
    /// what no reference points at.
    fn collection_guard(&self) -> Result<FileLock> {
        lock_file(&self.maintenance_lock())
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

    fn normalize_snapshot(&self, snapshot: &Snapshot) -> Result<Snapshot> {
        let mut result = snapshot.clone();
        let mut replaced = HashMap::new();
        for _ in 0..64 {
            let mut changed = false;
            for (qname, hash) in result.entries().to_vec() {
                let Ok(mut object) = self.read(hash) else {
                    continue;
                };
                let mut object_changed = false;
                object.for_each_reference_mut(|value| {
                    if let Some(current) = replaced.get(value) {
                        *value = *current;
                        object_changed = true;
                        return;
                    }
                    let Ok(target) = self.read(*value) else {
                        return;
                    };
                    if let Some(current) = result.get(target.qname())
                        && current != *value
                    {
                        *value = current;
                        object_changed = true;
                    }
                });
                if object_changed {
                    let new_hash = self.save_object(&object)?;
                    result.insert(qname, new_hash);
                    replaced.insert(hash, new_hash);
                    changed = true;
                }
            }
            if !changed {
                return Ok(result);
            }
        }
        bail!("worktree references did not converge")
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

    pub fn incoming_path(&self, id: &str) -> Result<PathBuf> {
        if id.is_empty() || id.contains('/') || id.contains("..") {
            bail!("invalid push id");
        }
        Ok(self.dir.join("incoming").join(id))
    }

    /// Path of the lease that tells whether the staging area `id` still has an
    /// owner.
    ///
    /// The lease sits next to the area, never inside it: every file an area holds
    /// is a record path, because publishing the area moves all of them into the
    /// record trees.
    fn incoming_lease_path(&self, id: &str) -> Result<PathBuf> {
        // `incoming_path` is where an id is checked; the lease is named from the
        // same checked id.
        self.incoming_path(id)?;
        Ok(self
            .dir
            .join("incoming")
            .join(format!("{id}{LEASE_SUFFIX}")))
    }

    /// Take a staging area of its own for a session named by `prefix`.
    ///
    /// An area is written by a session that may be killed at any moment, and
    /// [`Self::gc`] only walks the record trees, so nothing but the area itself
    /// says whether its owner is still there. The lease is an operating-system
    /// lock on a file next to it: the kernel releases it when the owning process
    /// ends, however it ends, so [`Self::sweep_incoming`] can tell an abandoned
    /// area from one that is still being written.
    ///
    /// The lease is also what says the name is free: a session that took a name
    /// another session already holds would block on that session's lease - for the
    /// whole transfer, or for the idle deadline of a push session - and a caller
    /// that opens sessions while holding a lock of its own (the push session
    /// registry does) would hold that lock for as long. So a taken name is skipped
    /// instead of waited for, and a fresh name is generated.
    ///
    /// `prefix` is one of [`SESSION_PREFIXES`], because that is what
    /// [`Self::sweep_incoming`] looks for when a session leaves an area behind.
    pub fn lease_incoming_session(&self, prefix: &str) -> Result<(String, FileLock)> {
        for _ in 0..INCOMING_NAME_ATTEMPTS {
            let id = crate::util::unique_session_id(prefix);
            if let Some(lease) = self.try_lease_incoming(&id)? {
                return Ok((id, lease));
            }
        }
        bail!(
            "could not lease a free staging area under {}",
            self.dir.join("incoming").display()
        )
    }

    /// Take the lease of `id` and create its area, if no other session holds it.
    ///
    /// The lease is taken before the area is created, so an area never exists
    /// without an owner: a sweep that finds one can rely on its lease. The other
    /// order would let a sweep take the lease between the two steps and then
    /// remove a live session's area.
    fn try_lease_incoming(&self, id: &str) -> Result<Option<FileLock>> {
        let Some(lease) = try_lock_file(&self.incoming_lease_path(id)?)? else {
            return Ok(None);
        };
        fs::create_dir_all(self.incoming_path(id)?)?;
        Ok(Some(lease))
    }

    /// Remove the staging areas, and the leases left over from them, that a
    /// session with no owner left behind.
    ///
    /// A transfer that does not finish - `SIGKILL`, an out-of-memory kill, a
    /// stopped container, a client that never sends the refs - never gets to
    /// discard its own area, and no other path looks inside `incoming/`, so
    /// without this the records it staged stay for the life of the repository.
    /// Every session names its area after itself ([`TRANSFER_SESSION_PREFIX`] for
    /// a fetch, [`PUSH_SESSION_PREFIX`] for a server push session) and leases it
    /// ([`Self::lease_incoming_session`]), so an area of that kind whose lease is
    /// free has no owner left and is garbage.
    ///
    /// Both the area and its lease are collected, by the same rule: the two are
    /// ordered - the lease is taken before the area is created, and the area is
    /// removed before the lease goes - so a process killed inside either window
    /// leaves one of them without the other. A sweep that only looked at areas
    /// would leave a lease whose area is already gone in place for the life of
    /// the repository.
    pub fn sweep_incoming(&self) -> Result<usize> {
        let root = self.dir.join("incoming");
        if !root.is_dir() {
            return Ok(0);
        }
        let mut removed = 0;
        // An area and its lease are two entries of the directory, so the pair is
        // handled once: whichever of the two is met first collects both.
        let mut seen = HashSet::new();
        for entry in fs::read_dir(&root)? {
            let entry = entry?;
            let file_type = entry.file_type()?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if !SESSION_PREFIXES
                .iter()
                .any(|prefix| name.starts_with(prefix))
            {
                continue;
            }
            // An area is a directory named after its session, its lease the same
            // name with [`LEASE_SUFFIX`]; either can be the only one left.
            let id = if file_type.is_dir() {
                name
            } else if file_type.is_file() {
                match name.strip_suffix(LEASE_SUFFIX) {
                    Some(id) if !id.is_empty() => id,
                    _ => continue,
                }
            } else {
                continue;
            };
            let Ok(area) = self.incoming_path(id) else {
                // Not a name this repository could have created; leaving it is
                // better than failing a collection pass over it.
                continue;
            };
            if !seen.insert(id.to_owned()) {
                continue;
            }
            let lease = self.incoming_lease_path(id)?;
            // A free lease means the process that took it is gone. Taking it also
            // keeps a second sweep out of what this one is removing.
            let Some(_lease) = try_lock_file(&lease)? else {
                continue;
            };
            // An area is given up by its transfer only after it has released the
            // lease, so one that disappears from here was already being removed;
            // the same holds for the lease of an area that is already gone.
            match fs::remove_dir_all(&area) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(error).with_context(|| format!("remove {}", area.display()));
                }
            }
            match fs::remove_file(&lease) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(error).with_context(|| format!("remove {}", lease.display()));
                }
            }
            removed += 1;
        }
        Ok(removed)
    }

    /// Write one record into the staging area `id`.
    ///
    /// The bytes go through the temporary file and rename that every other record
    /// write in this crate uses: [`Self::publish_incoming`] moves whatever it
    /// finds under the record name, so a half-written file must never be visible
    /// there - not to the publisher, which would copy it into the record trees,
    /// and not to the sweep, which would collect it.
    pub fn stage_incoming(&self, id: &str, relative: &str, bytes: &[u8]) -> Result<()> {
        // The name came from another end, and this is the last place before it
        // becomes a path under `.arche`: the staging area is inside the
        // repository, so a name holding `..` would reach `refs/`, the tables or
        // `config` instead of a record tree.
        if !valid_record_path(relative) {
            bail!("refusing to stage {relative}: not a record path");
        }
        write_atomic(&self.incoming_path(id)?.join(relative), bytes, &self.tmp)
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
    /// leaving half of it in the trees.
    ///
    /// Returns how many records were written. A record the repository already
    /// stores byte for byte is not one of them: it goes with the area.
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
        let mut plan = Vec::new();
        for path in list_files(&incoming)? {
            let mut relative = path
                .strip_prefix(&incoming)?
                .to_string_lossy()
                .replace('\\', "/");
            if !valid_record_path(&relative) {
                bail!("invalid incoming record {relative}");
            }
            let (kind, mut hash) = record_path_name(&relative)?;
            // A record of a snapshot is small enough to be read and checked as it
            // is. A pack is a container - far too large to hold in memory for a
            // check - so its shape is checked, and the name it earns is read from
            // the record set inside it.
            let bytes = if kind == PackKind::Pack {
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
                None
            } else {
                let bytes = fs::read(&path).with_context(|| format!("read {}", path.display()))?;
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
                    if !target.is_file() {
                        true
                    } else if crate::util::files_equal(&path, &target)? {
                        false
                    } else if crate::pack::stored_name(&target).is_ok_and(|stored| stored == hash) {
                        // The pack stored under the name holds exactly the records
                        // the name stands for; how its bytes are laid out - what the
                        // pack was appended to, in which order - is not what a pack
                        // name says.
                        false
                    } else if crate::pack::check_file(&target).is_ok() {
                        // The file under this name does not hold the records the
                        // name spells - a pack written by a version that appended to
                        // it without renaming. It keeps what it holds under the name
                        // that content earns, and this name is left free for the pack
                        // that arrived with the right one.
                        self.name_pack(&target)?;
                        !target.is_file()
                    } else {
                        true
                    }
                }
            };
            if replace {
                plan.push((path, target));
            }
        }
        let mut count = 0;
        for (path, target) in plan {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::rename(&path, &target)?;
            count += 1;
        }
        let _ = fs::remove_dir_all(&incoming);
        Ok(count)
    }

    pub fn discard_incoming(&self, id: &str) -> Result<()> {
        let incoming = self.incoming_path(id)?;
        let lease = self.incoming_lease_path(id)?;
        if incoming.exists() {
            fs::remove_dir_all(incoming)?;
        }
        // The lease goes with the area it belongs to: a transfer that leaves
        // before it gets here - it was killed, or `publish_incoming` already
        // removed the area - is what `sweep_incoming` collects the pair for.
        match fs::remove_file(&lease) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("remove {}", lease.display()));
            }
        }
        Ok(())
    }

    /// Gather loose object, symbol and commit records without touching packs.
    fn collect_loose_records(&self) -> Result<(Vec<PackRecord>, Vec<std::path::PathBuf>)> {
        let mut records = Vec::new();
        let mut loose = Vec::new();
        for path in list_files(&self.dir.join("objects"))? {
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            let Ok(hash) = ObjectHash::from_hex(name) else {
                continue;
            };
            let bytes = fs::read(&path)?;
            if bytes.starts_with(b"DSO2") {
                records.push(PackRecord {
                    kind: PackKind::Object,
                    hash: hash.0,
                    payload: bytes[4..].to_vec(),
                });
                loose.push(path);
            }
        }
        for path in list_files(&self.dir.join("symbols"))? {
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            let Ok(hash) = SymbolHash::from_hex(name) else {
                continue;
            };
            records.push(PackRecord {
                kind: PackKind::Symbol,
                hash: hash.0,
                payload: fs::read(&path)?,
            });
            loose.push(path);
        }
        for path in list_files(&self.dir.join("commits"))? {
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            let Ok(hash) = CommitHash::from_hex(name) else {
                continue;
            };
            records.push(PackRecord {
                kind: PackKind::Commit,
                hash: hash.0,
                payload: fs::read(&path)?,
            });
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

    /// Every record stored inside the packs, keyed by what it is, and the pack
    /// files that hold them.
    ///
    /// A pack is a container, and a container of containers: [`PackKind::Pack`]
    /// holds the records of a pack that arrived from another end. What a caller
    /// reasons about is the records, so a pack that holds packs is flattened here
    /// and the whole set is deduplicated across files - the same record can be in
    /// two packs while one of them is being replaced.
    fn stored_packs(&self) -> Result<(PackRecords, Vec<PathBuf>)> {
        let mut records = HashMap::new();
        let mut packs = Vec::new();
        for path in self.pack_files()? {
            let bytes = fs::read(&path)?;
            let packed = crate::pack::decode(&bytes)
                .with_context(|| format!("decode pack {}", path.display()))?;
            for record in packed {
                if record.hash.is_zero() {
                    continue;
                }
                if record.kind == PackKind::Pack {
                    for inner in crate::pack::decode(&record.payload)
                        .with_context(|| format!("decode nested pack {}", path.display()))?
                    {
                        if !inner.hash.is_zero() {
                            records.insert((inner.kind, inner.hash), inner);
                        }
                    }
                } else {
                    records.insert((record.kind, record.hash), record);
                }
            }
            packs.push(path);
        }
        Ok((records, packs))
    }

    /// Write `records` as one pack under the name the record set earns.
    ///
    /// The name is the record set, not the bytes written from it: a pack that was
    /// appended to holds the same records as one that was rewritten, and both have
    /// to be stored under the same name for "this pack is already here" to mean
    /// "these records are".
    ///
    /// The index of the path is dropped: the file it described is replaced, and
    /// the record set can stay the same while the bytes - and with them the
    /// format the index was read from - do not.
    fn publish_pack(&self, mut records: Vec<PackRecord>, legacy: bool) -> Result<PathBuf> {
        records.sort_by_key(|record| (record.kind.tag(), record.hash));
        let bytes = if legacy {
            crate::pack::encode(&records)
        } else {
            crate::pack::encode_indexed(&records)
        };
        let name = crate::pack::record_set_name(&records);
        let dir = self.dir.join("packs");
        let path = dir.join(format!("{}.pack", name.to_hex()));
        fs::create_dir_all(&dir)?;
        write_atomic(&path, &bytes, &self.tmp)?;
        crate::pack::invalidate_pack(&path);
        Ok(path)
    }

    /// Merge loose records and every existing pack into one pack.
    ///
    /// Repacking is intentionally idempotent: a repository that already has a
    /// single pack and no loose records is left untouched.
    pub fn repack(&self) -> Result<usize> {
        self.repack_with_format(false)
    }

    /// Repack using the legacy v1 format, for a server binary that cannot read
    /// the indexed v2 pack.
    pub fn repack_legacy(&self) -> Result<usize> {
        self.repack_with_format(true)
    }

    fn repack_with_format(&self, legacy: bool) -> Result<usize> {
        // Repacking moves records between files (a loose object becomes a pack
        // entry and is removed), so a collection pass must not read the tree while
        // it runs.
        let _write = self.write_guard()?;
        let _lock = self.lock_refs()?;

        // Fast path: one indexed pack plus loose records. Append into the
        // existing pack instead of decoding and rewriting the whole pack.
        let pack_files = self.pack_files()?;
        if !legacy && pack_files.len() == 1 && crate::pack::is_indexed(&pack_files[0])? {
            let (loose_records, loose_files) = self.collect_loose_records()?;
            if !loose_records.is_empty() {
                crate::pack::append(&pack_files[0], &loose_records, &self.tmp)?;
                for path in loose_files {
                    fs::remove_file(path)?;
                }
                return Ok(loose_records.len());
            }
            if loose_files.is_empty() {
                // Nothing to append. What a transfer still depends on is the pack's
                // name: a pack written by a version that appended without renaming
                // carries the name of the records it started with, and a fetch
                // decides "these records are already here" from that name.
                self.name_pack(&pack_files[0])?;
                return Ok(0);
            }
        }

        let (mut records, old_packs) = self.stored_packs()?;
        let (loose_records, loose) = self.collect_loose_records()?;
        for record in loose_records {
            records.insert((record.kind, record.hash), record);
        }

        if records.is_empty() {
            return Ok(0);
        }
        if loose.is_empty() && old_packs.len() <= 1 {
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
        let published = self.publish_pack(records.into_values().collect(), legacy)?;
        for old in old_packs {
            if old == published {
                continue;
            }
            fs::remove_file(&old)?;
            // The packs this one replaces are gone; an index cached under one of
            // their paths holds the removed file open and can never be asked for
            // again.
            crate::pack::invalidate_pack(&old);
        }
        for path in loose {
            fs::remove_file(path)?;
        }
        Ok(count)
    }

    /// Store a pack under the name the record set it holds earns.
    ///
    /// A pack is named after its records, not after the bytes it was written from
    /// ([`crate::pack::record_set_name`]), and a fetch decides that a listing has
    /// nothing to carry from that name. A pack written by a version that appended
    /// to it without renaming therefore keeps a name its content no longer
    /// describes, and the name is repaired here, under the locks a repack already
    /// holds because the file moves.
    ///
    /// A pack that another writer moved first is not an error: the name it was
    /// under is what this call has to free, and it already is.
    fn name_pack(&self, path: &Path) -> Result<()> {
        let name = crate::pack::stored_name(path)?;
        let named = path.with_file_name(format!("{}.pack", name.to_hex()));
        if named == path {
            return Ok(());
        }
        if named.is_file() {
            // Both files hold this record set; the one whose name does not
            // describe its content is the redundant copy.
            match fs::remove_file(path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        } else {
            match fs::rename(path, &named) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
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
        // writers queue for one maintenance command.
        let _collection = self.collection_guard()?;
        let _index = self.lock_snapshot(SnapshotName::Index)?;
        let _worktree = self.lock_snapshot(SnapshotName::Worktree)?;
        let _refs = self.lock_refs()?;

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
        // branch is its commit and every parent that commit was built on. Each
        // entry carries how far down the chain it was reached from, because the
        // bound [`MAX_ANCESTRY_DEPTH`] puts on one walk counts the commits of one
        // chain - not the commits the repository holds: a repository with four
        // branches of thirty thousand commits each is a normal history, and a bound
        // over the whole reachable set would refuse to collect it for ever, leaving
        // this the one pass that deletes anything unreachable unable to run.
        let mut commits = refs_under(&self.dir, "refs")?
            .into_iter()
            .map(|(_, hash)| (hash, 1usize))
            .filter(|(hash, _)| !hash.is_zero())
            .collect::<Vec<_>>();
        while let Some((hash, depth)) = commits.pop() {
            // The set is also what ends this walk: a commit already accounted for is
            // skipped rather than walked again, so branches that share a history cost
            // one walk over the part they share, and a chain whose `parent` leads back
            // into itself terminates instead of growing the work list for ever.
            if !reachable.commits.insert(hash.0) {
                continue;
            }
            // The chain is records uploaded by another end, so it is walked with
            // the same bound a ref update uses: a commit whose parent leads back
            // into itself, or a chain longer than any history this build will read,
            // would otherwise keep this pass - and the maintenance lock it holds -
            // going. Reaching the bound is a refusal here for the same reason it is
            // one there: a reachable set that was cut short would collect records a
            // branch still needs.
            if depth > MAX_ANCESTRY_DEPTH {
                bail!(
                    "commit history is deeper than {MAX_ANCESTRY_DEPTH} commits, so what it \
                     reaches cannot be collected in one pass"
                );
            }
            let commit = self
                .commits
                .read(hash)
                .with_context(|| format!("read commit {}", hash.to_hex()))?;
            reachable.objects.insert(commit.root);
            for (qname, object) in &commit.objects {
                reachable.symbols.insert(qname.0);
                reachable.objects.insert(*object);
            }
            if let Some(parent) = commit.parent {
                commits.push((parent, depth + 1));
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
                    fs::remove_file(&path)?;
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
            .map(|(_, record)| record)
            .collect::<Vec<_>>();
        if kept.len() < stored_count {
            // The format is a property of the packs this pass rewrites, not of the
            // pass: a repository prepared with `repack --legacy` for a server that
            // cannot read the indexed v2 pack would become unreadable for that
            // server if a collection wrote the remaining records in the current
            // format - and the command would still report success. The records are
            // therefore written back in the format the packs being replaced hold:
            // legacy only while every pack is a v1 one, which is the state
            // `repack --legacy` leaves behind (it collapses the packs into one).
            // A repository with an indexed pack, or with packs of both formats,
            // keeps the indexed format, as `repack` would give it.
            let mut legacy = true;
            for path in &packs {
                if crate::pack::is_indexed(path)? {
                    legacy = false;
                    break;
                }
            }
            let published = if kept.is_empty() {
                None
            } else {
                Some(self.publish_pack(kept, legacy)?)
            };
            for path in packs {
                if published.as_deref() == Some(path.as_path()) {
                    continue;
                }
                fs::remove_file(&path)?;
                crate::pack::invalidate_pack(&path);
            }
        }

        // Staging areas left by killed transfers are garbage of the same kind and
        // no other path looks at them; a live transfer keeps its lease, so it is
        // not touched here even though it holds no maintenance lock while it waits
        // on the remote.
        self.sweep_incoming()?;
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
    /// deletes between them (Foundry deletes one after every merge) would turn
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
        let mut current = descendant;
        for _ in 0..MAX_ANCESTRY_DEPTH {
            if current == ancestor {
                return Ok(true);
            }
            if current.is_zero() {
                return Ok(false);
            }
            let commit = self.read_commit(current)?;
            current = commit.parent.unwrap_or(CommitHash::ZERO);
        }
        bail!("commit ancestry is too deep")
    }

    /// The nearest commit reachable from both histories.
    pub fn common_ancestor(
        &self,
        left: CommitHash,
        right: CommitHash,
    ) -> Result<Option<CommitHash>> {
        let mut seen = HashSet::new();
        let mut current = Some(left);
        while let Some(hash) = current {
            if hash.is_zero() || !seen.insert(hash) {
                break;
            }
            if seen.len() > MAX_ANCESTRY_DEPTH {
                bail!("commit ancestry is too deep");
            }
            current = self.read_commit(hash)?.parent;
        }
        // The right side is a chain of records too, so it gets the same bound as
        // the left one: a commit whose `parent` leads back into itself would
        // otherwise keep this loop - and the rebase that holds the write guard
        // around it - going for ever.
        let mut walked = HashSet::new();
        let mut current = Some(right);
        while let Some(hash) = current {
            if seen.contains(&hash) {
                return Ok(Some(hash));
            }
            if hash.is_zero() || !walked.insert(hash) {
                break;
            }
            if walked.len() > MAX_ANCESTRY_DEPTH {
                bail!("commit ancestry is too deep");
            }
            current = self.read_commit(hash)?.parent;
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
    /// Every commit in that stretch is checked in full, not just `new`: the
    /// commits between `since` and `new` are what this request brought, they are
    /// as new to this repository as `new` itself, and a branch is read through its
    /// whole history - [`Self::branch_record_files`] names the objects of every
    /// commit in it, and a client fails the whole fetch of the first one that is
    /// missing. Reading only the commit record of a parent would let a push whose
    /// bundle was cut short move the ref onto a history no client can fetch - and a
    /// history a ref names is reachable by definition, so [`Self::gc`] would keep
    /// that one rather than collect it.
    ///
    /// What it walks is still a chain of records the other end uploaded, and a
    /// record's name need not match its content, so the walk is bounded: a hash
    /// seen twice means the chain loops - a commit whose `parent` leads back into
    /// itself - and [`MAX_ANCESTRY_DEPTH`] is how many commits one request may
    /// check. Both are errors rather than an early stop: a walk that ends before it
    /// reaches `since` has not checked the history the ref would make reachable,
    /// and a ref may only move onto what was checked.
    fn check_ref_target(
        &self,
        name: &str,
        new: CommitHash,
        since: Option<CommitHash>,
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
        let mut seen = HashSet::new();
        seen.insert(new);
        let mut cursor = commit.parent;
        while let Some(hash) = cursor {
            if Some(hash) == since {
                break;
            }
            if !seen.insert(hash) {
                bail!(
                    "ref {name} names commit {} whose history loops back to {}",
                    new.to_hex(),
                    hash.to_hex()
                );
            }
            if seen.len() > MAX_ANCESTRY_DEPTH {
                bail!(
                    "ref {name} names commit {} whose history is deeper than {MAX_ANCESTRY_DEPTH} commits and does not reach the commit the update was based on",
                    new.to_hex()
                );
            }
            let checked = self
                .check_commit_served(name, hash, &mut verified)
                .with_context(|| {
                    format!(
                        "ref {name} names commit {}, whose history passes through",
                        new.to_hex()
                    )
                })?;
            cursor = checked.parent;
        }
        Ok(())
    }

    /// Check that this repository can serve `hash` and the snapshot it records.
    ///
    /// The commit and the objects of its snapshot are what a branch is made of; a
    /// record that cannot be served here makes every read of the branch fail, so
    /// each of them is read back through [`Self::verify_record`] before a ref is
    /// allowed to depend on it.
    fn check_commit_served(
        &self,
        name: &str,
        hash: CommitHash,
        verified: &mut VerifiedRecords,
    ) -> Result<Commit> {
        let commit = self.read_commit(hash).with_context(|| {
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
    /// is a reachable root. So the record is read back and decoded, and a symbol is
    /// also checked against the text its name is the hash of.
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
                Object::load(self, ObjectHash(hash))
                    .with_context(|| format!("object {} cannot be decoded", hash.to_hex()))?;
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
                let bytes = self
                    .stored_record(kind, hash)?
                    .with_context(|| format!("commit {} is missing", hash.to_hex()))?;
                check_record_content(kind, hash, &bytes)
                    .with_context(|| format!("commit {} cannot be served", hash.to_hex()))?;
                self.read_commit(CommitHash(hash))
                    .with_context(|| format!("commit {} cannot be decoded", hash.to_hex()))?;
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
        self.check_ref_target(name, new, current)?;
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
            self.check_ref_target(name, *new, current)?;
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
        validate_branch_name(branch)?;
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
            return Ok(());
        }
        let head = self.head_snapshot()?;
        if self.index_snapshot()?.as_ref() != &head || self.worktree_snapshot()?.as_ref() != &head {
            bail!("index or worktree has local changes; commit or reset first");
        }
        write_ref_file(&self.dir, &format!("refs/heads/{branch}"), target)?;
        write_head_file(&self.dir, &format!("ref: refs/heads/{branch}\n"))?;
        let snapshot = Snapshot::from_entries(commit.objects);
        self.write_snapshot(SnapshotName::Index, &snapshot)?;
        self.write_snapshot(SnapshotName::Worktree, &snapshot)?;
        Ok(())
    }

    pub fn head(&self) -> Result<Commit> {
        self.commits.read(self.head_commit()?)
    }

    pub fn log(&self) -> Result<Vec<(CommitHash, Commit)>> {
        let mut result = Vec::new();
        // A history is a chain of records, and a record's name need not match its
        // content, so the chain is bounded the same way a ref update bounds it: a
        // hash seen twice is a loop, and the depth has a ceiling.
        let mut seen = HashSet::new();
        let mut current = Some(self.head_commit()?);
        while let Some(hash) = current {
            if !seen.insert(hash) {
                bail!("commit {} history loops back to it", hash.to_hex());
            }
            if seen.len() > MAX_ANCESTRY_DEPTH {
                bail!("commit ancestry is too deep");
            }
            let commit = self.commits.read(hash)?;
            current = commit.parent;
            result.push((hash, commit));
        }
        Ok(result)
    }

    pub fn source_fetch(&self) -> Result<()> {
        let url = self
            .source_url
            .as_deref()
            .context("repository has no source URL")?;
        let root_git = self.root.join(".git");
        if root_git.is_dir() {
            self.set_source_origin(url)?;
            self.fetch_source_refs()?;
            self.ensure_source_exclude()?;
            return Ok(());
        }
        if root_git.is_file() {
            self.migrate_linked_source(url)?;
            return Ok(());
        }
        self.init_normal_source(url)?;
        let _ = fs::remove_dir_all(self.source_cache());
        Ok(())
    }

    fn init_normal_source(&self, url: &str) -> Result<()> {
        let mut command = Command::new("git");
        command.arg("init").arg("--quiet").arg(&self.root);
        run_git(command, "init source")?;
        self.set_source_origin(url)?;
        self.fetch_source_refs()?;
        self.checkout_source_default()?;
        self.ensure_source_exclude()?;
        Ok(())
    }

    fn set_source_origin(&self, url: &str) -> Result<()> {
        if url.trim().is_empty() {
            bail!("source URL must not be empty");
        }
        let output = Command::new("git")
            .arg("-C")
            .arg(&self.root)
            .args(["remote", "get-url", "origin"])
            .output()
            .context("read source remote")?;
        let has_origin = output.status.success();
        let current = String::from_utf8_lossy(&output.stdout);
        let mut command = Command::new("git");
        command.arg("-C").arg(&self.root).args(["remote"]);
        if has_origin {
            if current.trim() == url {
                return Ok(());
            }
            command.args(["set-url", "origin", url]);
        } else {
            command.args(["add", "origin", url]);
        }
        run_git(command, "configure source remote")
    }

    fn fetch_source_refs(&self) -> Result<()> {
        let mut command = Command::new("git");
        command.arg("-C").arg(&self.root).args([
            "fetch",
            "--prune",
            "--tags",
            "origin",
            "+refs/heads/*:refs/remotes/origin/*",
        ]);
        run_git(command, "fetch source")
    }

    fn checkout_source_default(&self) -> Result<()> {
        let _ = Command::new("git")
            .arg("-C")
            .arg(&self.root)
            .args(["remote", "set-head", "origin", "--auto"])
            .output();
        let branch = self
            .source_git_text(
                &self.root,
                ["symbolic-ref", "--short", "refs/remotes/origin/HEAD"],
            )
            .ok()
            .and_then(|value| value.trim().strip_prefix("origin/").map(str::to_owned))
            .or_else(|| {
                self.source_git_text(
                    &self.root,
                    [
                        "for-each-ref",
                        "--format=%(refname:short)",
                        "refs/remotes/origin",
                    ],
                )
                .ok()
                .and_then(|text| {
                    text.lines()
                        .map(str::trim)
                        .find(|line| *line != "origin/HEAD")
                        .and_then(|line| line.strip_prefix("origin/"))
                        .map(str::to_owned)
                })
            });
        let Some(branch) = branch else {
            return Ok(());
        };
        let mut command = Command::new("git");
        command.arg("-C").arg(&self.root).args([
            "checkout",
            "-B",
            &branch,
            &format!("origin/{branch}"),
        ]);
        run_git(command, "checkout source")
    }

    fn migrate_linked_source(&self, url: &str) -> Result<()> {
        let root_git = self.root.join(".git");
        let dirty = self.source_git_text(&self.root, ["status", "--porcelain"])?;
        if !dirty.trim().is_empty() {
            bail!(
                "source worktree has uncommitted changes; commit or discard them before migration"
            );
        }
        let head = self
            .source_git_text(&self.root, ["rev-parse", "HEAD"])?
            .trim()
            .to_owned();
        fs::remove_file(&root_git)?;
        self.init_normal_source(url)?;
        let mut command = Command::new("git");
        command
            .arg("-C")
            .arg(&self.root)
            .args(["reset", "--hard", &head]);
        run_git(command, "restore source commit")?;
        let _ = fs::remove_dir_all(self.source_cache());
        self.ensure_source_exclude()?;
        Ok(())
    }

    pub fn source_worktree(&self) -> Result<PathBuf> {
        let root_git = self.root.join(".git");
        if root_git.is_dir() {
            self.ensure_source_exclude()?;
            return Ok(self.root.clone());
        }
        if root_git.is_file() {
            let text = fs::read_to_string(&root_git)
                .with_context(|| format!("read {}", root_git.display()))?;
            if !text.contains(".arche/source.git/worktrees/root") {
                bail!("workspace root has a different .git pointer");
            }
            self.ensure_source_exclude()?;
            return Ok(self.root.clone());
        }
        let cache = self.source_cache();
        if !cache.join("HEAD").is_file() {
            bail!("source repository is missing; run `arche source fetch`");
        }
        let commit = self.source_git_text(&cache, ["rev-parse", "HEAD"])?;
        let commit = commit.trim();
        let parent = self
            .root
            .parent()
            .context("workspace root has no parent")?
            .to_path_buf();
        let temp = parent.join(format!(
            ".arche-worktree-{}-{}",
            std::process::id(),
            WORKTREE_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        if temp.exists() {
            fs::remove_dir_all(&temp)?;
        }
        let mut command = Command::new("git");
        command
            .args([
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "submodule.recurse=false",
            ])
            .arg("--git-dir")
            .arg(&cache)
            .args(["worktree", "add", "--detach", "--force"])
            .arg(&temp)
            .arg(commit);
        if let Err(error) = run_git(command, "create source worktree") {
            let _ = fs::remove_dir_all(&temp);
            return Err(error);
        }
        if temp.join(".arche").exists() {
            let _ = fs::remove_dir_all(&temp);
            bail!("source repository contains a .arche directory");
        }
        let gitfile = fs::read_to_string(temp.join(".git"))?;
        let admin = gitfile
            .trim()
            .strip_prefix("gitdir: ")
            .map(PathBuf::from)
            .context("source worktree has no gitdir pointer")?;
        for entry in fs::read_dir(&temp)? {
            let entry = entry?;
            if entry.file_name() == ".git" {
                continue;
            }
            let target = self.root.join(entry.file_name());
            if target.exists() {
                let _ = fs::remove_dir_all(&temp);
                bail!(
                    "source file collides with workspace data: {}",
                    target.display()
                );
            }
            fs::rename(entry.path(), target)?;
        }
        let worktrees = cache.join("worktrees");
        let final_admin = worktrees.join("root");
        if final_admin.exists() {
            fs::remove_dir_all(&final_admin)?;
        }
        fs::create_dir_all(&worktrees)?;
        fs::rename(&admin, &final_admin)?;
        fs::write(root_git, "gitdir: .arche/source.git/worktrees/root\n")?;
        fs::write(final_admin.join("gitdir"), "../../../.git\n")?;
        let _ = fs::remove_dir_all(&temp);
        self.ensure_source_exclude()?;
        Ok(self.root.clone())
    }

    pub fn source_checkout(&self, git_ref: &str) -> Result<()> {
        if git_ref.trim().is_empty() || git_ref.starts_with('-') || git_ref.contains('\0') {
            bail!("invalid git ref");
        }
        let worktree = self.source_worktree()?;
        let dirty = self.source_git_text(&worktree, ["status", "--porcelain"])?;
        if !dirty.trim().is_empty() {
            bail!("source worktree has uncommitted changes");
        }
        let ref_text = git_ref.trim();
        let commit = self
            .source_git_text(
                &worktree,
                [
                    "rev-parse",
                    "--verify",
                    &format!("refs/remotes/origin/{ref_text}^{{commit}}"),
                ],
            )
            .or_else(|_| {
                self.source_git_text(
                    &worktree,
                    ["rev-parse", "--verify", &format!("{ref_text}^{{commit}}")],
                )
            })?;
        let mut command = Command::new("git");
        command
            .arg("-C")
            .arg(&worktree)
            .args([
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "submodule.recurse=false",
            ])
            .args(["checkout", "--force", "--detach", commit.trim()]);
        run_git(command, "checkout source")?;
        Ok(())
    }

    pub fn source_status(&self) -> Result<String> {
        let root_git = self.root.join(".git");
        if !root_git.is_dir() && !root_git.is_file() {
            return Ok("no source worktree\n".to_owned());
        }
        self.source_git_text(&self.root, ["status", "--porcelain"])
    }

    fn sync_directories(
        &self,
        snapshot: &mut Snapshot,
        dir_paths: &BTreeSet<String>,
    ) -> Result<usize> {
        let technical = self.intern("technical")?;
        let root_list_qname = self.intern("technical/directory")?;
        let mut positions = HashMap::new();
        let prefix = "technical/directory/";
        for (qname, hash) in snapshot.entries().to_vec() {
            let text = self.resolve(qname)?;
            if !text.starts_with(prefix) {
                continue;
            }
            if let Object::TechnicalDirectory(value) = self.read(hash)? {
                positions.insert(text[prefix.len()..].to_owned(), value.position);
            }
            snapshot.remove(qname);
        }

        let mut dir_hashes = HashMap::new();
        for path in dir_paths {
            let qname = self.intern(&format!("technical/directory/{path}"))?;
            let parent = match parent_path(path) {
                Some(parent) => self.intern(&format!("technical/directory/{parent}"))?,
                None => technical,
            };
            let position = positions.get(path).copied().unwrap_or(ObjectHash::ZERO);
            let object = Object::TechnicalDirectory(TechnicalDirectory {
                qname,
                name: self.intern(path.rsplit('/').next().unwrap_or(path))?,
                parent,
                source: SourcePath {
                    path: self.intern(path)?,
                },
                children: ObjectHash::ZERO,
                position,
            });
            let hash = self.save_object(&object)?;
            snapshot.insert(qname, hash);
            dir_hashes.insert(path.clone(), (qname, hash));
        }

        for path in dir_paths {
            let children = dir_paths
                .iter()
                .filter(|child| parent_path(child) == Some(path.as_str()))
                .filter_map(|child| dir_hashes.get(child).map(|(_, hash)| *hash))
                .collect::<Vec<_>>();
            if children.is_empty() {
                continue;
            }
            let (dir_qname, dir_hash) = dir_hashes[path];
            let list_qname = self.intern(&format!("{}/children", self.resolve(dir_qname)?))?;
            let list = Object::ObjectList(ObjectList {
                qname: list_qname,
                name: self.intern("children")?,
                parent: dir_qname,
                items: children,
            });
            let list_hash = self.save_object(&list)?;
            snapshot.insert(list_qname, list_hash);
            let mut directory = self.read(dir_hash)?;
            if let Object::TechnicalDirectory(value) = &mut directory {
                value.children = list_hash;
            }
            let hash = self.save_object(&directory)?;
            snapshot.insert(dir_qname, hash);
            dir_hashes.insert(path.clone(), (dir_qname, hash));
        }

        let roots = dir_paths
            .iter()
            .filter(|path| parent_path(path).is_none())
            .filter_map(|path| dir_hashes.get(path).map(|(_, hash)| *hash))
            .collect::<Vec<_>>();
        let root_list = Object::ObjectList(ObjectList {
            qname: root_list_qname,
            name: self.intern("directory")?,
            parent: technical,
            items: roots,
        });
        let root_list_hash = self.save_object(&root_list)?;
        snapshot.insert(root_list_qname, root_list_hash);
        if let Some(root_hash) = snapshot.get(technical) {
            let mut root = self.read(root_hash)?;
            if let Object::TechnicalRoot(value) = &mut root {
                value.directory = root_list_hash;
            }
            let hash = self.save_object(&root)?;
            snapshot.insert(technical, hash);
        }
        Ok(dir_hashes.len())
    }

    /// Tracked files in the current source checkout.
    pub fn source_ls(&self) -> Result<Vec<String>> {
        let worktree = self.source_worktree()?;
        let output = Command::new("git")
            .arg("-C")
            .arg(&worktree)
            .args(["ls-files", "-z"])
            .output()
            .context("list source files")?;
        if !output.status.success() {
            bail!(
                "git ls-files failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        let mut files = String::from_utf8(output.stdout)?
            .split('\0')
            .filter(|path| !path.is_empty())
            .map(str::to_owned)
            .collect::<Vec<_>>();
        files.sort();
        Ok(files)
    }

    /// Read one tracked file from the current source checkout.
    pub fn source_cat(&self, path: &str) -> Result<String> {
        let relative = Path::new(path);
        if relative.is_absolute()
            || relative
                .components()
                .any(|component| !matches!(component, std::path::Component::Normal(_)))
        {
            bail!("invalid source path: {path}");
        }
        let worktree = self.source_worktree()?;
        let full = worktree.join(relative);
        fs::read_to_string(&full).with_context(|| format!("read source file {}", full.display()))
    }

    pub fn source_sync(&self) -> Result<usize> {
        let _ = self.source_worktree()?;
        let output = self.source_git_bytes(&self.root, ["ls-files", "-z"])?;
        let mut snapshot = self.editable_worktree_snapshot()?;
        let files_qname = self.intern("technical/file")?;
        let files_hash = snapshot
            .get(files_qname)
            .context("technical/file list not found")?;
        let mut file_list = match self.read(files_hash)? {
            Object::ObjectList(value) => value,
            other => bail!("technical/file is {}", other.kind().name()),
        };
        let root_symbol = self.intern("root")?;
        let base_commit = snapshot
            .get(root_symbol)
            .and_then(|hash| self.read(hash).ok())
            .and_then(|object| match object {
                Object::Root(value) => Some(value.source_commit),
                _ => None,
            })
            .unwrap_or(GitCommit::ZERO);
        let head_commit = self.source_head_commit()?;
        let renames = if base_commit.is_zero() || base_commit == head_commit {
            HashMap::new()
        } else {
            self.source_renames(base_commit, head_commit)?
        };

        let mut tracked = BTreeSet::new();
        for chunk in output.split(|byte| *byte == 0) {
            if chunk.is_empty() {
                continue;
            }
            let path = std::str::from_utf8(chunk)?;
            if path.starts_with(".arche/") || path == ".arche" {
                continue;
            }
            tracked.insert(path.to_owned());
        }

        let mut dir_paths = BTreeSet::new();
        for path in &tracked {
            let mut parent = parent_path(path);
            while let Some(dir) = parent {
                dir_paths.insert(dir.to_owned());
                parent = parent_path(dir);
            }
        }
        self.sync_directories(&mut snapshot, &dir_paths)?;

        let mut removed = 0;
        for (qname, hash) in snapshot.entries().to_vec() {
            let Ok(Object::TechnicalFile(file)) = self.read(hash) else {
                continue;
            };
            let path = self.resolve(file.source.path)?;
            if !tracked.contains(&path) {
                file_list.items.retain(|item| *item != hash);
                snapshot.remove(qname);
                removed += 1;
            }
        }

        let mut count = 0;
        for path in &tracked {
            let qname_text = format!("technical/file/{path}");
            let qname = self.intern(&qname_text)?;
            let source_path = self.intern(path)?;
            let renamed_from = renames.get(path);
            let mut position = match snapshot.get(qname).and_then(|hash| self.read(hash).ok()) {
                Some(Object::TechnicalFile(value)) => value.position,
                _ => ObjectHash::ZERO,
            };
            if position.is_zero()
                && let Some(old_path) = renamed_from
            {
                let old_qname = self.intern(&format!("technical/file/{old_path}"))?;
                if let Some(old_hash) = snapshot.get(old_qname)
                    && let Object::TechnicalFile(old) = self.read(old_hash)?
                {
                    position = old.position;
                    file_list.items.retain(|item| *item != old_hash);
                    snapshot.remove(old_qname);
                }
            }
            let file = Object::TechnicalFile(TechnicalFile {
                qname,
                name: self.intern(path.rsplit('/').next().unwrap_or(path))?,
                parent: files_qname,
                source: SourcePath { path: source_path },
                entities: ObjectHash::ZERO,
                position,
            });
            let hash = self.save_object(&file)?;
            if let Some(old) = snapshot.get(qname) {
                file_list.items.retain(|item| *item != old);
            }
            if !file_list.items.contains(&hash) {
                file_list.items.push(hash);
            }
            snapshot.insert(qname, hash);
            count += 1;
        }
        let files_hash = self.save_object(&Object::ObjectList(file_list))?;
        snapshot.insert(files_qname, files_hash);
        let technical = self.intern("technical")?;
        if let Some(root_hash) = snapshot.get(technical) {
            let mut root = self.read(root_hash)?;
            if let Object::TechnicalRoot(value) = &mut root {
                value.file = files_hash;
                let root_hash = self.save_object(&root)?;
                snapshot.insert(technical, root_hash);
            }
        }
        if let Some(root_hash) = snapshot.get(root_symbol) {
            let mut root = self.read(root_hash)?;
            if let Object::Root(value) = &mut root {
                value.source_commit = head_commit;
                let root_hash = self.save_object(&root)?;
                snapshot.insert(root_symbol, root_hash);
            }
        }
        self.write_snapshot(SnapshotName::Worktree, &snapshot)?;
        let _ = removed;
        Ok(count)
    }

    pub fn source_changes(&self, base: Option<&str>) -> Result<String> {
        let head = self.source_git_text(&self.root, ["rev-parse", "HEAD"])?;
        let head = head.trim();
        let base = match base {
            Some(base) => self
                .source_git_text(&self.root, ["rev-parse", base])?
                .trim()
                .to_owned(),
            None => {
                let snapshot = self.worktree_snapshot()?;
                let root_symbol = self.intern("root")?;
                let commit = snapshot
                    .get(root_symbol)
                    .and_then(|hash| self.read(hash).ok())
                    .and_then(|object| match object {
                        Object::Root(value) => Some(value.source_commit),
                        _ => None,
                    })
                    .unwrap_or(GitCommit::ZERO);
                if commit.is_zero() {
                    let output = self.source_git_bytes(&self.root, ["ls-files", "-z"])?;
                    let mut text = String::new();
                    for chunk in output.split(|byte| *byte == 0) {
                        if chunk.is_empty() {
                            continue;
                        }
                        text.push_str("A\t");
                        text.push_str(std::str::from_utf8(chunk)?);
                        text.push('\n');
                    }
                    return Ok(text);
                }
                git_commit_hex(commit)
            }
        };
        if base == head {
            return Ok(String::new());
        }
        let ancestor = Command::new("git")
            .arg("-C")
            .arg(&self.root)
            .args(["merge-base", "--is-ancestor", &base, head])
            .status()
            .context("run git merge-base")?
            .success();
        if !ancestor {
            let output = self.source_git_bytes(&self.root, ["ls-files", "-z"])?;
            let mut text = String::new();
            for chunk in output.split(|byte| *byte == 0) {
                if chunk.is_empty() {
                    continue;
                }
                text.push_str("A\t");
                text.push_str(std::str::from_utf8(chunk)?);
                text.push('\n');
            }
            return Ok(text);
        }
        let range = format!("{base}..{head}");
        let output =
            self.source_git_text(&self.root, ["diff", "--name-status", "-M", range.as_str()])?;
        let mut text = String::new();
        for line in output.lines() {
            let fields = line.split('\t').collect::<Vec<_>>();
            match fields.as_slice() {
                [status, path]
                    if status.starts_with('A')
                        || status.starts_with('M')
                        || status.starts_with('D') =>
                {
                    text.push_str(&format!("{}\t{path}\n", &status[..1]));
                }
                [status, old, new] if status.starts_with('R') => {
                    text.push_str(&format!("R\t{old}\t{new}\n"));
                }
                _ => {}
            }
        }
        Ok(text)
    }

    fn source_head_commit(&self) -> Result<GitCommit> {
        let text = self.source_git_text(&self.root, ["rev-parse", "HEAD"])?;
        parse_git_commit(text.trim())
    }

    fn source_renames(&self, base: GitCommit, head: GitCommit) -> Result<HashMap<String, String>> {
        let range = format!("{}..{}", git_commit_hex(base), git_commit_hex(head));
        let output =
            self.source_git_text(&self.root, ["diff", "--name-status", "-M", range.as_str()])?;
        let mut renames = HashMap::new();
        for line in output.lines() {
            let fields = line.split('\t').collect::<Vec<_>>();
            if let [status, old, new] = fields.as_slice()
                && status.starts_with('R')
            {
                renames.insert(new.to_string(), old.to_string());
            }
        }
        Ok(renames)
    }

    pub fn add_file(&self, path: &str) -> Result<()> {
        let snapshot = self.worktree_snapshot()?;
        let file_qname = self.intern(&format!("technical/file/{path}"))?;
        let source_path = self.intern(path)?;
        let mut selected = BTreeSet::new();
        selected.insert(file_qname);
        for (qname, hash) in snapshot.entries() {
            let object = self.read(*hash)?;
            if object_file(&object) == Some(file_qname)
                || object_source_path(&object) == Some(source_path)
            {
                selected.insert(*qname);
            }
        }
        for _ in 0..64 {
            let mut changed = false;
            let hashes = selected
                .iter()
                .filter_map(|qname| snapshot.get(*qname))
                .collect::<HashSet<_>>();
            for qname in selected.clone() {
                if let Some(hash) = snapshot.get(qname) {
                    let object = self.read(hash)?;
                    let parent = object.parent();
                    if !parent.is_zero()
                        && snapshot.get(parent).is_some()
                        && selected.insert(parent)
                    {
                        changed = true;
                    }
                    for (_, value) in doc_fields(&object) {
                        let DocFieldValue::Ref(value) = value else {
                            continue;
                        };
                        if value.is_zero() {
                            continue;
                        }
                        let doc = self.read(value)?;
                        if selected.insert(doc.qname()) {
                            changed = true;
                        }
                    }
                }
            }
            for (qname, hash) in snapshot.entries() {
                if selected.contains(qname) {
                    continue;
                }
                let object = self.read(*hash)?;
                if matches!(
                    object,
                    Object::ObjectList(_)
                        | Object::DocumentList(_)
                        | Object::DocumentParagraphList(_)
                ) && object
                    .references()
                    .iter()
                    .any(|reference| hashes.contains(reference))
                    && selected.insert(*qname)
                {
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        let mut qnames = selected
            .iter()
            .map(|qname| self.resolve(*qname))
            .collect::<Result<Vec<_>>>()?;
        qnames.push("technical/file".to_owned());
        qnames.push("technical/directory".to_owned());
        qnames.push("technical".to_owned());
        let mut parent = parent_path(path);
        while let Some(dir) = parent {
            let qname = format!("technical/directory/{dir}");
            qnames.push(qname.clone());
            qnames.push(format!("{qname}/children"));
            parent = parent_path(dir);
        }
        self.add(&qnames)
    }

    pub fn add_directory(&self, path: &str) -> Result<()> {
        let qname = format!("technical/directory/{path}");
        if self
            .worktree_snapshot()?
            .get(SymbolHash::of(&qname))
            .is_none()
        {
            bail!("directory {path} is not tracked");
        }
        self.add(&[qname])
    }

    pub fn unstage_file(&self, path: &str) -> Result<()> {
        self.unstage(&[
            format!("technical/file/{path}"),
            "technical/file".to_owned(),
            "technical".to_owned(),
        ])
    }

    pub fn unstage_directory(&self, path: &str) -> Result<()> {
        self.unstage(&[
            format!("technical/directory/{path}"),
            "technical/file".to_owned(),
            "technical".to_owned(),
        ])
    }

    fn source_cache(&self) -> PathBuf {
        self.dir.join("source.git")
    }

    /// Move the pre-rename `.arche/source` bare cache to `.arche/source.git`
    /// and update the workspace `.git` pointer.
    fn migrate_source_cache(&self) -> Result<()> {
        let old = self.dir.join("source");
        let new = self.dir.join("source.git");
        if old.is_dir() && !new.exists() {
            fs::rename(&old, &new)
                .with_context(|| format!("rename {} to {}", old.display(), new.display()))?;
        }
        let root_git = self.root.join(".git");
        if let Ok(text) = fs::read_to_string(&root_git)
            && text.contains(".arche/source/worktrees/root")
        {
            fs::write(&root_git, "gitdir: .arche/source.git/worktrees/root\n")?;
        }
        Ok(())
    }

    fn ensure_source_exclude(&self) -> Result<()> {
        let root_git = self.root.join(".git");
        let git_dir = if root_git.is_dir() {
            root_git
        } else {
            self.source_cache()
        };
        let info = git_dir.join("info");
        fs::create_dir_all(&info)?;
        let path = info.join("exclude");
        let mut text = fs::read_to_string(&path).unwrap_or_default();
        if !text.lines().any(|line| line.trim() == ".arche/") {
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(".arche/\n");
        }
        fs::write(path, text)?;

        // `.gitignore` is the tracked, project-visible place for this rule.
        let gitignore = self.root.join(".gitignore");
        let mut ignore = fs::read_to_string(&gitignore).unwrap_or_default();
        if !ignore.lines().any(|line| line.trim() == ".arche/") {
            if !ignore.is_empty() && !ignore.ends_with('\n') {
                ignore.push('\n');
            }
            ignore.push_str(".arche/\n");
            fs::write(&gitignore, ignore)?;
        }

        // `.git/info/exclude` remains a local fallback. Also install a hook so
        // even `git add -f .arche` cannot commit arche data into source.
        let hooks = git_dir.join("hooks");
        fs::create_dir_all(&hooks)?;
        let hook = hooks.join("pre-commit");
        fs::write(
            &hook,
            "#!/bin/sh\n\
             if git diff --cached --name-only | grep -q '^\\.arche/'; then\n\
             \tprintf '%s\\n' 'refusing to commit .arche/: Arche data is not source' >&2\n\
             \texit 1\n\
             fi\n",
        )?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut permissions = fs::metadata(&hook)?.permissions();
            permissions.set_mode(0o755);
            fs::set_permissions(&hook, permissions)?;
        }
        Ok(())
    }

    fn source_git_text<const N: usize>(&self, cwd: &Path, args: [&str; N]) -> Result<String> {
        let mut command = Command::new("git");
        command.arg("-C").arg(cwd).args(args);
        let output = command.output().context("run git")?;
        if !output.status.success() {
            bail!(
                "git failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        String::from_utf8(output.stdout).context("git output is not UTF-8")
    }

    fn source_git_bytes<const N: usize>(&self, cwd: &Path, args: [&str; N]) -> Result<Vec<u8>> {
        let mut command = Command::new("git");
        command.arg("-C").arg(cwd).args(args);
        let output = command.output().context("run git")?;
        if !output.status.success() {
            bail!(
                "git failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        Ok(output.stdout)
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
            Object::TechnicalModule(_) => {}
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

    pub fn comment_list(&self, target: Option<&str>, open_only: bool) -> Result<Vec<Comment>> {
        let branch = self.current_branch()?;
        self.comments.list(&branch, target, open_only)
    }

    pub fn comment_list_on(
        &self,
        branch: &str,
        target: Option<&str>,
        open_only: bool,
    ) -> Result<Vec<Comment>> {
        self.comments.list(branch, target, open_only)
    }

    /// List comments for the current branch on `target` and every qname below
    /// it, including field and anchored-position comments.
    pub fn comment_list_subtree(&self, target: &str, open_only: bool) -> Result<Vec<Comment>> {
        let branch = self.current_branch()?;
        self.comments.list_subtree(&branch, target, open_only)
    }

    pub fn comment_clear(&self, target: Option<&str>) -> Result<usize> {
        let branch = self.current_branch()?;
        self.comments.clear(&branch, target)
    }

    pub fn comment_resolve(&self, id: u64, conclusion: &str, agent: &str) -> Result<Comment> {
        self.comments.resolve(id, conclusion, agent)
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
        if !matches!(
            self.read(parent_hash)?,
            Object::TechnicalSystem(_) | Object::TechnicalModule(_)
        ) {
            bail!("{parent_qname} cannot contain a layer");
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
        let (owner_qname, field, parent, namespace, qname_text) =
            self.code_type_owner(parent_qname, namespace_qname, name, "types")?;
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
            Ok((
                parent.to_owned(),
                inner_field,
                parent_symbol,
                SymbolHash::ZERO,
                format!("{parent}/{name}"),
            ))
        } else if let Some(namespace) = namespace_qname {
            let namespace_symbol = self.intern(namespace)?;
            Ok((
                namespace.to_owned(),
                "entities",
                SymbolHash::ZERO,
                namespace_symbol,
                format!("{namespace}/{name}"),
            ))
        } else {
            bail!("code type requires --parent or --namespace")
        }
    }

    pub fn create_technical_struct(
        &self,
        parent_qname: Option<&str>,
        namespace_qname: Option<&str>,
        name: &str,
    ) -> Result<(SymbolHash, ObjectHash)> {
        validate_local_name(name)?;
        let (owner_qname, field, parent, namespace, qname_text) =
            self.code_type_owner(parent_qname, namespace_qname, name, "types")?;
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
        let (owner_qname, field, parent, namespace, qname_text) =
            self.code_type_owner(parent_qname, namespace_qname, name, "types")?;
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
        let (owner_qname, field, parent, namespace, qname_text) =
            self.code_type_owner(parent_qname, namespace_qname, name, "types")?;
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
        let (owner_qname, field, parent, namespace, qname_text) =
            self.code_type_owner(parent_qname, namespace_qname, name, "types")?;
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
        self.append_to_list(&mut snapshot, namespace_qname, "children", hash)?;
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
        if snapshot.get(function).is_none() {
            bail!("{function_qname} not found");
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

    pub fn search(
        &self,
        query: Option<&str>,
        kinds: &[String],
        has_design: bool,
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
            result.push((*hash, object));
        }
        Ok(result)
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
                    for hash in value.systems().as_slice() {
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
                    for hash in value.directories().as_slice() {
                        if !matches!(self.read(*hash), Ok(Object::InteractionFlowDirectory(_))) {
                            errors.push(format!("{qname}.directories: non-directory member"));
                        }
                    }
                    for hash in value.flows().as_slice() {
                        if !matches!(self.read(*hash), Ok(Object::InteractionFlow(_))) {
                            errors.push(format!("{qname}.flows: non-flow member"));
                        }
                    }
                }
                Object::InteractionFlowDirectory(value) => {
                    let parent = self.resolve(value.parent())?;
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
                    for hash in value.directories().as_slice() {
                        if !matches!(self.read(*hash), Ok(Object::InteractionFlowDirectory(_))) {
                            errors.push(format!("{qname}.directories: non-directory member"));
                        }
                    }
                    for hash in value.flows().as_slice() {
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
                    }
                    for hash in value.top_level().as_slice() {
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
                        let entry = self.resolve(value.entry())?;
                        if self.find_by_qname(&entry).is_err() {
                            errors.push(format!("{qname}.entry: missing {entry}"));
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
                        if self.find_by_qname(&tooltip.anchor).is_err() {
                            errors.push(format!(
                                "{qname}.properties.anchor: missing {}",
                                tooltip.anchor
                            ));
                        }
                    }
                    if matches!(
                        kind,
                        InteractionElementKind::Menu | InteractionElementKind::Notification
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
                                "{qname}.parent: menu/notification host must be a page, panel or dialog"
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
                        value.children().as_slice(),
                        allow_panel,
                        &mut errors,
                    );
                    if value.display_name().trim().is_empty() {
                        errors.push(format!("{qname}.display_name: must not be empty"));
                    }
                    if !kind.is_container() && !value.children().as_slice().is_empty() {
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
                    if value.elements().as_slice().is_empty() {
                        errors.push(format!("{qname}.elements: must not be empty"));
                    }
                    if value.description().trim().is_empty() {
                        errors.push(format!("{qname}.description: must not be empty"));
                    }
                    let mut has_element = false;
                    for hash in value.elements().as_slice() {
                        match self.read(*hash) {
                            Ok(Object::InteractionElement(element)) => {
                                if !element.kind().is_container() {
                                    has_element = true;
                                }
                            }
                            Ok(
                                Object::InteractionFlow(_) | Object::InteractionFlowDirectory(_),
                            ) => {
                                errors.push(format!("{qname}.elements: structural reference"));
                            }
                            Ok(_) => {}
                            Err(_) => errors.push(format!("{qname}.elements: dangling reference")),
                        }
                    }
                    if !has_element {
                        errors.push(format!("{qname}.elements: must include a basic element"));
                    }
                }
                _ => {}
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
                    .map(|value| Ok(self.resolve(self.read(*value)?.qname())?))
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

    fn bootstrap(&self) -> Result<()> {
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
        write_head_file(&self.dir, &format!("ref: {MAIN_REF}\n")).with_context(|| "write HEAD")?;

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

    pub fn reset_paths(&self, qnames: &[String]) -> Result<()> {
        self.unstage(qnames)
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
        match item.get("type").and_then(Value::as_str) {
            Some("topic") => {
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
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;
    use std::sync::{Arc, Barrier};
    use std::thread;
    use std::time::Duration;

    use tempfile::TempDir;

    use super::*;

    #[test]
    fn init_creates_roots_and_commit() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let commit = repo.head().unwrap();
        assert_eq!(commit.message, "init");
        assert!(repo.find_by_qname("technical").is_ok());
        assert!(repo.find_by_qname("requirement").is_ok());
        assert!(repo.find_by_qname("concept").is_ok());
    }

    /// The two answers a caller that has to undo a failed initialisation needs apart:
    /// "this call made the directory" and "somebody else did", from one atomic step.
    #[test]
    fn a_claim_on_a_directory_that_holds_a_repository_is_not_the_one_that_makes_it() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init_claiming(temp.path(), None)
            .unwrap()
            .unwrap();
        repo.create_technical_system("kept").unwrap();
        repo.add_all().unwrap();
        let kept = repo.commit_index("kept", false).unwrap();

        // The directory is there, so no second call may think it made it - and the
        // repository the first call built stays exactly as it is.
        assert!(
            Repository::init_claiming(temp.path(), None)
                .unwrap()
                .is_none(),
            "a second claim reported that it made a directory that was already there"
        );
        let reopened = Repository::open(temp.path()).unwrap();
        assert_eq!(reopened.head_commit().unwrap(), kept);
        assert_eq!(
            reopened.current_branch().unwrap(),
            repo.current_branch().unwrap()
        );

        // `init_with_source` keeps answering the same way for its callers.
        let error = Repository::init(temp.path()).unwrap_err();
        assert!(
            format!("{error:#}").contains("already exists"),
            "a second init failed for another reason: {error:#}"
        );
    }

    /// A claim that could not be filled is taken back: the error an initialisation
    /// returns asks the caller to run it again, and a rerun is answered `already
    /// exists` by the directory the failed one left, which `Repository::open` then
    /// accepts as a repository - nothing tells it apart from a finished one.
    #[test]
    fn an_initialisation_that_fails_after_its_claim_takes_the_directory_back() {
        let temp = TempDir::new().unwrap();
        let claim = Initialisation::claim(temp.path()).unwrap().unwrap();
        // Make a step after the claim fail: the skeleton cannot be built around a
        // record that is a file where its store directory belongs.
        fs::write(claim.dir().join("objects"), b"").unwrap();
        let error = claim.fill(temp.path(), None).unwrap_err();
        assert!(
            format!("{error:#}").contains("objects"),
            "the initialisation failed for another reason: {error:#}"
        );
        assert!(
            !temp.path().join(ARCHE_DIR).exists(),
            "a failed initialisation left the repository directory it made behind"
        );
        // The rerun its error asks for works, instead of answering already exists.
        assert!(Repository::init(temp.path()).is_ok());
    }

    /// The same for the last step of the build: the bootstrap commit is written after
    /// the skeleton, and a failure there has the same leftover to take back.
    #[test]
    fn an_initialisation_that_fails_to_bootstrap_takes_the_directory_back() {
        let temp = TempDir::new().unwrap();
        let claim = Initialisation::claim(temp.path()).unwrap().unwrap();
        // `config` is published by a rename, which cannot land on a directory.
        fs::create_dir(claim.dir().join("config")).unwrap();
        let error = claim.fill(temp.path(), None).unwrap_err();
        assert!(
            format!("{error:#}").contains("config"),
            "the initialisation failed for another reason: {error:#}"
        );
        assert!(
            !temp.path().join(ARCHE_DIR).exists(),
            "a failed initialisation left the repository directory it made behind"
        );
        assert!(Repository::init(temp.path()).is_ok());
    }

    /// The failure path above is the one the guard sees. An initialisation killed
    /// between its claim and its bootstrap commit never reaches that path: the
    /// `.arche` it made stays, its lease is released by the kernel, and no head is
    /// ever written. That leftover is nobody's repository, so the rerun fills it
    /// instead of answering `already exists` - and opening it says what it is
    /// instead of failing on a head that was never there.
    #[test]
    fn an_initialisation_that_was_killed_is_filled_by_the_rerun() {
        let temp = TempDir::new().unwrap();
        let dir = temp.path().join(ARCHE_DIR);
        // What a killed `arche init` leaves after its claim: the directory with the
        // skeleton it was building, the lease file it held (free again), and no head.
        for child in ["objects", "symbols", "commits", "refs/heads", "tmp"] {
            fs::create_dir_all(dir.join(child)).unwrap();
        }
        fs::write(dir.join(INITIALISATION_LEASE), b"").unwrap();

        let error = Repository::open(temp.path()).expect_err("a claim was opened as a repository");
        assert!(
            format!("{error:#}").contains("never finished"),
            "an unfinished initialisation was reported as something else: {error:#}"
        );

        let repo = Repository::init(temp.path()).expect("the rerun the leftover asks for");
        assert!(repo.head_commit().is_ok(), "the rerun left no head");
        assert!(
            !dir.join(INITIALISATION_LEASE).exists(),
            "a finished initialisation left its lease behind"
        );
        assert!(Repository::open(temp.path()).is_ok());

        // The same leftover as an initialisation killed between `create_dir` and its
        // lease: no lease file, still no head. It is filled the same way.
        let temp = TempDir::new().unwrap();
        fs::create_dir(temp.path().join(ARCHE_DIR)).unwrap();
        assert!(Repository::init(temp.path()).is_ok());
    }

    /// The window a claim has to cover does not end at the bootstrap commit:
    /// `bootstrap` publishes that commit first and the two snapshot tables after it,
    /// so a kill in between leaves a directory holding a head ref, the objects the
    /// commit names and no tables. It is still a claim - the build takes its lease
    /// down only after the tables - so the rerun fills it instead of answering
    /// `already exists`, and opening it says what it is instead of reading the
    /// missing tables as an empty repository.
    #[test]
    fn a_claim_killed_after_the_bootstrap_commit_is_filled_by_the_rerun() {
        let temp = TempDir::new().unwrap();
        let dir = temp.path().join(ARCHE_DIR);
        let repo = Repository::init(temp.path()).unwrap();
        drop(repo);
        // What the kill leaves: the commit and its objects are published, the tables
        // are not, and the lease is still there with nobody holding it.
        fs::remove_file(dir.join("index")).unwrap();
        fs::remove_file(dir.join("worktree")).unwrap();
        fs::write(dir.join(INITIALISATION_LEASE), b"").unwrap();

        let error = Repository::open(temp.path()).expect_err("a half-published build was opened");
        assert!(
            format!("{error:#}").contains("never finished"),
            "the leftover of a half-published build was reported as something else: {error:#}"
        );

        let repo = Repository::init(temp.path()).expect("the rerun the leftover asks for");
        assert!(repo.head_commit().is_ok(), "the rerun left no head");
        assert!(
            !repo.index_snapshot().unwrap().is_empty(),
            "the rerun left the tables unpublished"
        );
        assert!(
            !dir.join(INITIALISATION_LEASE).exists(),
            "a finished initialisation left its lease behind"
        );
        assert!(Repository::open(temp.path()).is_ok());
    }

    /// `arche init` in a directory that already holds a repository is answered
    /// `already exists` whatever state that repository is in, and it writes nothing to
    /// find that out: a read-only checkout - the source of a local `arche clone`, a
    /// shared mirror - has no lease to take and no `init.lock` to create, so a claim
    /// that looked only after locking would answer with the lock file's error instead
    /// of the repository's answer.
    #[test]
    fn a_repository_that_cannot_be_written_is_answered_already_exists() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        drop(repo);
        // What a lease this process cannot open looks like: the ordering is the point,
        // nothing may try to open it in a repository at all.
        fs::create_dir(temp.path().join(ARCHE_DIR).join(INITIALISATION_LEASE)).unwrap();

        let error = Repository::init(temp.path()).unwrap_err();
        assert!(
            format!("{error:#}").contains("already exists"),
            "a repository was not answered `already exists`: {error:#}"
        );
        assert!(
            !format!("{error:#}").contains("lock"),
            "a claim wrote into a repository it may not fill: {error:#}"
        );
        assert!(Repository::open(temp.path()).is_ok());
    }

    /// A claim another initialisation still holds is not taken over: the lease says
    /// the directory has an owner, and that owner is filling it right now.
    #[test]
    fn a_claim_another_initialisation_holds_is_not_taken_over() {
        let temp = TempDir::new().unwrap();
        let dir = temp.path().join(ARCHE_DIR);
        fs::create_dir(&dir).unwrap();
        let held = lock_file(&dir.join(INITIALISATION_LEASE)).unwrap();
        assert!(
            Repository::init_claiming(temp.path(), None)
                .unwrap()
                .is_none(),
            "a claim took over a directory another initialisation is filling"
        );
        drop(held);
        assert!(
            Repository::init_claiming(temp.path(), None)
                .unwrap()
                .is_some(),
            "a claim did not take over the directory its owner gave up"
        );
    }

    /// A repository whose head ref is gone still has the tables its build published
    /// and no lease: that is damage to a repository, not the leftover of a build, and
    /// an initialisation that filled it would take its history with it.
    #[test]
    fn a_repository_whose_head_ref_is_gone_is_not_taken_over() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let branch = repo.current_branch().unwrap();
        drop(repo);
        fs::remove_file(temp.path().join(ARCHE_DIR).join("refs/heads").join(branch)).unwrap();

        assert!(
            Repository::init_claiming(temp.path(), None)
                .unwrap()
                .is_none(),
            "an initialisation took over a repository whose head ref is gone"
        );
        let error = Repository::init(temp.path()).unwrap_err();
        assert!(
            format!("{error:#}").contains("already exists"),
            "a second init failed for another reason: {error:#}"
        );
        assert!(
            Repository::open(temp.path()).is_ok(),
            "a repository that lost its head ref was reported as an unfinished initialisation"
        );
    }

    /// Opening a repository is a read, and the sweep it runs is maintenance: a
    /// `tmp/` that cannot be swept - a read-only checkout, a shared mirror - must not
    /// make every command fail. `gc` runs the same sweep and is where its failure is
    /// reported.
    #[test]
    fn opening_a_repository_that_cannot_be_swept_still_opens_it() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let tmp = temp.path().join(ARCHE_DIR).join("tmp");
        drop(repo);
        // What a `tmp/` the sweep cannot lock looks like: `sweep.lock` is not a file
        // it can open.
        fs::remove_file(tmp.join("sweep.lock")).unwrap();
        fs::create_dir(tmp.join("sweep.lock")).unwrap();

        let reopened = Repository::open(temp.path())
            .expect("a repository whose tmp cannot be swept became unreadable");
        assert!(reopened.head_commit().is_ok());
        let error = reopened
            .gc()
            .expect_err("a sweep that cannot run was reported");
        assert!(
            format!("{error:#}").contains("sweep.lock"),
            "gc failed for another reason: {error:#}"
        );
    }

    #[test]
    fn snapshot_reads_share_one_decode_until_the_file_changes() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let first = repo.worktree_snapshot().unwrap();
        assert!(Arc::ptr_eq(&first, &repo.worktree_snapshot().unwrap()));

        repo.create_requirement_story("shared").unwrap();
        let rewritten = repo.worktree_snapshot().unwrap();
        assert!(!Arc::ptr_eq(&first, &rewritten));
        assert!(
            rewritten
                .get(SymbolHash::of("requirement/story/shared"))
                .is_some()
        );
    }

    #[test]
    fn snapshot_cache_sees_writes_from_other_handles() {
        let temp = TempDir::new().unwrap();
        let reader = Repository::init(temp.path()).unwrap();
        let technical = reader.find_by_qname("technical").unwrap();

        // A second handle stands in for another process that rewrites the
        // worktree snapshot; the reader must not keep serving its cached copy.
        let writer = Repository::open(temp.path()).unwrap();
        writer.create_requirement_story("cached").unwrap();
        drop(writer);

        assert!(reader.find_by_qname("requirement/story/cached").is_ok());
        assert_eq!(reader.find_by_qname("technical").unwrap(), technical);
    }

    /// Two requests that append to the same field are two read-modify-writes of
    /// one table. The second one has to read the field with the first item in it,
    /// instead of publishing the field it read before the first append: that
    /// would drop the earlier item while both requests report success.
    #[test]
    fn concurrent_appends_to_one_field_keep_both_items() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        repo.create_requirement_story("order-story").unwrap();
        drop(repo);

        let root = temp.path().to_path_buf();
        let start = Arc::new(Barrier::new(3));
        let append = |text: &'static str| {
            let root = root.clone();
            let start = Arc::clone(&start);
            thread::spawn(move || {
                let repo = Repository::open(&root).unwrap();
                // Both requests have the repository open before either writes.
                start.wait();
                repo.doc_list_item_add("requirement/story/order-story", "requirement", text)
                    .unwrap();
            })
        };
        let first = append("first");
        let second = append("second");
        start.wait();
        first.join().unwrap();
        second.join().unwrap();

        let repo = Repository::open(&root).unwrap();
        let hash = repo.find_by_qname("requirement/story/order-story").unwrap();
        let Object::RequirementStory(story) = repo.read(hash).unwrap() else {
            panic!("not a story");
        };
        let mut items = story.requirement().to_vec();
        items.sort();
        assert_eq!(
            items,
            ["first".to_owned(), "second".to_owned()],
            "the later request published the field it read before the earlier one"
        );
    }

    /// Two requests that add a module to the same system each create a module
    /// entry and rewrite the parent system's module list. The second one has to
    /// read the list with the first module in it, instead of publishing the list
    /// it read: that would keep its own module entry in the table while no list
    /// points at it - found by name, absent from every structure query, and
    /// collected by `gc`.
    #[test]
    fn concurrent_module_creations_keep_both_modules() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        repo.create_technical_system("app").unwrap();
        drop(repo);

        let root = temp.path().to_path_buf();
        let start = Arc::new(Barrier::new(3));
        let create = |name: &'static str| {
            let root = root.clone();
            let start = Arc::clone(&start);
            thread::spawn(move || {
                let repo = Repository::open(&root).unwrap();
                start.wait();
                repo.create_technical_module("technical/app", name).unwrap();
            })
        };
        let first = create("first");
        let second = create("second");
        start.wait();
        first.join().unwrap();
        second.join().unwrap();

        let repo = Repository::open(&root).unwrap();
        let parent = repo.find_by_qname("technical/app").unwrap();
        let Object::TechnicalSystem(system) = repo.read(parent).unwrap() else {
            panic!("technical/app is not a system");
        };
        let modules = match repo.read(system.modules().get()).unwrap() {
            Object::ObjectList(list) => {
                let mut modules = list
                    .items()
                    .iter()
                    .map(|item| repo.resolve(repo.read(*item).unwrap().qname()).unwrap())
                    .collect::<Vec<_>>();
                modules.sort();
                modules
            }
            other => panic!("modules is {}", other.kind().name()),
        };
        assert_eq!(
            modules,
            [
                "technical/app/first".to_owned(),
                "technical/app/second".to_owned()
            ],
            "the parent system lists only the module the later request created"
        );
        assert!(repo.find_by_qname("technical/app/first").is_ok());
        assert!(repo.find_by_qname("technical/app/second").is_ok());
    }

    /// An operation saves the objects it creates before it publishes the entries
    /// that point at them, and `gc` deletes every object no table or commit
    /// mentions. The pass therefore has to wait for the operation: the bytes it
    /// would delete cannot be recovered, and the entry that lands afterwards
    /// points at nothing.
    #[test]
    fn gc_waits_for_an_operation_that_has_not_published_its_objects_yet() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        repo.create_requirement_story("order-story").unwrap();
        drop(repo);
        let root = temp.path().to_path_buf();

        let (saved_tx, saved) = mpsc::channel();
        let (publish_tx, publish) = mpsc::channel();
        let writer = {
            let root = root.clone();
            thread::spawn(move || {
                let repo = Repository::open(&root).unwrap();
                // What a rebase, a bootstrap or a transport does: hold collection
                // off, save the records, and publish the reference to them later.
                let _write = repo.write_guard().unwrap();
                let qname = repo.intern("requirement/story/draft").unwrap();
                let hash = repo
                    .save_object(&Object::ObjectList(ObjectList {
                        qname,
                        name: repo.intern("draft").unwrap(),
                        parent: repo.intern("requirement/story").unwrap(),
                        items: Vec::new(),
                    }))
                    .unwrap();
                saved_tx.send(()).unwrap();
                publish.recv().unwrap();
                // Publishing the entry is a separate step; the object is on disk
                // and unreferenced until it lands.
                let mut edit = repo.editable_worktree_snapshot().unwrap();
                edit.insert(qname, hash);
                repo.write_snapshot(SnapshotName::Worktree, &edit).unwrap();
                hash
            })
        };
        saved.recv().unwrap();

        let collected = Arc::new(AtomicBool::new(false));
        let collector = {
            let root = root.clone();
            let collected = Arc::clone(&collected);
            thread::spawn(move || {
                let repo = Repository::open(&root).unwrap();
                let removed = repo.gc().unwrap();
                collected.store(true, Ordering::SeqCst);
                removed
            })
        };
        thread::sleep(Duration::from_millis(100));
        assert!(
            !collected.load(Ordering::SeqCst),
            "gc ran inside an operation that had saved but not published its object"
        );

        publish_tx.send(()).unwrap();
        let saved = writer.join().unwrap();
        collector.join().unwrap();

        let repo = Repository::open(&root).unwrap();
        assert_eq!(
            repo.find_by_qname("requirement/story/draft").unwrap(),
            saved,
            "the operation's entry is in the table"
        );
        repo.read(saved)
            .expect("the object the operation published is still on disk");
    }

    /// Replacing the whole worktree table is a producer as well: the publish
    /// normalises the references in it and saves the objects it rewrote *before*
    /// the table that points at them lands, so a collection pass must not run
    /// inside that window either.
    #[test]
    fn replacing_the_worktree_table_waits_for_a_collection_pass() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        repo.create_requirement_story("order-story").unwrap();
        drop(repo);
        let root = temp.path().to_path_buf();

        let (held_tx, held) = mpsc::channel();
        let (release_tx, release) = mpsc::channel();
        let collector = {
            let root = root.clone();
            thread::spawn(move || {
                let repo = Repository::open(&root).unwrap();
                // What `gc` takes first.
                let _collection = repo.collection_guard().unwrap();
                held_tx.send(()).unwrap();
                release.recv().unwrap();
            })
        };
        held.recv().unwrap();

        let (published_tx, published) = mpsc::channel();
        let publisher = {
            let root = root.clone();
            thread::spawn(move || {
                let repo = Repository::open(&root).unwrap();
                let snapshot = repo.worktree_snapshot().unwrap();
                repo.write_snapshot(SnapshotName::Worktree, snapshot.as_ref())
                    .unwrap();
                published_tx.send(()).unwrap();
            })
        };
        assert!(
            published.recv_timeout(Duration::from_millis(100)).is_err(),
            "the replace published while a collection pass held the lock"
        );

        release_tx.send(()).unwrap();
        published.recv_timeout(Duration::from_secs(10)).unwrap();
        publisher.join().unwrap();
        collector.join().unwrap();
    }

    /// The other side of the same lock: an object nothing points at is still
    /// collected, so holding collection off never turns `gc` into a no-op.
    #[test]
    fn gc_removes_an_object_no_table_or_commit_points_at() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let qname = repo.intern("requirement/story/abandoned").unwrap();
        let abandoned = repo
            .save_object(&Object::ObjectList(ObjectList {
                qname,
                name: repo.intern("abandoned").unwrap(),
                parent: repo.intern("requirement/story").unwrap(),
                items: Vec::new(),
            }))
            .unwrap();
        assert!(repo.read(abandoned).is_ok());

        let removed = repo.gc().unwrap();
        assert_eq!(
            removed.objects, 1,
            "gc collected exactly the object no reference points at"
        );
        assert!(
            removed.symbols >= 2,
            "the qname and the name of the collected object are collected with it"
        );
        assert_eq!(removed.commits, 0, "nothing was committed here");
        assert!(repo.read(abandoned).is_err());
        assert!(repo.find_by_qname("requirement/story").is_ok());
        assert_eq!(
            repo.resolve(SymbolHash::of("requirement/story")).unwrap(),
            "requirement/story",
            "the names of what is still reachable are readable"
        );
    }

    /// A repository written by an older version converges to the cacheable
    /// format on the first read, so a checkout that is only ever queried stops
    /// decoding the whole table on every lookup.
    #[test]
    fn legacy_snapshot_is_upgraded_by_a_read() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let path = repo.dir.join("worktree");
        let snapshot = repo.worktree_snapshot().unwrap().as_ref().clone();

        let mut legacy = b"IDX2".to_vec();
        legacy.push(2);
        legacy.extend_from_slice(&(snapshot.entries().len() as u32).to_le_bytes());
        for (qname, hash) in snapshot.entries() {
            legacy.extend_from_slice(qname.0.as_bytes());
            legacy.extend_from_slice(hash.0.as_bytes());
        }
        write_atomic(&path, &legacy, &repo.tmp).unwrap();
        drop(repo);

        let reopened = Repository::open(temp.path()).unwrap();
        assert!(reopened.find_by_qname("technical").is_ok());
        assert_eq!(&fs::read(&path).unwrap()[..4], b"IDX3");
        assert!(reopened.find_by_qname("technical").is_ok());
    }

    #[test]
    fn source_fetch_uses_a_normal_git_directory() {
        let source = TempDir::new().unwrap();
        let git = |args: &[&str]| {
            let status = Command::new("git")
                .arg("-C")
                .arg(source.path())
                .args(args)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?}");
        };
        git(&["init", "--quiet"]);
        git(&["config", "user.email", "test@example.com"]);
        git(&["config", "user.name", "Tester"]);
        fs::write(source.path().join("README.md"), "source\n").unwrap();
        git(&["add", "README.md"]);
        git(&["commit", "-q", "-m", "initial"]);

        let workspace = TempDir::new().unwrap();
        let repo = Repository::init(workspace.path()).unwrap();
        repo.set_source_url(source.path().to_str().unwrap())
            .unwrap();
        drop(repo);
        let repo = Repository::open(workspace.path()).unwrap();
        repo.source_fetch().unwrap();

        assert!(workspace.path().join(".git").is_dir());
        assert!(!workspace.path().join(".arche/source.git").exists());
        assert_eq!(
            fs::read_to_string(workspace.path().join("README.md")).unwrap(),
            "source\n"
        );
        let ignore = fs::read_to_string(workspace.path().join(".gitignore")).unwrap();
        assert!(ignore.lines().any(|line| line.trim() == ".arche/"));
        repo.source_status().unwrap();
    }

    #[test]
    fn migrates_legacy_source_cache_directory() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let old = temp.path().join(".arche/source");
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::write(
            temp.path().join(".git"),
            "gitdir: .arche/source/worktrees/root\n",
        )
        .unwrap();
        drop(repo);

        Repository::open(temp.path()).unwrap();

        assert!(temp.path().join(".arche/source.git/HEAD").is_file());
        assert!(!old.exists());
        let pointer = fs::read_to_string(temp.path().join(".git")).unwrap();
        assert!(
            pointer.contains(".arche/source.git/worktrees/root"),
            "{pointer}"
        );
    }

    #[test]
    fn checkout_tracks_a_fetched_remote_branch() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let head = repo.head_commit().unwrap();
        crate::protocol::write_ref_file(
            repo.dir(),
            "refs/remotes/origin/project-document-test",
            head,
        )
        .unwrap();
        repo.checkout("project-document-test", false).unwrap();
        assert_eq!(
            repo.current_branch().unwrap(),
            "project-document-test".to_string()
        );
    }

    #[test]
    fn create_system_updates_worktree_then_commits() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let (qname, _) = repo.create_technical_system("app").unwrap();
        assert_eq!(repo.resolve(qname).unwrap(), "technical/app");
        assert!(repo.find_by_qname("technical/app").is_ok());
        assert_eq!(repo.log().unwrap().len(), 1);

        repo.add_all().unwrap();
        repo.commit_index("add app", false).unwrap();
        let log = repo.log().unwrap();
        assert_eq!(log.len(), 2);
        assert_eq!(log[0].1.message, "add app");
    }

    #[test]
    fn comments_are_stored_outside_object_graph() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        repo.create_technical_system("app").unwrap();
        repo.add_all().unwrap();
        repo.commit_index("add app", false).unwrap();
        let before = repo.find_by_qname("technical/app").unwrap();
        let comment = repo.comment_add("technical/app", "补充错误码").unwrap();
        assert_eq!(comment.id, 1);
        assert_eq!(comment.target, "technical/app");
        assert_eq!(repo.find_by_qname("technical/app").unwrap(), before);
        let comments = repo.comment_list(Some("technical/app"), false).unwrap();
        assert_eq!(comments.len(), 1);
        assert_eq!(comments[0].body, "补充错误码");
        repo.comment_resolve(comment.id, "已补充错误码", "reviewer-agent")
            .unwrap();
        let comments = repo.comment_list(None, false).unwrap();
        assert!(comments[0].resolved);
        assert_eq!(comments[0].conclusion, "已补充错误码");
        assert_eq!(comments[0].resolved_by, "reviewer-agent");
    }

    #[test]
    fn comments_can_be_listed_for_a_subtree() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        repo.create_technical_namespace("technical", "ns").unwrap();
        repo.create_technical_class(None, Some("technical/namespace/ns"), "Foo")
            .unwrap();
        repo.add_all().unwrap();
        repo.commit_index("add ns", false).unwrap();
        repo.comment_add("technical/namespace/ns", "命名空间评论")
            .unwrap();
        let class = repo
            .comment_add("technical/namespace/ns/Foo", "类型评论")
            .unwrap();

        assert_eq!(
            repo.comment_list(Some("technical/namespace/ns"), false)
                .unwrap()
                .len(),
            1
        );
        let subtree = repo
            .comment_list_subtree("technical/namespace/ns", false)
            .unwrap();
        assert_eq!(subtree.len(), 2);
        assert!(
            subtree
                .iter()
                .any(|comment| comment.target == "technical/namespace/ns/Foo")
        );

        repo.comment_resolve(class.id, "已处理", "reviewer")
            .unwrap();
        assert_eq!(
            repo.comment_list_subtree("technical/namespace/ns", true)
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn comments_are_branch_scoped_and_merge_across_workspaces() {
        let source_temp = TempDir::new().unwrap();
        let source = Repository::init(source_temp.path()).unwrap();
        source.create_technical_system("app").unwrap();
        source.add_all().unwrap();
        source.commit_index("add app", false).unwrap();
        source.comment_add("technical/app", "主分支评论").unwrap();
        source.branch_create("feature").unwrap();
        source.checkout("feature", false).unwrap();
        source.comment_add("technical/app", "功能分支评论").unwrap();
        assert_eq!(
            source.comment_list(None, false).unwrap().len(),
            1,
            "comment list must be scoped to the current branch"
        );
        assert_eq!(
            source.comment_list_on("main", None, false).unwrap().len(),
            1
        );
        let exported = source.export_comments().unwrap();

        let target_temp = TempDir::new().unwrap();
        let target = Repository::init(target_temp.path()).unwrap();
        target.create_technical_system("app").unwrap();
        target.add_all().unwrap();
        target.commit_index("add app", false).unwrap();
        target.comment_add("technical/app", "本地评论").unwrap();
        target.import_comments(&exported, false).unwrap();

        let main = target.comment_list_on("main", None, false).unwrap();
        assert_eq!(main.len(), 2);
        assert_ne!(main[0].id, main[1].id);
        assert_eq!(
            target.comment_list_on("feature", None, false).unwrap()[0].body,
            "功能分支评论"
        );
    }

    #[test]
    fn concepts_can_share_a_name_across_dimensions() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        repo.concept_create("concept/domain/agent", "智能体", "现实中的智能机器")
            .unwrap();
        repo.concept_create(
            "concept/requirement/agent",
            "智能体",
            "用户感知到的智能虚拟对象",
        )
        .unwrap();
        repo.concept_create("concept/technical/agent", "智能体", "程序中的内存对象")
            .unwrap();
        let concept = repo.concept_list().unwrap();
        assert_eq!(concept.len(), 3);
        let names = concept
            .iter()
            .map(|(_, concept)| concept.display_name.clone())
            .collect::<Vec<_>>();
        assert_eq!(names, vec!["智能体", "智能体", "智能体"]);
        assert!(repo.check().unwrap().is_empty());
    }

    #[test]
    fn slash_separated_branches_are_created_listed_and_deleted() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        repo.branch_create("requirements/abc").unwrap();
        repo.checkout("requirements/abc", false).unwrap();
        assert_eq!(repo.current_branch().unwrap(), "requirements/abc");
        assert!(
            repo.branch_list()
                .unwrap()
                .contains(&"requirements/abc".to_string())
        );
        repo.checkout("main", false).unwrap();
        repo.branch_delete("requirements/abc").unwrap();
        assert!(
            !repo
                .branch_list()
                .unwrap()
                .contains(&"requirements/abc".to_string())
        );
        repo.branch_delete("requirements/abc").unwrap();
    }

    /// A ref listing answers which branches the repository has now, and another
    /// client may delete one while the listing is made - Foundry deletes a branch
    /// after every merge. A branch that is gone is a branch the listing does not
    /// have, not a failed listing: a fetch that happened to run at that moment
    /// would otherwise fail as a whole.
    #[test]
    fn a_ref_that_is_gone_while_it_is_listed_is_not_a_failed_listing() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        repo.create_technical_system("app").unwrap();
        repo.add_all().unwrap();
        let head = repo.commit_index("init", true).unwrap();
        // The entry is there and the file it names is not: what a ref deleted
        // between the directory read and the file read looks like.
        std::os::unix::fs::symlink("removed", repo.dir().join("refs/heads/vanished")).unwrap();

        assert_eq!(
            repo.branch_refs().unwrap(),
            vec![("main".to_owned(), head)],
            "a ref that is gone failed the whole listing"
        );
        assert_eq!(repo.branch_list().unwrap(), vec!["main".to_owned()]);
    }

    #[test]
    fn requirement_story_v2_links_supporters_functions_and_protagonist() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let (protagonist, _) = repo.create_requirement_user("protagonist", "主角").unwrap();
        let protagonist = repo.resolve(protagonist).unwrap();
        let (support, _) = repo.create_requirement_user("support", "辅助用户").unwrap();
        let support = repo.resolve(support).unwrap();
        repo.create_requirement_system("系统").unwrap();
        repo.create_requirement_module("requirement/system/系统", "模块")
            .unwrap();
        let (function, _) = repo
            .create_requirement_function("requirement/system/系统/模块", "功能")
            .unwrap();
        let function = repo.resolve(function).unwrap();
        let (story, _) = repo.create_requirement_story("旅程").unwrap();
        let story = repo.resolve(story).unwrap();

        repo.set_refs(&story, "supporters", &[support]).unwrap();
        repo.set_refs(&story, "protagonist", &[protagonist])
            .unwrap();
        repo.set_refs(&story, "functions", &[function]).unwrap();
        repo.import_doc_json(
            &story,
            r#"{"fields":{
                "narrative":{"type":"DocumentParagraphList","items":[
                    {"type":"DocumentText","content":[{"type":"text","text":"主角打开列表，选择一项并完成操作。"}]},
                    {"type":"DocumentText","content":[{"type":"text","text":"其他用户收到结果并确认。"}]}
                ]},
                "requirement":{"type":"DocumentList","items":[
                    {"type":"text","text":"满足主角快速完成操作的需求。"}
                ]}
            }}"#,
        )
        .unwrap();

        let hash = repo.find_by_qname(&story).unwrap();
        let Object::RequirementStory(story) = repo.read(hash).unwrap() else {
            panic!("not a story");
        };
        assert_eq!(story.supporters().len(), 1);
        assert!(
            !story
                .supporters()
                .as_slice()
                .contains(&story.protagonist().get())
        );
        assert_eq!(story.functions().len(), 1);
        assert!(!story.protagonist().is_zero());
        assert!(story.narrative().get() != ObjectHash::ZERO);
        assert!(!story.requirement().is_empty());
    }

    #[test]
    fn requirement_users_are_appended_to_the_root_user_list() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let (user, hash) = repo
            .create_requirement_user("project-sponsor", "项目发起人")
            .unwrap();
        let qname = repo.resolve(user).unwrap();
        assert!(qname.starts_with("requirement/user/"), "{qname}");
        let root = repo.find_by_qname("requirement").unwrap();
        let root = repo.read(root).unwrap();
        let Object::RequirementRoot(root) = root else {
            panic!("requirement is not a root");
        };
        let list = repo.read(root.user).unwrap();
        let Object::ObjectList(list) = list else {
            panic!("requirement/user is not a list");
        };
        assert_eq!(list.items, vec![hash]);
        assert!(repo.find_by_qname(&qname).is_ok());

        repo.import_doc_json(
            &qname,
            r#"{"fields":{
                "display_name":"修改后的发起人",
                "priority":2,
                "needs":{"type":"DocumentList","items":[{"type":"text","text":"能够初始化平台"}]}
            }}"#,
        )
        .unwrap();
        repo.set_scalar(&qname, "occupation", "管理员").unwrap();
        let hash = repo.find_by_qname(&qname).unwrap();
        let Object::RequirementUser(user) = repo.read(hash).unwrap() else {
            panic!("not a user");
        };
        assert_eq!(user.display_name(), "修改后的发起人");
        assert_eq!(user.occupation(), "管理员");
        assert_eq!(user.priority(), 2);
        assert!(!user.needs().is_empty());
    }

    #[test]
    fn requirement_hierarchy_is_explicit() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let (system, _) = repo.create_requirement_system("仓库系统").unwrap();
        let (module, _) = repo
            .create_requirement_module("requirement/system/仓库系统", "订单管理")
            .unwrap();
        let (function, _) = repo
            .create_requirement_function("requirement/system/仓库系统/订单管理", "创建订单")
            .unwrap();
        assert_eq!(repo.resolve(system).unwrap(), "requirement/system/仓库系统");
        assert_eq!(
            repo.resolve(module).unwrap(),
            "requirement/system/仓库系统/订单管理"
        );
        assert_eq!(
            repo.resolve(function).unwrap(),
            "requirement/system/仓库系统/订单管理/创建订单"
        );
        assert!(
            repo.find_by_qname("requirement/system/仓库系统/订单管理")
                .is_ok()
        );
    }

    #[test]
    fn document_fields_are_typed_and_authorable() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let system = "requirement/system/仓库系统";
        let module = "requirement/system/仓库系统/订单管理";
        repo.create_requirement_system("仓库系统").unwrap();
        repo.create_requirement_module(system, "订单管理").unwrap();
        repo.create_requirement_function(module, "创建订单")
            .unwrap();
        let story = "requirement/story/order-story";
        repo.create_requirement_story("order-story").unwrap();

        repo.doc_list_add(story, "requirement").unwrap();
        repo.doc_list_item_add(story, "requirement", "满足创建订单的需求")
            .unwrap();

        let hash = repo.find_by_qname(story).unwrap();
        let Object::RequirementStory(story) = repo.read(hash).unwrap() else {
            panic!("not a story");
        };
        assert_eq!(story.requirement(), ["满足创建订单的需求"]);
    }

    #[test]
    fn action_functions_reject_inputs_and_outputs() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let system = "requirement/system/仓库系统";
        let module = "requirement/system/仓库系统/订单管理";
        let function = "requirement/system/仓库系统/订单管理/关闭订单";
        repo.create_requirement_system("仓库系统").unwrap();
        repo.create_requirement_module(system, "订单管理").unwrap();
        repo.create_requirement_function(module, "关闭订单")
            .unwrap();
        repo.set_scalar(function, "type", "2").unwrap();
        repo.doc_list_item_add(function, "inputs", "关闭原因")
            .unwrap();
        repo.doc_list_item_add(function, "outputs", "关闭结果")
            .unwrap();
        let errors = repo.check().unwrap();
        assert!(
            errors
                .iter()
                .any(|error| error.contains("must not have inputs")),
            "{errors:?}"
        );
        assert!(
            errors
                .iter()
                .any(|error| error.contains("must not have outputs")),
            "{errors:?}"
        );
    }

    #[test]
    fn display_and_notification_functions_reject_effects() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let system = "requirement/system/仓库系统";
        let module = "requirement/system/仓库系统/订单管理";
        let display_function = "requirement/system/仓库系统/订单管理/查看订单";
        let notification_function = "requirement/system/仓库系统/订单管理/订单通知";
        repo.create_requirement_system("仓库系统").unwrap();
        repo.create_requirement_module(system, "订单管理").unwrap();
        repo.create_requirement_function(module, "查看订单")
            .unwrap();
        repo.create_requirement_function(module, "订单通知")
            .unwrap();
        repo.set_scalar(display_function, "type", "3").unwrap();
        repo.set_scalar(notification_function, "type", "4").unwrap();
        repo.doc_list_item_add(display_function, "effects", "订单状态变为关闭")
            .unwrap();
        repo.doc_list_item_add(notification_function, "effects", "订单状态变为关闭")
            .unwrap();
        let errors = repo.check().unwrap();
        assert_eq!(
            errors
                .iter()
                .filter(|error| error.contains("must not have effects"))
                .count(),
            2,
            "{errors:?}"
        );
    }

    #[test]
    fn repack_consolidates_loose_records_and_existing_packs() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        repo.create_technical_system("one").unwrap();
        assert!(repo.repack().unwrap() > 0);
        let pack_count = || {
            fs::read_dir(repo.dir().join("packs"))
                .unwrap()
                .filter_map(|entry| entry.ok())
                .filter(|entry| {
                    entry
                        .path()
                        .extension()
                        .is_some_and(|extension| extension == "pack")
                })
                .count()
        };
        assert_eq!(pack_count(), 1);

        repo.create_technical_system("two").unwrap();
        assert!(repo.repack().unwrap() > 0);
        assert_eq!(pack_count(), 1);
        assert!(repo.find_by_qname("technical/one").is_ok());
        assert!(repo.find_by_qname("technical/two").is_ok());

        let hash = repo.find_by_qname("technical/one").unwrap();
        let hex = hash.to_hex();
        let relative = format!("objects/{}/{}/{}", &hex[..2], &hex[2..4], hex);
        let bytes = repo.record_bytes(&relative).unwrap().unwrap();
        assert!(bytes.starts_with(b"DSO2"));
    }

    /// `repack --legacy` asks for the records in the v1 format, for a server that
    /// cannot read an indexed pack. The state a clone, a push or a plain
    /// `arche repack` leaves behind is exactly one indexed pack and no loose
    /// records, and that was the state the command did nothing on: the pass read
    /// "this pack is already indexed" as "there is nothing to do", printed
    /// `packed 0 records` and left the v2 pack where it was.
    #[test]
    fn repack_legacy_rewrites_a_pack_that_is_indexed() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        repo.create_technical_system("one").unwrap();
        assert!(repo.repack().unwrap() > 0);
        let packs = repo.pack_files().unwrap();
        assert_eq!(packs.len(), 1);
        assert!(crate::pack::is_indexed(&packs[0]).unwrap());

        let packed = repo.repack_legacy().unwrap();
        assert!(
            packed > 0,
            "the same records are written in the other format"
        );
        let packs = repo.pack_files().unwrap();
        assert_eq!(packs.len(), 1, "the pack that was replaced is gone");
        assert!(
            !crate::pack::is_indexed(&packs[0]).unwrap(),
            "the pack is written in the format a server that cannot read v2 reads"
        );
        let records = crate::pack::decode(&fs::read(&packs[0]).unwrap()).unwrap();
        assert!(!records.is_empty(), "the pack still holds the records");
        let hash = repo.find_by_qname("technical/one").unwrap();
        assert!(repo.read(hash).is_ok(), "the records are readable from it");
    }

    /// The other side of the same check: a pack already written in the format the
    /// call asks for is left alone, so `repack` and `repack --legacy` both stay
    /// idempotent.
    #[test]
    fn repack_leaves_a_pack_that_already_has_the_format_it_asks_for() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        repo.create_technical_system("one").unwrap();
        assert!(repo.repack().unwrap() > 0);
        assert_eq!(
            repo.repack().unwrap(),
            0,
            "an indexed pack is what a repack writes"
        );

        assert!(repo.repack_legacy().unwrap() > 0);
        assert_eq!(
            repo.repack_legacy().unwrap(),
            0,
            "a v1 pack is what a legacy repack writes"
        );
        assert!(
            repo.repack().unwrap() > 0,
            "and the other format is rewritten"
        );
    }

    /// What a push publishes before the ref transaction is asked whether the branch
    /// may move: a commit and the snapshot it carries, with no ref naming either.
    /// A refused push - a stale expectation, a non-fast-forward, a record the
    /// server cannot read back - leaves exactly this behind.
    fn an_upload_no_ref_names(repo: &Repository) -> Result<(CommitHash, ObjectHash)> {
        let head = repo.head()?;
        let qname = repo.intern("requirement/story/refused")?;
        let object = repo.save_object(&Object::ObjectList(ObjectList {
            qname,
            name: repo.intern("refused")?,
            parent: repo.intern("requirement/story")?,
            items: Vec::new(),
        }))?;
        let mut snapshot = Snapshot::from_entries(head.objects.clone());
        snapshot.insert(qname, object);
        let commit = Commit {
            parent: Some(repo.head_commit()?),
            root: head.root,
            message: "a push the server refused".to_owned(),
            author: "client".to_owned(),
            timestamp: 1,
            objects: snapshot.entries().to_vec(),
        };
        let hash = repo.commits.write(&commit)?;
        Ok((hash, object))
    }

    /// A commit is reachable from a ref, not from being stored here. A refused push
    /// leaves a commit and the snapshot it uploaded behind with no ref naming them,
    /// and while every stored commit was a root the pass collected nothing of it: a
    /// shared server kept one full design snapshot per refused push, for ever.
    #[test]
    fn gc_collects_an_upload_no_ref_names() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let (commit, object) = an_upload_no_ref_names(&repo).unwrap();
        assert!(repo.read_commit(commit).is_ok());
        assert!(repo.read(object).is_ok());

        let removed = repo.gc().unwrap();
        assert_eq!(removed.commits, 1, "the refused commit is collected");
        assert!(removed.objects >= 1, "and the snapshot it carried");
        assert!(removed.symbols >= 1, "and the names those records carry");
        assert!(repo.read_commit(commit).is_err());
        assert!(repo.read(object).is_err());
        // What the refs name is untouched.
        assert!(repo.log().is_ok());
        assert!(repo.find_by_qname("requirement/story").is_ok());
    }

    /// A transfer repacks after every push, so on a shared server those records are
    /// inside a pack by the time anyone collects them, where a file name cannot
    /// tell them apart from the live ones. A pass that only removed loose files
    /// reported `removed 0` there while the snapshot stayed on disk.
    #[test]
    fn gc_collects_an_upload_a_pack_holds() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let (commit, object) = an_upload_no_ref_names(&repo).unwrap();
        assert!(repo.repack().unwrap() > 0);
        assert!(
            list_files(&repo.dir.join("objects")).unwrap().is_empty(),
            "the repack moved every record into the pack"
        );
        assert!(
            repo.read_commit(commit).is_ok(),
            "the refused commit is in the pack"
        );
        let pack = repo.pack_files().unwrap().remove(0);

        let removed = repo.gc().unwrap();
        assert_eq!(removed.commits, 1, "the refused commit is collected");
        assert!(removed.objects >= 1, "and the snapshot it carried");
        assert!(repo.read_commit(commit).is_err());
        assert!(repo.read(object).is_err());
        // The pack was rewritten as the record set that is left, under the name
        // that set earns, and the branch is still read from it.
        let packs = repo.pack_files().unwrap();
        assert_eq!(packs.len(), 1);
        assert_ne!(
            packs[0], pack,
            "the pack holds other records, so it is a different file"
        );
        assert!(repo.log().is_ok());
        let head = repo.read_commit(repo.head_commit().unwrap()).unwrap();
        for (_, object) in &head.objects {
            repo.read(*object).unwrap();
        }
        // The pack it wrote holds only reachable records, so a second pass finds
        // nothing left to do.
        assert_eq!(repo.gc().unwrap(), Collected::default());
    }

    /// The format belongs to the packs a pass rewrites, not to the pass: a
    /// repository prepared with `repack --legacy` for a server that cannot read
    /// the indexed pack is exactly what those records are for, so a collection
    /// that wrote the current format would make the whole repository unreadable
    /// for that server while reporting success.
    #[test]
    fn gc_keeps_the_legacy_format_of_the_pack_it_rewrites() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let (commit, object) = an_upload_no_ref_names(&repo).unwrap();
        assert!(repo.repack_legacy().unwrap() > 0);
        let pack = repo.pack_files().unwrap().remove(0);
        assert!(
            !crate::pack::is_indexed(&pack).unwrap(),
            "the repository is prepared for a server that reads the v1 pack"
        );

        let removed = repo.gc().unwrap();
        assert_eq!(removed.commits, 1, "the refused commit is collected");
        assert!(removed.objects >= 1, "and the snapshot it carried");
        assert!(repo.read_commit(commit).is_err());
        assert!(repo.read(object).is_err());
        // The pack is a different file - it holds the records that are left - but
        // it is still the format the repository was prepared in, and what it
        // holds can be read and collected once more.
        let packs = repo.pack_files().unwrap();
        assert_eq!(packs.len(), 1);
        assert!(
            !crate::pack::is_indexed(&packs[0]).unwrap(),
            "the collection wrote the pack back in the current format"
        );
        assert!(repo.log().is_ok());
        let head = repo.read_commit(repo.head_commit().unwrap()).unwrap();
        for (_, object) in &head.objects {
            repo.read(*object).unwrap();
        }
        assert_eq!(repo.gc().unwrap(), Collected::default());
    }

    /// Refs are the roots, not the commits that are stored: a branch and the
    /// history it was built on survive a pass, including a commit another branch
    /// names.
    #[test]
    fn gc_keeps_every_commit_a_ref_names() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        repo.branch_create("side").unwrap();
        let side = repo.head_commit().unwrap();
        repo.create_technical_system("kept").unwrap();
        repo.add_all().unwrap();
        let head = repo.commit_index("keep it", false).unwrap();
        assert_ne!(head, side);

        let removed = repo.gc().unwrap();
        assert_eq!(removed.commits, 0, "every commit is on a branch");
        assert_eq!(removed.objects, 0, "and every object is on a commit");
        assert!(repo.read_commit(head).is_ok());
        assert!(repo.read_commit(side).is_ok());
        assert_eq!(repo.log().unwrap().len(), 2);
    }

    /// The pass walks every ref's parent chain, and a chain is made of records
    /// another end uploaded: a commit whose `parent` leads back into it must not keep
    /// the pass - and the maintenance lock it holds - going. What ends that walk is
    /// the set of commits already accounted for, not the bound on a chain: that is
    /// also why a repository holding many branches is not refused, since the set
    /// dedupes what the branches share instead of counting their histories together.
    #[test]
    fn gc_walks_a_history_that_loops_once() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        repo.create_technical_system("main").unwrap();
        repo.add_all().unwrap();
        let first = repo.commit_index("first", false).unwrap();
        repo.create_technical_system("second").unwrap();
        repo.add_all().unwrap();
        let head = repo.commit_index("second", false).unwrap();
        repo.set_ref("refs/heads/main", head).unwrap();

        // A record stored under the ancestor's name whose content names the commit
        // after it as its parent: a chain another end uploaded, and no read path
        // refuses a record whose name does not describe its content.
        let ancestor = repo.read_commit(first).unwrap();
        let looping = Commit {
            parent: Some(head),
            ..ancestor
        };
        fs::write(
            fanout_path(&repo.dir.join("commits"), first.0),
            looping.encode(),
        )
        .unwrap();

        let removed = repo.gc().unwrap();
        assert!(
            repo.read_commit(head).is_ok(),
            "the pass collected a commit a ref names"
        );
        assert!(
            repo.read_commit(first).is_ok(),
            "the pass collected a commit on the looped chain: {} commits",
            removed.commits
        );
    }

    /// A name no record carries is not collected on its own: [`Repository::intern`]
    /// is also how a caller asks for the hash of a name it only compares with, and
    /// a producer interns the names of an object before it takes the maintenance
    /// lock, so "stored but not named" is a state another operation can be in. What
    /// the pass removes is the names of the records it removes.
    #[test]
    fn gc_leaves_a_name_no_record_carries() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let stray = repo.intern("a-name-no-object-carries").unwrap();

        let removed = repo.gc().unwrap();
        assert_eq!(removed.symbols, 0);
        assert_eq!(repo.resolve(stray).unwrap(), "a-name-no-object-carries");
    }

    #[test]
    fn place_child_inserts_before_the_anchor() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let (system, _) = repo.create_requirement_system("platform").unwrap();
        let system_qname = repo.resolve(system).unwrap();
        let (a, _) = repo.create_requirement_module(&system_qname, "a").unwrap();
        let (_b, _) = repo.create_requirement_module(&system_qname, "b").unwrap();
        let (c, _) = repo.create_requirement_module(&system_qname, "c").unwrap();
        let a_qname = repo.resolve(a).unwrap();
        let c_qname = repo.resolve(c).unwrap();

        repo.place_child(&system_qname, &c_qname, &a_qname).unwrap();

        let (_, object) = repo.show_qname(&system_qname).unwrap();
        let PropertyValue::ObjectRef(list_hash) = object.get_property("modules").unwrap() else {
            panic!("modules is not a list");
        };
        let Object::ObjectList(list) = repo.read(list_hash).unwrap() else {
            panic!("modules is not an object list");
        };
        let names = list
            .items
            .iter()
            .map(|hash| repo.resolve(repo.read(*hash).unwrap().qname()).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            names,
            vec![c_qname.clone(), a_qname, format!("{system_qname}/b")]
        );

        // The field qname is the virtual tail anchor.
        repo.place_child(&system_qname, &c_qname, &format!("{system_qname}/modules"))
            .unwrap();
        let (_, object) = repo.show_qname(&system_qname).unwrap();
        let PropertyValue::ObjectRef(list_hash) = object.get_property("modules").unwrap() else {
            panic!("modules is not a list");
        };
        let Object::ObjectList(list) = repo.read(list_hash).unwrap() else {
            panic!("modules is not an object list");
        };
        assert_eq!(
            repo.resolve(repo.read(*list.items.last().unwrap()).unwrap().qname())
                .unwrap(),
            c_qname
        );
    }

    #[test]
    fn place_child_orders_interaction_top_level() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let (requirement, _) = repo.create_requirement_system("platform").unwrap();
        let requirement_qname = repo.resolve(requirement).unwrap();
        let (system, _) = repo
            .create_interaction_system("platform", &requirement_qname, 1)
            .unwrap();
        let system_qname = repo.resolve(system).unwrap();
        let (a, _) = repo
            .create_interaction_page(&system_qname, "a", "A")
            .unwrap();
        let (_b, _) = repo
            .create_interaction_page(&system_qname, "b", "B")
            .unwrap();
        let (c, _) = repo
            .create_interaction_page(&system_qname, "c", "C")
            .unwrap();
        let a_qname = repo.resolve(a).unwrap();
        let c_qname = repo.resolve(c).unwrap();

        repo.place_child(&system_qname, &c_qname, &a_qname).unwrap();

        let (_, object) = repo.show_qname(&system_qname).unwrap();
        let PropertyValue::ObjectRefList(values) = object.get_property("top_level").unwrap() else {
            panic!("top_level is not a list");
        };
        let names = values
            .as_slice()
            .iter()
            .map(|hash| repo.resolve(repo.read(*hash).unwrap().qname()).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            names,
            vec![c_qname.clone(), a_qname, format!("{system_qname}/page/b")]
        );
    }

    #[test]
    fn commits_the_missing_interaction_skeleton_to_main() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let skeleton_root = repo.head_commit().unwrap();
        let head = repo.read_commit(skeleton_root).unwrap();

        // Rewind main to a commit that predates the interaction space.
        let root_qname = repo.intern("root").unwrap();
        let interaction_qname = repo.intern("interaction").unwrap();
        let system_qname = repo.intern("interaction/system").unwrap();
        let flow_qname = repo.intern("interaction/flow").unwrap();
        let old_root_hash = head
            .objects
            .iter()
            .find(|(qname, _)| *qname == root_qname)
            .map(|(_, hash)| *hash)
            .unwrap();
        let Object::Root(mut old_root) = repo.read(old_root_hash).unwrap() else {
            panic!("root object");
        };
        old_root.interaction = ObjectHash::ZERO;
        let old_root_hash = repo.save_object(&Object::Root(old_root)).unwrap();
        let objects = head
            .objects
            .iter()
            .copied()
            .filter(|(qname, _)| {
                *qname != interaction_qname
                    && *qname != system_qname
                    && *qname != flow_qname
                    && *qname != root_qname
            })
            .collect::<Vec<_>>();
        let mut snapshot = Snapshot::from_entries(objects);
        snapshot.insert(root_qname, old_root_hash);
        let old_main = repo
            .commit(
                Some(skeleton_root),
                old_root_hash,
                "pre interaction".to_owned(),
                "test",
                &snapshot,
            )
            .unwrap();

        let new_main = repo
            .ensure_interaction_skeleton_commit("main", "foundry")
            .unwrap()
            .expect("skeleton commit");
        assert!(repo.is_ancestor(old_main, new_main).unwrap());
        let commit = repo.read_commit(new_main).unwrap();
        assert!(
            commit
                .objects
                .iter()
                .any(|(qname, _)| *qname == interaction_qname)
        );
        assert!(
            commit
                .objects
                .iter()
                .any(|(qname, _)| *qname == system_qname)
        );
        assert!(commit.objects.iter().any(|(qname, _)| *qname == flow_qname));
        let root_hash = commit
            .objects
            .iter()
            .find(|(qname, _)| *qname == root_qname)
            .map(|(_, hash)| *hash)
            .unwrap();
        let Object::Root(root) = repo.read(root_hash).unwrap() else {
            panic!("root object");
        };
        assert!(!root.interaction.is_zero());

        // Running it again is a no-op.
        assert!(
            repo.ensure_interaction_skeleton_commit("main", "foundry")
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn a_staging_area_of_a_push_session_is_collected_when_its_owner_is_gone() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let relative = format!("symbols/ab/cd/{}", "ab".repeat(32));

        // What a server push session leaves behind when it is killed: the area and
        // its lease, with nobody holding the lease any more.
        let (abandoned, lease) = repo.lease_incoming_session(PUSH_SESSION_PREFIX).unwrap();
        repo.stage_incoming(&abandoned, &relative, b"symbol")
            .unwrap();
        drop(lease);

        // A session that is still running keeps its area.
        let (running, lease) = repo.lease_incoming_session(PUSH_SESSION_PREFIX).unwrap();
        repo.stage_incoming(&running, &relative, b"symbol").unwrap();

        assert_eq!(repo.sweep_incoming().unwrap(), 1);
        assert!(!repo.incoming_path(&abandoned).unwrap().exists());
        assert!(
            !repo
                .incoming_path(&abandoned)
                .unwrap()
                .with_extension("lock")
                .exists()
        );
        assert!(repo.incoming_path(&running).unwrap().exists());
        drop(lease);
    }

    /// A write is killed inside `tmp/` - the pack a push repacks is the largest
    /// file one operation writes - and no other path looks there, so `gc` has to
    /// collect it. What still has a writer is left alone: the file is held while it
    /// is being filled.
    #[test]
    fn a_gc_collects_the_temporary_file_of_a_killed_writer() {
        use std::io::Write;

        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let tmp = repo.dir().join("tmp");
        fs::create_dir_all(&tmp).unwrap();
        // What a writer killed between creating the name and publishing it leaves:
        // the file, with nobody holding it.
        let leftover = crate::util::unique_tmp_path(&tmp, "write");
        fs::write(&leftover, b"a pack that was never published").unwrap();
        // A write that is still running keeps its file.
        let running = crate::util::write_temporary(&tmp, |file| {
            file.write_all(b"a pack being rewritten")?;
            Ok(())
        })
        .unwrap();

        repo.gc().unwrap();
        assert!(
            !leftover.exists(),
            "gc kept the file of a writer that was killed"
        );
        assert!(
            running.path().is_file(),
            "gc removed a file that is still being written"
        );
        let given_up = running.path().to_owned();
        drop(running);
        assert!(
            !given_up.exists(),
            "a write that was given up left its file behind"
        );

        // Opening a repository is the other recovery point, for one no `gc` has run
        // on since the write was killed.
        let leftover = crate::util::unique_tmp_path(&tmp, "write");
        fs::write(&leftover, b"another pack that was never published").unwrap();
        drop(repo);
        let repo = Repository::open(temp.path()).unwrap();
        assert!(
            !leftover.exists(),
            "opening the repository kept the file of a killed writer"
        );
        assert!(repo.dir().join("tmp").is_dir());
    }

    /// The check a transfer's records pass before they are stored rests on the
    /// record trees being content addressed: an object is stored under the hash of
    /// the bytes that store it. If that ever stops holding, every publish refuses
    /// its records, so the invariant is pinned here.
    #[test]
    fn an_object_record_is_named_after_its_content() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let hash = repo.find_by_qname("technical").unwrap();
        let bytes = repo
            .record_bytes(&relative_record("objects", hash.0))
            .unwrap()
            .expect("the record of a live object");
        assert_eq!(crate::store::object_record_name(&bytes).unwrap(), hash);
    }

    /// A push bundle - or a fetch from a server - names the record it carries, and
    /// the name is the only thing that points at one. A record whose content its
    /// name does not describe must therefore never be stored: it would replace what
    /// this repository serves under that name with bytes nothing can read.
    #[test]
    fn a_record_whose_content_its_name_does_not_describe_is_not_published() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let hash = repo.find_by_qname("technical").unwrap();
        let relative = relative_record("objects", hash.0);
        let good = repo.record_bytes(&relative).unwrap().unwrap();

        let (id, lease) = repo.lease_incoming_session(PUSH_SESSION_PREFIX).unwrap();
        repo.stage_incoming(&id, &relative, b"DSO2\x01\x01 not this object")
            .unwrap();

        let error = repo.publish_incoming(&id).unwrap_err();
        assert!(
            format!("{error:#}").contains("is not the content its name is the hash of"),
            "{error:#}"
        );
        assert_eq!(repo.record_bytes(&relative).unwrap().unwrap(), good);
        assert!(repo.read(hash).is_ok());
        drop(lease);
    }

    /// A record that is here but cannot be served at all is the one case where a
    /// transfer may write over it: the copy it brings is checked, so the repair
    /// cannot be worse than what it replaces.
    #[test]
    fn a_record_that_cannot_be_served_is_repaired_by_the_copy_a_transfer_brings() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let hash = repo.find_by_qname("technical").unwrap();
        let relative = relative_record("objects", hash.0);
        let good = repo.record_bytes(&relative).unwrap().unwrap();
        fs::write(repo.dir().join(&relative), b"DSO2\x01\x01 truncat").unwrap();
        assert!(repo.read(hash).is_err());

        let (id, lease) = repo.lease_incoming_session(PUSH_SESSION_PREFIX).unwrap();
        repo.stage_incoming(&id, &relative, &good).unwrap();

        assert_eq!(repo.publish_incoming(&id).unwrap(), 1);
        assert_eq!(repo.record_bytes(&relative).unwrap().unwrap(), good);
        assert!(repo.read(hash).is_ok());
        drop(lease);
    }

    /// The record a client already has is carried by every push, and a transfer
    /// that brings the same bytes must not write them again - nor replace them.
    #[test]
    fn a_record_this_repository_already_stores_is_not_published_again() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let hash = repo.find_by_qname("technical").unwrap();
        let relative = relative_record("objects", hash.0);
        let good = repo.record_bytes(&relative).unwrap().unwrap();

        let (id, lease) = repo.lease_incoming_session(PUSH_SESSION_PREFIX).unwrap();
        repo.stage_incoming(&id, &relative, &good).unwrap();

        assert_eq!(repo.publish_incoming(&id).unwrap(), 0);
        assert_eq!(repo.record_bytes(&relative).unwrap().unwrap(), good);
        drop(lease);
    }

    /// A pack that arrives under a name its own records do not earn is stored under
    /// the name they do earn, and the pack this repository serves under the name it
    /// was offered is left alone: no bytes are published under a name that describes
    /// other records, and the records that arrived are not dropped over it either.
    #[test]
    fn a_pack_is_stored_under_the_name_its_records_earn() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        repo.intern("technical/one").unwrap();
        repo.repack().unwrap();
        let stored = crate::util::list_files(&repo.dir().join("packs")).unwrap();
        assert_eq!(stored.len(), 1, "repack left {stored:?}");
        let name = stored[0]
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap()
            .to_owned();
        let good = fs::read(&stored[0]).unwrap();

        // A second, equally readable pack, offered under the first one's name.
        let other = TempDir::new().unwrap();
        let other_repo = Repository::init(other.path()).unwrap();
        other_repo.intern("technical/two").unwrap();
        other_repo.repack().unwrap();
        let other_packs = crate::util::list_files(&other_repo.dir().join("packs")).unwrap();
        let other_pack = fs::read(&other_packs[0]).unwrap();
        assert_ne!(other_pack, good);
        let other_name = crate::pack::stored_name(&other_packs[0]).unwrap().to_hex();
        assert_ne!(format!("{other_name}.pack"), name);

        let (id, lease) = repo.lease_incoming_session(PUSH_SESSION_PREFIX).unwrap();
        repo.stage_incoming(&id, &format!("packs/{name}"), &other_pack)
            .unwrap();

        assert_eq!(repo.publish_incoming(&id).unwrap(), 1);
        assert_eq!(
            fs::read(&stored[0]).unwrap(),
            good,
            "a pack replaced the one this repository serves under the name it was offered"
        );
        let repaired = repo.dir().join("packs").join(format!("{other_name}.pack"));
        assert_eq!(
            fs::read(&repaired).unwrap(),
            other_pack,
            "the pack that arrived under another name was not stored where its records earn"
        );
        drop(lease);
    }

    /// A pack stored under a name its records do not earn - what a version that
    /// appended to a pack without renaming left behind - is moved to the name its
    /// content earns when the pack that name belongs to arrives: the records it
    /// holds stay readable, and nothing is replaced.
    #[test]
    fn a_pack_stored_under_a_name_its_records_do_not_earn_is_renamed_aside() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let first = PackRecord {
            kind: PackKind::Object,
            hash: Hash32::sha256(b"stale-pack-one"),
            payload: b"one".to_vec(),
        };
        let second = PackRecord {
            kind: PackKind::Object,
            hash: Hash32::sha256(b"stale-pack-two"),
            payload: b"two".to_vec(),
        };
        let stale = crate::pack::encode_indexed(std::slice::from_ref(&first));
        let wanted = crate::pack::record_set_name(&[first.clone(), second.clone()]).to_hex();
        let slot = repo.dir().join("packs").join(format!("{wanted}.pack"));
        fs::create_dir_all(repo.dir().join("packs")).unwrap();
        fs::write(&slot, &stale).unwrap();

        let arriving = crate::pack::encode_indexed(&[first.clone(), second.clone()]);
        let (id, lease) = repo.lease_incoming_session(PUSH_SESSION_PREFIX).unwrap();
        repo.stage_incoming(&id, &format!("packs/{wanted}.pack"), &arriving)
            .unwrap();
        assert_eq!(repo.publish_incoming(&id).unwrap(), 1);

        assert_eq!(fs::read(&slot).unwrap(), arriving);
        let earned = crate::pack::record_set_name(std::slice::from_ref(&first)).to_hex();
        assert_eq!(
            fs::read(repo.dir().join("packs").join(format!("{earned}.pack"))).unwrap(),
            stale,
            "the records the stale pack holds were dropped"
        );
        assert!(
            repo.has_packed_record(PackKind::Object, first.hash)
                .unwrap()
        );
        assert!(
            repo.has_packed_record(PackKind::Object, second.hash)
                .unwrap()
        );
        drop(lease);
    }

    /// A pack's name is the record set it holds, so the same records arranged in a
    /// different file are the same pack: what is already stored holds them, and the
    /// copy that arrived - appended to rather than rewritten - is not published
    /// again.
    #[test]
    fn a_pack_that_holds_the_same_records_is_not_published_again() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let first = PackRecord {
            kind: PackKind::Object,
            hash: Hash32::sha256(b"same-set-one"),
            payload: b"one".to_vec(),
        };
        let second = PackRecord {
            kind: PackKind::Object,
            hash: Hash32::sha256(b"same-set-two"),
            payload: b"two".to_vec(),
        };
        let whole = crate::pack::encode_indexed(&[first.clone(), second.clone()]);

        // The same record set built the way an append builds it: the file held one
        // record, and the other was appended to it - twice, so the physical records
        // are not laid out the way a rewrite lays them out, while the set the name
        // spells is the same.
        let source = TempDir::new().unwrap();
        let partial = source.path().join("partial.pack");
        fs::write(
            &partial,
            crate::pack::encode_indexed(std::slice::from_ref(&first)),
        )
        .unwrap();
        crate::pack::append(&partial, &[second.clone(), first.clone()], source.path()).unwrap();
        let name = crate::pack::record_set_name(&[first, second]).to_hex();
        let appended_path = source.path().join(format!("{name}.pack"));
        assert!(
            appended_path.is_file(),
            "the append did not publish the pack under the name its records earn"
        );
        let appended = fs::read(&appended_path).unwrap();
        assert_ne!(
            appended, whole,
            "the test did not build a differently laid out pack"
        );

        let (id, lease) = repo.lease_incoming_session(PUSH_SESSION_PREFIX).unwrap();
        repo.stage_incoming(&id, &format!("packs/{name}.pack"), &whole)
            .unwrap();
        assert_eq!(repo.publish_incoming(&id).unwrap(), 1);
        let stored = repo.dir().join("packs").join(format!("{name}.pack"));
        assert_eq!(fs::read(&stored).unwrap(), whole);

        let (id, second_lease) = repo.lease_incoming_session(PUSH_SESSION_PREFIX).unwrap();
        repo.stage_incoming(&id, &format!("packs/{name}.pack"), &appended)
            .unwrap();
        assert_eq!(
            repo.publish_incoming(&id).unwrap(),
            0,
            "a pack holding records this repository already stores was published again"
        );
        assert_eq!(fs::read(&stored).unwrap(), whole);
        drop(lease);
        drop(second_lease);
    }

    /// A name another session already holds is answered with another name, not by
    /// waiting for that session to finish: the push session registry opens areas
    /// while holding its own lock, and a wait there would stop every push to the
    /// repository for as long as the other session - a whole transfer, or an idle
    /// deadline - lives.
    #[test]
    fn a_staging_area_name_another_session_holds_is_skipped() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();

        let name = crate::util::unique_session_id(PUSH_SESSION_PREFIX);
        let held = repo.try_lease_incoming(&name).unwrap();
        assert!(held.is_some(), "a free name was not leased");
        assert!(
            repo.try_lease_incoming(&name).unwrap().is_none(),
            "a name another session holds was handed out again"
        );
        drop(held);
        assert!(
            repo.try_lease_incoming(&name).unwrap().is_some(),
            "a name whose session is gone was not given out again"
        );

        // The generator itself hands out a different name every time, so two
        // sessions opened in one clock tick never meet.
        let (first, first_lease) = repo.lease_incoming_session(PUSH_SESSION_PREFIX).unwrap();
        let (second, second_lease) = repo.lease_incoming_session(PUSH_SESSION_PREFIX).unwrap();
        assert_ne!(first, second);
        assert!(repo.incoming_path(&first).unwrap().is_dir());
        assert!(repo.incoming_path(&second).unwrap().is_dir());
        drop([first_lease, second_lease]);
    }

    #[test]
    fn a_ref_is_not_moved_to_a_commit_that_is_not_here() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let head = repo.head_commit().unwrap();
        let missing = CommitHash(Hash32::sha256(b"a commit that was never pushed"));

        let error = repo
            .update_ref_checked("refs/heads/other", None, missing, true)
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("not in this repository"),
            "{error:#}"
        );
        assert_eq!(repo.ref_hash("refs/heads/other").unwrap(), None);

        // The commit of a push that landed is accepted.
        repo.update_ref_checked("refs/heads/other", None, head, true)
            .unwrap();
        assert_eq!(repo.ref_hash("refs/heads/other").unwrap(), Some(head));

        // A commit record whose snapshot objects never arrived is refused too.
        let absent = ObjectHash(Hash32::sha256(b"an object that was never pushed"));
        let commit = Commit {
            parent: Some(head),
            root: absent,
            message: "half a push".to_owned(),
            author: "client".to_owned(),
            timestamp: 0,
            objects: vec![(SymbolHash::of("technical/app"), absent)],
        };
        let partial = commit.hash();
        let commit_path = crate::util::fanout_path(&repo.dir().join("commits"), partial.0);
        fs::create_dir_all(commit_path.parent().unwrap()).unwrap();
        fs::write(&commit_path, commit.encode()).unwrap();

        let error = repo
            .update_ref_checked("refs/heads/partial", None, partial, true)
            .unwrap_err();
        assert!(format!("{error:#}").contains("is missing"), "{error:#}");
        assert_eq!(repo.ref_hash("refs/heads/partial").unwrap(), None);
    }

    /// A record is filed under a name, and a push decides both. So a commit can
    /// arrive whose `parent` is the name it is filed under: following that chain
    /// never ends, and the request walking it holds `refs.lock` and the
    /// maintenance lock, which stops every ref update and every collection pass of
    /// the repository. The walk has to notice the loop instead of following it.
    #[test]
    fn a_ref_is_not_moved_to_a_commit_whose_history_loops() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let head_hash = repo.head_commit().unwrap();
        let head = repo.read_commit(head_hash).unwrap();

        let looped = CommitHash(Hash32::sha256(b"a commit filed under its own name"));
        let commit = Commit {
            parent: Some(looped),
            root: head.root,
            message: "loop".to_owned(),
            author: "client".to_owned(),
            timestamp: 0,
            objects: head.objects,
        };
        let path = crate::util::fanout_path(&repo.dir().join("commits"), looped.0);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, commit.encode()).unwrap();

        let (tx, rx) = mpsc::channel();
        let worker = repo.clone();
        thread::spawn(move || {
            let _ = tx.send(worker.update_ref_checked("refs/heads/looped", None, looped, true));
        });
        let result = rx
            .recv_timeout(Duration::from_secs(10))
            .expect("the ref update did not finish");
        let error = result.expect_err("a looped history was accepted");
        assert!(format!("{error:#}").contains("loops back"), "{error:#}");
        assert_eq!(repo.ref_hash("refs/heads/looped").unwrap(), None);
    }

    /// A record can be here and still be unreadable: a push that stopped in the
    /// middle leaves a file, and a file is what an existence check looks at. The
    /// branch would then be unopenable for every read, and `gc` keeps everything a
    /// commit reaches, so nothing repairs it.
    #[test]
    fn a_ref_is_not_moved_to_a_record_that_cannot_be_read() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let head_hash = repo.head_commit().unwrap();

        // An object record with the right magic and kind and nothing else: what an
        // upload that stopped after the header leaves behind.
        let broken = ObjectHash(Hash32::sha256(b"an object whose fields never arrived"));
        let record = [b"DSO2".as_slice(), &[1], &[ObjectKind::Root.tag()]].concat();
        let path = crate::util::fanout_path(&repo.dir().join("objects"), broken.0);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, &record).unwrap();

        let commit = Commit {
            parent: Some(head_hash),
            root: broken,
            message: "half an object".to_owned(),
            author: "client".to_owned(),
            timestamp: 0,
            objects: vec![(SymbolHash::of("root"), broken)],
        };
        let hash = commit.hash();
        let path = crate::util::fanout_path(&repo.dir().join("commits"), hash.0);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, commit.encode()).unwrap();

        let error = repo
            .update_ref_checked("refs/heads/broken", None, hash, true)
            .unwrap_err();
        // The record is refused before it is even decoded: its content is not what
        // the name it is stored under hashes to, which is the same shortage of
        // bytes seen from the other side.
        assert!(
            format!("{error:#}").contains("is not the content its name is the hash of"),
            "{error:#}"
        );
        assert_eq!(repo.ref_hash("refs/heads/broken").unwrap(), None);
    }

    /// A symbol record is the text its name is the hash of, so a pair of halves
    /// that disagree is a record this repository cannot serve.
    #[test]
    fn a_ref_is_not_moved_to_a_symbol_that_is_not_its_name() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let head_hash = repo.head_commit().unwrap();
        let head = repo.read_commit(head_hash).unwrap();

        let qname = SymbolHash(Hash32::sha256(b"a qname no record names"));
        let path = crate::util::fanout_path(&repo.dir().join("symbols"), qname.0);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, b"some other text").unwrap();

        let commit = Commit {
            parent: Some(head_hash),
            root: head.root,
            message: "a symbol that is not its name".to_owned(),
            author: "client".to_owned(),
            timestamp: 0,
            objects: vec![(qname, head.root)],
        };
        let hash = commit.hash();
        let path = crate::util::fanout_path(&repo.dir().join("commits"), hash.0);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, commit.encode()).unwrap();

        let error = repo
            .update_ref_checked("refs/heads/broken-symbol", None, hash, true)
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("is not the text its name is the hash of"),
            "{error:#}"
        );
        assert_eq!(repo.ref_hash("refs/heads/broken-symbol").unwrap(), None);
    }

    /// A branch listing is what a fetch asks for, and a push repacks: afterwards
    /// the symbol records are inside a pack and `symbols/` is empty, so a listing
    /// built by scanning that directory leaves the fetching side without the
    /// symbols its new objects name.
    #[test]
    fn a_branch_listing_names_symbols_that_live_in_a_pack() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let qname = repo.intern("technical/packed-symbol").unwrap();
        let relative = relative_record("symbols", qname.0);
        let files = repo
            .branch_record_files("main")
            .unwrap()
            .expect("the branch the repository has");
        assert!(files.contains(&relative));

        repo.repack().unwrap();
        assert!(
            list_files(&repo.dir().join("symbols")).unwrap().is_empty(),
            "repack left loose symbols behind"
        );
        let files = repo
            .branch_record_files("main")
            .unwrap()
            .expect("the branch the repository has");
        assert!(
            files.contains(&relative),
            "the listing lost a symbol that moved into a pack"
        );
        assert!(
            repo.record_bytes(&relative).unwrap().is_some(),
            "the listed path cannot be served"
        );
    }

    /// A branch that is not there is the listing's own answer, not a failed
    /// listing: the branch is read once, inside the listing, so there is no second
    /// read for a branch another client deletes in between, and a caller can
    /// answer `BRANCH_NOT_FOUND` instead of a server error.
    #[test]
    fn a_listing_of_a_branch_that_is_not_there_is_an_empty_answer() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        assert!(
            repo.branch_record_files("never-pushed").unwrap().is_none(),
            "a missing branch was reported as a listing, or as a failure"
        );
        assert!(repo.branch_record_files("main").unwrap().is_some());
    }

    /// The walk over a commit chain is there to check what one update brought, not
    /// what the repository already holds: a push uploads the commits down to the
    /// value it expected the ref to have and no further, so that value is where
    /// the walk ends. Walking through the history below it would make every ref
    /// update read the whole repository - under `refs.lock`, on the path a push, a
    /// `PUT refs`, a `REFSET` and a `pull --rebase` all take.
    #[test]
    fn a_ref_update_walks_no_further_than_the_value_it_expected() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let base = repo.head_commit().unwrap();
        let base_commit = repo.read_commit(base).unwrap();

        let next = Commit {
            parent: Some(base),
            root: base_commit.root,
            message: "one commit on top".to_owned(),
            author: "client".to_owned(),
            timestamp: 0,
            objects: base_commit.objects.clone(),
        };
        let next_hash = next.hash();
        let path = crate::util::fanout_path(&repo.dir().join("commits"), next_hash.0);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, next.encode()).unwrap();

        // A ref of its own, so the update below has a value to expect.
        repo.update_ref_checked("refs/heads/other", None, base, true)
            .unwrap();

        // The history under the value the update expects is this repository's own,
        // checked when the ref first reached it: a record missing there says
        // nothing about what this update brought, and must not refuse it.
        fs::remove_file(crate::util::fanout_path(
            &repo.dir().join("commits"),
            base.0,
        ))
        .unwrap();
        repo.update_ref_checked("refs/heads/other", Some(base), next_hash, true)
            .unwrap();
        assert_eq!(repo.ref_hash("refs/heads/other").unwrap(), Some(next_hash));

        // A commit above that value is what the update brought, and a chain that
        // does not lead back to it has to be readable all the way down.
        let missing = CommitHash(Hash32::sha256(b"a parent that was never pushed"));
        let orphan = Commit {
            parent: Some(missing),
            root: base_commit.root,
            message: "a parent that never arrived".to_owned(),
            author: "client".to_owned(),
            timestamp: 0,
            objects: base_commit.objects,
        };
        let orphan_hash = orphan.hash();
        let path = crate::util::fanout_path(&repo.dir().join("commits"), orphan_hash.0);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, orphan.encode()).unwrap();

        let error = repo
            .update_ref_checked("refs/heads/orphan", None, orphan_hash, true)
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("not in this repository"),
            "{error:#}"
        );
        assert_eq!(repo.ref_hash("refs/heads/orphan").unwrap(), None);
    }

    /// The commits between the value the update expected and `new` are what this
    /// request brought: they are as new to this repository as `new` itself, and a
    /// branch is read through its whole history - [`Repository::branch_record_files`]
    /// names the objects of every commit in it, and a client fails the whole fetch
    /// of the first one that is gone. Checking the parent commits as records only
    /// would move the ref onto a history nobody can fetch, and `gc` keeps that
    /// history as reachable roots, so nothing would repair it.
    #[test]
    fn a_ref_is_not_moved_to_a_history_whose_records_are_missing() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let base = repo.head_commit().unwrap();
        let base_commit = repo.read_commit(base).unwrap();

        // A commit in the middle whose snapshot names an object no upload brought.
        let absent = ObjectHash(Hash32::sha256(b"an object the push left behind"));
        let middle = Commit {
            parent: Some(base),
            root: base_commit.root,
            message: "the commit in the middle".to_owned(),
            author: "client".to_owned(),
            timestamp: 1,
            objects: vec![(SymbolHash::of("technical/middle"), absent)],
        };
        let middle_hash = middle.hash();
        let path = crate::util::fanout_path(&repo.dir().join("commits"), middle_hash.0);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, middle.encode()).unwrap();

        // The tip itself is complete: what is missing is only in the history below
        // it, which the update brings all the same.
        let tip = Commit {
            parent: Some(middle_hash),
            root: base_commit.root,
            message: "the tip".to_owned(),
            author: "client".to_owned(),
            timestamp: 2,
            objects: base_commit.objects.clone(),
        };
        let tip_hash = tip.hash();
        let path = crate::util::fanout_path(&repo.dir().join("commits"), tip_hash.0);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, tip.encode()).unwrap();

        repo.update_ref_checked("refs/heads/other", None, base, true)
            .unwrap();
        let error = repo
            .update_ref_checked("refs/heads/other", Some(base), tip_hash, true)
            .unwrap_err();
        assert!(format!("{error:#}").contains("is missing"), "{error:#}");
        assert_eq!(repo.ref_hash("refs/heads/other").unwrap(), Some(base));
    }

    /// A failed checkout must not change the repository. The local branch it would
    /// have created is a branch the user never switched to - `arche branch create`
    /// then calls it "already exists" - and, when the commit it names cannot be
    /// read, it is a `refs/heads/<branch>` that every read of the branch fails on.
    #[test]
    fn a_failed_checkout_leaves_no_branch_behind() {
        // A remote-tracking ref naming a commit this repository never received.
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let missing = CommitHash(Hash32::sha256(b"a commit the fetch never brought"));
        crate::protocol::write_ref_file(repo.dir(), "refs/remotes/origin/elsewhere", missing)
            .unwrap();

        assert!(repo.checkout("elsewhere", false).is_err());
        assert_eq!(repo.ref_hash("refs/heads/elsewhere").unwrap(), None);
        assert_eq!(repo.current_branch().unwrap(), "main");

        // A branch only the remote has, checked out with local changes in the way.
        let head = repo.head_commit().unwrap();
        let head_commit = repo.read_commit(head).unwrap();
        crate::protocol::write_ref_file(repo.dir(), "refs/remotes/origin/next", head).unwrap();
        let mut dirty = repo.worktree_snapshot().unwrap().as_ref().clone();
        dirty.insert(SymbolHash::of("technical/dirty"), head_commit.root);
        repo.write_snapshot(SnapshotName::Worktree, &dirty).unwrap();

        let error = repo.checkout("next", false).unwrap_err();
        assert!(format!("{error:#}").contains("local changes"), "{error:#}");
        assert_eq!(repo.ref_hash("refs/heads/next").unwrap(), None);
        assert_eq!(repo.current_branch().unwrap(), "main");
    }

    /// The journal of a multi-ref update is replayed by `Repository::open`, so it is
    /// on the path of every command: a journal cut short - what writing it in place
    /// used to leave behind when the process was killed inside the write - has to
    /// leave the repository openable. The ref a complete line names is applied, the
    /// one a half line names keeps the value it already had, which is exactly the
    /// state the killed process left.
    #[test]
    fn a_half_written_ref_journal_does_not_close_the_repository() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let head = repo.head_commit().unwrap();
        let journal = repo.dir().join("refs.transaction");
        let truncated = &head.to_hex()[..32];
        fs::write(
            &journal,
            format!(
                "refs/heads/kept\t{}\nrefs/heads/cut\t{truncated}\n",
                head.to_hex()
            ),
        )
        .unwrap();

        let reopened = Repository::open(temp.path()).expect("the repository stopped opening");
        assert_eq!(reopened.ref_hash("refs/heads/kept").unwrap(), Some(head));
        assert_eq!(reopened.ref_hash("refs/heads/cut").unwrap(), None);
        assert!(!journal.exists(), "the journal survived the replay");
    }

    /// A ref transaction is written before any ref moves and removed after the last
    /// one, so a process killed in between is recovered from it on the next open -
    /// and the refs it moved are all of them or, for a journal that never landed,
    /// none.
    #[test]
    fn a_ref_transaction_lands_whole_and_leaves_no_journal() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let head = repo.head_commit().unwrap();

        repo.update_refs_transaction(&[
            ("refs/heads/one".to_owned(), None, head, true),
            ("refs/heads/two".to_owned(), None, head, true),
        ])
        .unwrap();

        assert!(!repo.dir().join("refs.transaction").exists());
        assert_eq!(repo.ref_hash("refs/heads/one").unwrap(), Some(head));
        assert_eq!(repo.ref_hash("refs/heads/two").unwrap(), Some(head));

        // A journal left by a killed update is applied when the repository opens.
        crate::protocol::write_ref_file(repo.dir(), "refs/heads/three", head).unwrap();
        fs::write(
            repo.dir().join("refs.transaction"),
            format!("refs/heads/three\t{}\n", head.to_hex()),
        )
        .unwrap();
        let reopened = Repository::open(temp.path()).unwrap();
        assert_eq!(reopened.ref_hash("refs/heads/three").unwrap(), Some(head));
    }

    /// A pack is stored under the hash of its content, so its name is the whole of
    /// what a request for it asks for. A name nothing is stored under answers
    /// "not here"; handing back the bytes of another pack would store one pack
    /// under the other's name on the fetching side and lose what only the missing
    /// one holds - silently, because a clone adopts what it can read.
    #[test]
    fn a_pack_that_is_not_stored_is_not_answered_with_another_pack() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        repo.intern("technical/a-record-to-pack").unwrap();
        repo.repack().unwrap();

        let packs = list_files(&repo.dir().join("packs")).unwrap();
        assert_eq!(packs.len(), 1, "repack left {packs:?}");
        let stored = packs[0].file_name().unwrap().to_str().unwrap().to_owned();
        assert!(
            repo.record_bytes(&format!("packs/{stored}"))
                .unwrap()
                .is_some(),
            "the pack cannot be served by its own name"
        );

        // A second pack in the directory - what a repack that was killed between
        // writing the new file and removing the old one leaves - must not answer
        // for a name of its own.
        let second = Hash32::sha256(b"a pack left behind by a killed repack").to_hex();
        fs::copy(
            &packs[0],
            repo.dir().join("packs").join(format!("{second}.pack")),
        )
        .unwrap();
        let absent = Hash32::sha256(b"a pack that was never pushed").to_hex();
        assert_eq!(
            repo.record_bytes(&format!("packs/{absent}.pack")).unwrap(),
            None,
            "a name nothing is stored under was answered with another pack"
        );
        assert!(
            repo.record_bytes(&format!("packs/{second}.pack"))
                .unwrap()
                .is_some(),
            "a pack that is a file of its own cannot be served"
        );
    }
}
