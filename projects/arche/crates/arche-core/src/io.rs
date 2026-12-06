//! Object records: what each object writes, and how an older record is read.
//!
//! A record is the object kind and record version carried by the envelope, followed by the
//! fields `ObjectCodec::save` writes in the order `ObjectCodec::load_into` reads them. The
//! envelope itself belongs to the store and not to this module: a loose file has a magic,
//! a pack entry does not, which is why the codec only sees a [`crate::data::InputObject`]
//! or [`crate::data::OutputObject`] and never raw record bytes.
//!
//! The version is chosen per kind (`crate::object::object_version`), and a reader
//! normalizes every older version into the current inline form, so a loaded object always
//! has the same shape whatever version its record was written at. The v1 records keep the
//! fields that are now inline text, paragraph and topic lists as references to child
//! objects; `load_v1` resolves them through the store, and that walk is depth-limited
//! (`MAX_LEGACY_DOCUMENT_DEPTH`) because the length of the chain is chosen by whichever
//! repository sent the record.

use anyhow::{Result, bail};
use base64::Engine;
use sha2::{Digest, Sha256};

use crate::data::{InputObject, OutputObject};
use crate::hash::{Hash32, ObjectHash, SymbolHash};
use crate::object::*;
use crate::source::{SourcePath, SourceSpan};
use crate::store::Store;

/// A concrete design object that knows its own record format.
pub trait ObjectCodec: Sized {
    /// Read one object record. `store` resolves child objects referenced by
    /// older record versions so every loaded object exposes the current inline
    /// representation.
    fn load_into(&mut self, input: &mut dyn InputObject, store: &dyn Store) -> Result<()>;

    /// Write the object and return its object hash.
    ///
    /// Writing does not change the object: the fields a record holds are the fields the
    /// object has, and the name the write answers with is the [`crate::store::object_record_name`]
    /// of the bytes it wrote. That is what lets [`Object::symbols`] read a record out of an
    /// object it may not change, and what lets a repository check a record against the name
    /// it is stored under.
    fn save(&self, output: &mut dyn OutputObject) -> Result<Hash32>;
}

/// The version a codec writes, or an error when `output` declares another one.
///
/// A codec implements exactly one layout: the one [`object_version`] names for its kind. The
/// version in the record decides how a reader parses the fields that follow, so a record
/// written under any other version is a record no reader can decode - `version + 1` used to be
/// written with the v1 layout and stored under a valid content hash, and the failure only
/// showed up later, at the read of a record that looked intact. The caller chooses the
/// version (`crate::store::Store::create_object` accepts any), which is why the check belongs
/// here, in the codec that knows which version it implements, and not only at the call sites
/// that happen to pass `object_version(kind)`.
fn ensure_writing_version(output: &dyn OutputObject, kind: ObjectKind) -> Result<u8> {
    let version = output.version();
    let expected = object_version(kind);
    if version != expected {
        bail!("{kind:?} v{version} is read-only; save it as v{expected}");
    }
    Ok(version)
}

struct ObjectHasher {
    hasher: Sha256,
}

impl ObjectHasher {
    fn new(kind: ObjectKind, version: u8) -> Self {
        let mut hasher = Sha256::new();
        hasher.update([kind.tag(), version]);
        Self { hasher }
    }

    fn u8(&mut self, value: u8) {
        self.hasher.update([value]);
    }

    fn bool(&mut self, value: bool) {
        self.u8(u8::from(value));
    }

    fn u32(&mut self, value: u32) {
        self.hasher.update(value.to_le_bytes());
    }

    fn hash(&mut self, value: impl Into<Hash32>) {
        self.hasher.update(value.into().as_bytes());
    }

    fn symbol(&mut self, value: SymbolHash) {
        self.hash(value.0);
    }

    fn text(&mut self, value: &str) {
        self.u32(crate::codec::record_count(value.len()));
        self.hasher.update(value.as_bytes());
    }

    fn symbols(&mut self, values: &[SymbolHash]) {
        self.u32(crate::codec::record_count(values.len()));
        for value in values {
            self.symbol(*value);
        }
    }

    fn objects(&mut self, values: &[ObjectHash]) {
        self.u32(crate::codec::record_count(values.len()));
        for value in values {
            self.hash(value.0);
        }
    }

    fn source_path(&mut self, value: SourcePath) {
        self.symbol(value.path);
    }

    fn source_span(&mut self, value: SourceSpan) {
        self.symbol(value.path);
        self.u32(value.start);
        self.u32(value.end);
    }

    fn texts(&mut self, values: &[String]) {
        self.u32(crate::codec::record_count(values.len()));
        for value in values {
            self.text(value);
        }
    }

    fn paragraphs(&mut self, value: &ParagraphList) {
        self.texts(value.items());
    }

    fn topics(&mut self, value: &TopicList) {
        self.u32(crate::codec::record_count(value.items().len()));
        for topic in value.items() {
            self.text(topic.title());
            self.paragraphs(topic.body());
            self.bool(topic.image().is_some());
            if let Some(image) = topic.image() {
                self.hash(image.0);
            }
        }
    }

    fn finish(self) -> Hash32 {
        Hash32::from_bytes(self.hasher.finalize().into())
    }
}

fn write_paragraphs(output: &mut dyn OutputObject, value: &ParagraphList) {
    write_texts(output, value.items());
}

fn write_topics(output: &mut dyn OutputObject, value: &TopicList) {
    output.u32(crate::codec::record_count(value.items().len()));
    for topic in value.items() {
        output.text(topic.title());
        write_paragraphs(output, topic.body());
        output.bool(topic.image().is_some());
        if let Some(image) = topic.image() {
            output.object(image);
        }
    }
}

fn read_paragraphs(input: &mut dyn InputObject) -> Result<ParagraphList> {
    Ok(ParagraphList::new(read_texts(input)?))
}

fn read_topics(input: &mut dyn InputObject) -> Result<TopicList> {
    // A topic carries at least its title length, its body count and the image
    // flag, so a count the record cannot hold is rejected before it becomes a
    // capacity.
    let len = input.bounded_count(9)?;
    // `bounded_count` bounds how many elements the record can *hold*, not what
    // they cost in memory: a `Topic` is a `String`, a `ParagraphList` and an
    // `Option<ObjectHash>` (about 88 bytes) against at least nine bytes on the
    // wire. Reserving `len` of them would let one record of R bytes ask for
    // ~10R of memory, so the vector grows with the elements actually read.
    let mut topics = Vec::new();
    for _ in 0..len {
        let title = input.text()?;
        let body = read_paragraphs(input)?;
        let image = if input.bool()? {
            Some(input.object()?)
        } else {
            None
        };
        topics.push(match image {
            Some(image) => Topic::with_image(title, body, image),
            None => Topic::new(title, body),
        });
    }
    Ok(TopicList::new(topics))
}

/// How deep a legacy document field may nest before it is refused.
///
/// The depth of this walk is a number the other end picks: a record set that
/// arrives over a transfer can be a chain of `DocumentList`s, one item each, and
/// `Object::load` frames are large. `store::check_record_content` only checks
/// that a record's content hashes to its name, so nothing else bounds it; a few
/// thousand links would exhaust the stack of the thread reading it (`arche
/// serve` runs one thread per connection). Real documents nest a handful of
/// levels deep, so the limit is generous.
const MAX_LEGACY_DOCUMENT_DEPTH: usize = 64;

/// Resolve a legacy document field into an inline text list.
fn legacy_texts(store: &dyn Store, hash: ObjectHash) -> Result<Vec<String>> {
    if hash.is_zero() {
        return Ok(Vec::new());
    }
    let mut values = Vec::new();
    collect_legacy_texts(store, hash, &mut values, 0)?;
    Ok(values)
}

fn collect_legacy_texts(
    store: &dyn Store,
    hash: ObjectHash,
    values: &mut Vec<String>,
    depth: usize,
) -> Result<()> {
    if depth > MAX_LEGACY_DOCUMENT_DEPTH {
        bail!("legacy document field nests deeper than {MAX_LEGACY_DOCUMENT_DEPTH} levels");
    }
    match Object::load(store, hash)? {
        Object::DocumentText(value) => values.push(value.content().to_owned()),
        Object::DocumentList(value) => {
            for item in value.items() {
                collect_legacy_texts(store, *item, values, depth + 1)?;
            }
        }
        Object::DocumentParagraphList(value) => {
            for item in value.items() {
                collect_legacy_texts(store, *item, values, depth + 1)?;
            }
        }
        Object::DocumentTopic(value) => {
            if !value.title().trim().is_empty() {
                values.push(value.title().to_owned());
            }
            collect_legacy_texts(store, value.body().get(), values, depth + 1)?;
        }
        Object::DocumentCode(value) => values.push(value.source().to_owned()),
        Object::DocumentMermaid(value) => values.push(value.source().to_owned()),
        Object::DocumentHtml(value) => values.push(value.source().to_owned()),
        Object::DocumentImage(_) => {}
        _ => {}
    }
    Ok(())
}

/// Resolve a legacy document field into an inline paragraph list.
fn legacy_paragraphs(store: &dyn Store, hash: ObjectHash) -> Result<ParagraphList> {
    let mut values = Vec::new();
    if !hash.is_zero() {
        collect_legacy_texts(store, hash, &mut values, 0)?;
    }
    Ok(ParagraphList::new(values))
}

/// Resolve a legacy document field into an inline topic list.
fn legacy_topics(store: &dyn Store, hash: ObjectHash) -> Result<TopicList> {
    let mut topics = Vec::new();
    if !hash.is_zero() {
        collect_legacy_topics(store, hash, &mut topics, 0)?;
    }
    Ok(TopicList::new(topics))
}

fn legacy_topic_body(
    store: &dyn Store,
    hash: ObjectHash,
    depth: usize,
) -> Result<(ParagraphList, Option<ObjectHash>)> {
    if depth > MAX_LEGACY_DOCUMENT_DEPTH {
        bail!("legacy document field nests deeper than {MAX_LEGACY_DOCUMENT_DEPTH} levels");
    }
    let mut body = Vec::new();
    let mut image = None;
    if !hash.is_zero() {
        if let Object::DocumentParagraphList(value) = Object::load(store, hash)? {
            for item in value.items() {
                match Object::load(store, *item)? {
                    Object::DocumentImage(_) if image.is_none() => image = Some(*item),
                    Object::DocumentImage(_) => {}
                    _ => collect_legacy_texts(store, *item, &mut body, depth + 1)?,
                }
            }
        } else {
            collect_legacy_texts(store, hash, &mut body, depth + 1)?;
        }
    }
    Ok((ParagraphList::new(body), image))
}

fn collect_legacy_topics(
    store: &dyn Store,
    hash: ObjectHash,
    topics: &mut Vec<Topic>,
    depth: usize,
) -> Result<()> {
    if depth > MAX_LEGACY_DOCUMENT_DEPTH {
        bail!("legacy document field nests deeper than {MAX_LEGACY_DOCUMENT_DEPTH} levels");
    }
    match Object::load(store, hash)? {
        Object::DocumentParagraphList(value) => {
            for item in value.items() {
                collect_legacy_topics(store, *item, topics, depth + 1)?;
            }
        }
        Object::DocumentTopic(value) => {
            let (body, image) = legacy_topic_body(store, value.body().get(), depth + 1)?;
            topics.push(match image {
                Some(image) => Topic::with_image(value.title().to_owned(), body, image),
                None => Topic::new(value.title().to_owned(), body),
            });
        }
        Object::DocumentText(value) => topics.push(Topic::new(
            value.content().to_owned(),
            ParagraphList::default(),
        )),
        Object::DocumentImage(_) => topics.push(Topic::with_image(
            "图像".to_owned(),
            ParagraphList::default(),
            hash,
        )),
        Object::DocumentList(value) => {
            for item in value.items() {
                collect_legacy_topics(store, *item, topics, depth + 1)?;
            }
        }
        Object::DocumentCode(value) => topics.push(Topic::new(
            value.language().to_owned(),
            ParagraphList::new(vec![value.source().to_owned()]),
        )),
        Object::DocumentMermaid(value) => topics.push(Topic::new(
            "Mermaid".to_owned(),
            ParagraphList::new(vec![value.source().to_owned()]),
        )),
        Object::DocumentHtml(value) => topics.push(Topic::new(
            "HTML".to_owned(),
            ParagraphList::new(vec![value.source().to_owned()]),
        )),
        _ => {}
    }
    Ok(())
}

/// An [`OutputObject`] that keeps the symbol fields of a record and drops the
/// rest.
///
/// What an object names is decided by the code that writes its record, so that is
/// the code that enumerates its symbol fields: the sink is written by the same
/// `save` implementations that write the file, and can therefore not name a
/// different set than the record holds.
struct SymbolSink {
    kind: ObjectKind,
    symbols: Vec<SymbolHash>,
}

impl SymbolSink {
    fn new(kind: ObjectKind) -> Self {
        Self {
            kind,
            symbols: Vec::new(),
        }
    }

    fn into_symbols(self) -> Vec<SymbolHash> {
        self.symbols
    }
}

impl OutputObject for SymbolSink {
    fn version(&self) -> u8 {
        object_version(self.kind)
    }

    fn kind(&self) -> ObjectKind {
        self.kind
    }

    fn u8(&mut self, _value: u8) {}

    fn u16(&mut self, _value: u16) {}

    fn u32(&mut self, _value: u32) {}

    fn u64(&mut self, _value: u64) {}

    fn u128(&mut self, _value: u128) {}

    fn i8(&mut self, _value: i8) {}

    fn i16(&mut self, _value: i16) {}

    fn i32(&mut self, _value: i32) {}

    fn i64(&mut self, _value: i64) {}

    fn i128(&mut self, _value: i128) {}

    fn f32(&mut self, _value: f32) {}

    fn f64(&mut self, _value: f64) {}

    fn hash(&mut self, _value: Hash32) {}

    fn object(&mut self, _value: ObjectHash) {}

    fn text(&mut self, _value: &str) {}

    fn objects(&mut self, _values: &[ObjectHash]) {}

    fn symbol(&mut self, value: SymbolHash) {
        self.symbols.push(value);
    }

    fn symbols(&mut self, values: &[SymbolHash]) {
        self.symbols.extend_from_slice(values);
    }

    fn commit(self: Box<Self>) -> Result<ObjectHash> {
        // The collector keeps no record: it only asks a record what it names.
        Ok(ObjectHash::ZERO)
    }
}

impl Object {
    pub fn load(store: &dyn Store, hash: ObjectHash) -> Result<Self> {
        let mut input = store.open_object(hash)?;
        let mut object = Self::alloc(input.kind());
        object.load_into(input.as_mut(), store)?;
        input.finish()?;
        Ok(object)
    }

    fn load_into(&mut self, input: &mut dyn InputObject, store: &dyn Store) -> Result<()> {
        match self {
            Self::TechnicalRoot(value) => value.load_into(input, store),
            Self::RequirementRoot(value) => value.load_into(input, store),
            Self::ConceptDirectory(value) => value.load_into(input, store),
            Self::TechnicalSystem(value) => value.load_into(input, store),
            Self::TechnicalModule(value) => value.load_into(input, store),
            Self::Root(value) => value.load_into(input, store),
            Self::ObjectList(value) => value.load_into(input, store),
            Self::DocumentText(value) => value.load_into(input, store),
            Self::DocumentList(value) => value.load_into(input, store),
            Self::DocumentParagraphList(value) => value.load_into(input, store),
            Self::DocumentTopic(value) => value.load_into(input, store),
            Self::DocumentCode(value) => value.load_into(input, store),
            Self::DocumentMermaid(value) => value.load_into(input, store),
            Self::DocumentHtml(value) => value.load_into(input, store),
            Self::DocumentImage(value) => value.load_into(input, store),
            Self::Concept(value) => value.load_into(input, store),
            Self::RequirementUser(value) => value.load_into(input, store),
            Self::RequirementStory(value) => value.load_into(input, store),
            Self::RequirementSystem(value) => value.load_into(input, store),
            Self::RequirementModule(value) => value.load_into(input, store),
            Self::RequirementFunction(value) => value.load_into(input, store),
            Self::TechnicalDirectory(value) => value.load_into(input, store),
            Self::TechnicalFile(value) => value.load_into(input, store),
            Self::TechnicalLayer(value) => value.load_into(input, store),
            Self::TechnicalNamespace(value) => value.load_into(input, store),
            Self::TechnicalClass(value) => value.load_into(input, store),
            Self::TechnicalStruct(value) => value.load_into(input, store),
            Self::TechnicalEnum(value) => value.load_into(input, store),
            Self::TechnicalInterface(value) => value.load_into(input, store),
            Self::TechnicalMethod(value) => value.load_into(input, store),
            Self::TechnicalFunction(value) => value.load_into(input, store),
            Self::TechnicalMixin(value) => value.load_into(input, store),
            Self::TechnicalPart(value) => value.load_into(input, store),
            Self::TechnicalVariable(value) => value.load_into(input, store),
            Self::TechnicalConstant(value) => value.load_into(input, store),
            Self::TechnicalMember(value) => value.load_into(input, store),
            Self::TechnicalProperty(value) => value.load_into(input, store),
            Self::TechnicalEnumValue(value) => value.load_into(input, store),
            Self::TechnicalArgument(value) => value.load_into(input, store),
            Self::TechnicalReturnValue(value) => value.load_into(input, store),
            Self::ProjectRoot(value) => value.load_into(input, store),
            Self::ProjectDocument(value) => value.load_into(input, store),
            Self::InteractionRoot(value) => value.load_into(input, store),
            Self::InteractionSystemRoot(value) => value.load_into(input, store),
            Self::InteractionFlowRoot(value) => value.load_into(input, store),
            Self::InteractionSystem(value) => value.load_into(input, store),
            Self::InteractionElement(value) => value.load_into(input, store),
            Self::InteractionFlow(value) => value.load_into(input, store),
            Self::InteractionFlowDirectory(value) => value.load_into(input, store),
        }
    }

    /// Write this object's record into `store` and answer the name it is stored under.
    ///
    /// The record is written at the version `object_version(kind)` names, the object hash is
    /// the hash of the bytes [`Self::write`] produced, and the store publishes the record
    /// under that name - which is the value returned. This is [`Self::write`] plus a store
    /// to publish into.
    pub fn save(&self, store: &dyn Store) -> Result<ObjectHash> {
        let mut output = store.create_object(object_version(self.kind()), self.kind())?;
        self.write(output.as_mut())?;
        // The name comes back from `commit`, which hashes the record it published: this
        // method never names the record itself, so `save` / `symbols` / the record cannot
        // disagree about what the object is called.
        output.commit()
    }

    /// Write the record fields of this object through `output`, and answer the
    /// hash they earn.
    ///
    /// [`Self::save`] is this plus a store to publish into. A caller that wants
    /// what the record holds without storing it - the collection pass reading out
    /// the symbol fields - brings an output of its own. The output's version has to be
    /// `object_version(self.kind())`: a codec implements one layout, and one declared for
    /// another version is refused before any field is written (`ensure_writing_version`).
    pub fn write(&self, output: &mut dyn OutputObject) -> Result<Hash32> {
        Ok(match self {
            Self::TechnicalRoot(value) => value.save(output)?,
            Self::RequirementRoot(value) => value.save(output)?,
            Self::ConceptDirectory(value) => value.save(output)?,
            Self::TechnicalSystem(value) => value.save(output)?,
            Self::TechnicalModule(value) => value.save(output)?,
            Self::Root(value) => value.save(output)?,
            Self::ObjectList(value) => value.save(output)?,
            Self::DocumentText(value) => value.save(output)?,
            Self::DocumentList(value) => value.save(output)?,
            Self::DocumentParagraphList(value) => value.save(output)?,
            Self::DocumentTopic(value) => value.save(output)?,
            Self::DocumentCode(value) => value.save(output)?,
            Self::DocumentMermaid(value) => value.save(output)?,
            Self::DocumentHtml(value) => value.save(output)?,
            Self::DocumentImage(value) => value.save(output)?,
            Self::Concept(value) => value.save(output)?,
            Self::RequirementUser(value) => value.save(output)?,
            Self::RequirementStory(value) => value.save(output)?,
            Self::RequirementSystem(value) => value.save(output)?,
            Self::RequirementModule(value) => value.save(output)?,
            Self::RequirementFunction(value) => value.save(output)?,
            Self::TechnicalDirectory(value) => value.save(output)?,
            Self::TechnicalFile(value) => value.save(output)?,
            Self::TechnicalLayer(value) => value.save(output)?,
            Self::TechnicalNamespace(value) => value.save(output)?,
            Self::TechnicalClass(value) => value.save(output)?,
            Self::TechnicalStruct(value) => value.save(output)?,
            Self::TechnicalEnum(value) => value.save(output)?,
            Self::TechnicalInterface(value) => value.save(output)?,
            Self::TechnicalMethod(value) => value.save(output)?,
            Self::TechnicalFunction(value) => value.save(output)?,
            Self::TechnicalMixin(value) => value.save(output)?,
            Self::TechnicalPart(value) => value.save(output)?,
            Self::TechnicalVariable(value) => value.save(output)?,
            Self::TechnicalConstant(value) => value.save(output)?,
            Self::TechnicalMember(value) => value.save(output)?,
            Self::TechnicalProperty(value) => value.save(output)?,
            Self::TechnicalEnumValue(value) => value.save(output)?,
            Self::TechnicalArgument(value) => value.save(output)?,
            Self::TechnicalReturnValue(value) => value.save(output)?,
            Self::ProjectRoot(value) => value.save(output)?,
            Self::ProjectDocument(value) => value.save(output)?,
            Self::InteractionRoot(value) => value.save(output)?,
            Self::InteractionSystemRoot(value) => value.save(output)?,
            Self::InteractionFlowRoot(value) => value.save(output)?,
            Self::InteractionSystem(value) => value.save(output)?,
            Self::InteractionElement(value) => value.save(output)?,
            Self::InteractionFlow(value) => value.save(output)?,
            Self::InteractionFlowDirectory(value) => value.save(output)?,
        })
    }

    /// The symbol records this object's own record names: its qname and every
    /// other symbol field it stores.
    ///
    /// The fields are read out of the record instead of being listed here: what
    /// an object names is what its record writes, so a symbol field added to an
    /// object is collected without this having to be kept in step with the
    /// format. A symbol no record names cannot be reached from the object graph,
    /// which is what [`crate::Repository::gc`] collects.
    pub fn symbols(&self) -> Result<Vec<SymbolHash>> {
        // Read out of a record written by this object, not a copy of it: writing takes
        // `&self`, so collecting symbols costs the fields a sink keeps and not a deep copy
        // of every field the object has (a document image's bytes among them).
        let mut sink = SymbolSink::new(self.kind());
        self.write(&mut sink)?;
        Ok(sink.into_symbols())
    }

    /// The name this object's record earns, computed without storing anything.
    ///
    /// The name is `compute_object_hash(object_version(kind))`: [`Self::save`] writes a
    /// record at that version, and [`crate::store::object_record_name`] hashes the payload
    /// with the version it reads out of the record header. A name computed at any other
    /// version is one the repository never stores, so a caller comparing this value with a
    /// record name would never match - which is why the version is taken from the kind here
    /// rather than from the caller.
    pub fn compute_object_hash(&self) -> Hash32 {
        let version = object_version(self.kind());
        match self {
            Self::TechnicalRoot(value) => value.compute_object_hash(version),
            Self::RequirementRoot(value) => value.compute_object_hash(version),
            Self::ConceptDirectory(value) => value.compute_object_hash(version),
            Self::TechnicalSystem(value) => value.compute_object_hash(version),
            Self::TechnicalModule(value) => value.compute_object_hash(version),
            Self::Root(value) => value.compute_object_hash(version),
            Self::ObjectList(value) => value.compute_object_hash(version),
            Self::DocumentText(value) => value.compute_object_hash(version),
            Self::DocumentList(value) => value.compute_object_hash(version),
            Self::DocumentParagraphList(value) => value.compute_object_hash(version),
            Self::DocumentTopic(value) => value.compute_object_hash(version),
            Self::DocumentCode(value) => value.compute_object_hash(version),
            Self::DocumentMermaid(value) => value.compute_object_hash(version),
            Self::DocumentHtml(value) => value.compute_object_hash(version),
            Self::DocumentImage(value) => value.compute_object_hash(version),
            Self::Concept(value) => value.compute_object_hash(version),
            Self::RequirementUser(value) => value.compute_object_hash(version),
            Self::RequirementStory(value) => value.compute_object_hash(version),
            Self::RequirementSystem(value) => value.compute_object_hash(version),
            Self::RequirementModule(value) => value.compute_object_hash(version),
            Self::RequirementFunction(value) => value.compute_object_hash(version),
            Self::TechnicalDirectory(value) => value.compute_object_hash(version),
            Self::TechnicalFile(value) => value.compute_object_hash(version),
            Self::TechnicalLayer(value) => value.compute_object_hash(version),
            Self::TechnicalNamespace(value) => value.compute_object_hash(version),
            Self::TechnicalClass(value) => value.compute_object_hash(version),
            Self::TechnicalStruct(value) => value.compute_object_hash(version),
            Self::TechnicalEnum(value) => value.compute_object_hash(version),
            Self::TechnicalInterface(value) => value.compute_object_hash(version),
            Self::TechnicalMethod(value) => value.compute_object_hash(version),
            Self::TechnicalFunction(value) => value.compute_object_hash(version),
            Self::TechnicalMixin(value) => value.compute_object_hash(version),
            Self::TechnicalPart(value) => value.compute_object_hash(version),
            Self::TechnicalVariable(value) => value.compute_object_hash(version),
            Self::TechnicalConstant(value) => value.compute_object_hash(version),
            Self::TechnicalMember(value) => value.compute_object_hash(version),
            Self::TechnicalProperty(value) => value.compute_object_hash(version),
            Self::TechnicalEnumValue(value) => value.compute_object_hash(version),
            Self::TechnicalArgument(value) => value.compute_object_hash(version),
            Self::TechnicalReturnValue(value) => value.compute_object_hash(version),
            Self::ProjectRoot(value) => value.compute_object_hash(version),
            Self::ProjectDocument(value) => value.compute_object_hash(version),
            Self::InteractionRoot(value) => value.compute_object_hash(version),
            Self::InteractionSystemRoot(value) => value.compute_object_hash(version),
            Self::InteractionFlowRoot(value) => value.compute_object_hash(version),
            Self::InteractionSystem(value) => value.compute_object_hash(version),
            Self::InteractionElement(value) => value.compute_object_hash(version),
            Self::InteractionFlow(value) => value.compute_object_hash(version),
            Self::InteractionFlowDirectory(value) => value.compute_object_hash(version),
        }
    }
}

impl ObjectCodec for TechnicalRoot {
    fn load_into(&mut self, input: &mut dyn InputObject, _store: &dyn Store) -> Result<()> {
        match input.version() {
            1 => self.load_v1(input),
            version => bail!("unsupported TechnicalRoot version {version}"),
        }
    }

    fn save(&self, output: &mut dyn OutputObject) -> Result<Hash32> {
        ensure_writing_version(output, ObjectKind::TechnicalRoot)?;
        let object_hash = self.compute_object_hash(output.version());
        output.symbol(self.qname);
        output.symbol(self.name);
        output.symbol(self.parent);
        output.object(self.file);
        output.object(self.directory);
        output.object(self.namespace);
        output.object(self.system);
        Ok(object_hash)
    }
}

impl TechnicalRoot {
    fn load_v1(&mut self, input: &mut dyn InputObject) -> Result<()> {
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.file = input.object()?;
        self.directory = input.object()?;
        self.namespace = input.object()?;
        self.system = input.object()?;
        Ok(())
    }

    fn compute_object_hash(&self, version: u8) -> Hash32 {
        let mut object = ObjectHasher::new(ObjectKind::TechnicalRoot, version);
        object.symbol(self.qname);
        object.symbol(self.name);
        object.symbol(self.parent);
        object.hash(self.file);
        object.hash(self.directory);
        object.hash(self.namespace);
        object.hash(self.system);
        object.finish()
    }
}

impl ObjectCodec for RequirementRoot {
    fn load_into(&mut self, input: &mut dyn InputObject, _store: &dyn Store) -> Result<()> {
        match input.version() {
            1 => self.load_v1(input),
            version => bail!("unsupported RequirementRoot version {version}"),
        }
    }

    fn save(&self, output: &mut dyn OutputObject) -> Result<Hash32> {
        ensure_writing_version(output, ObjectKind::RequirementRoot)?;
        let object_hash = self.compute_object_hash(output.version());
        output.symbol(self.qname);
        output.symbol(self.name);
        output.symbol(self.parent);
        output.object(self.user);
        output.object(self.story);
        output.object(self.system);
        Ok(object_hash)
    }
}

impl RequirementRoot {
    fn load_v1(&mut self, input: &mut dyn InputObject) -> Result<()> {
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.user = input.object()?;
        self.story = input.object()?;
        self.system = input.object()?;
        Ok(())
    }

    fn compute_object_hash(&self, version: u8) -> Hash32 {
        let mut object = ObjectHasher::new(ObjectKind::RequirementRoot, version);
        object.symbol(self.qname);
        object.symbol(self.name);
        object.symbol(self.parent);
        object.hash(self.user);
        object.hash(self.story);
        object.hash(self.system);
        object.finish()
    }
}

impl ObjectCodec for ConceptDirectory {
    fn load_into(&mut self, input: &mut dyn InputObject, _store: &dyn Store) -> Result<()> {
        match input.version() {
            1 => self.load_v1(input),
            version => bail!("unsupported ConceptDirectory version {version}"),
        }
    }

    fn save(&self, output: &mut dyn OutputObject) -> Result<Hash32> {
        ensure_writing_version(output, ObjectKind::ConceptDirectory)?;
        let object_hash = self.compute_object_hash(output.version());
        output.symbol(self.qname);
        output.symbol(self.name);
        output.symbol(self.parent);
        output.object(self.directories);
        output.object(self.concepts);
        Ok(object_hash)
    }
}

impl ConceptDirectory {
    fn load_v1(&mut self, input: &mut dyn InputObject) -> Result<()> {
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.directories = input.object()?;
        self.concepts = input.object()?;
        Ok(())
    }

    fn compute_object_hash(&self, version: u8) -> Hash32 {
        let mut object = ObjectHasher::new(ObjectKind::ConceptDirectory, version);
        object.symbol(self.qname);
        object.symbol(self.name);
        object.symbol(self.parent);
        object.hash(self.directories);
        object.hash(self.concepts);
        object.finish()
    }
}

impl ObjectCodec for TechnicalSystem {
    fn load_into(&mut self, input: &mut dyn InputObject, store: &dyn Store) -> Result<()> {
        match input.version() {
            1 => self.load_v1(input, store),
            2 => self.load_v2(input),
            version => bail!("unsupported TechnicalSystem version {version}"),
        }
    }

    fn save(&self, output: &mut dyn OutputObject) -> Result<Hash32> {
        ensure_writing_version(output, ObjectKind::TechnicalSystem)?;
        let version = output.version();
        let object_hash = self.compute_object_hash(version);
        output.symbol(self.qname);
        output.symbol(self.name);
        output.symbol(self.parent);
        output.object(self.members);
        output.object(self.modules);
        output.object(self.layers);
        output.object(self.constants);
        output.object(self.variables);
        output.object(self.position);
        write_texts(output, &self.responsibilities);
        write_texts(output, &self.non_responsibilities);
        write_texts(output, &self.features);
        write_texts(output, &self.non_features);
        write_texts(output, &self.invariants);
        write_texts(output, &self.constraints);
        write_texts(output, &self.design_principles);
        write_texts(output, &self.external_dependencies);
        write_topics(output, &self.usage);
        write_topics(output, &self.design_points);
        Ok(object_hash)
    }
}

impl TechnicalSystem {
    fn load_v1(&mut self, input: &mut dyn InputObject, store: &dyn Store) -> Result<()> {
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.members = input.object()?;
        self.modules = input.object()?;
        self.layers = input.object()?;
        self.constants = input.object()?;
        self.variables = input.object()?;
        self.position = input.object()?;
        self.responsibilities = legacy_texts(store, input.object()?)?;
        self.non_responsibilities = legacy_texts(store, input.object()?)?;
        self.features = legacy_texts(store, input.object()?)?;
        self.non_features = legacy_texts(store, input.object()?)?;
        self.invariants = legacy_texts(store, input.object()?)?;
        self.constraints = legacy_texts(store, input.object()?)?;
        self.design_principles = legacy_texts(store, input.object()?)?;
        self.external_dependencies = legacy_texts(store, input.object()?)?;
        self.usage = legacy_topics(store, input.object()?)?;
        self.design_points = legacy_topics(store, input.object()?)?;
        Ok(())
    }

    fn load_v2(&mut self, input: &mut dyn InputObject) -> Result<()> {
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.members = input.object()?;
        self.modules = input.object()?;
        self.layers = input.object()?;
        self.constants = input.object()?;
        self.variables = input.object()?;
        self.position = input.object()?;
        self.responsibilities = read_texts(input)?;
        self.non_responsibilities = read_texts(input)?;
        self.features = read_texts(input)?;
        self.non_features = read_texts(input)?;
        self.invariants = read_texts(input)?;
        self.constraints = read_texts(input)?;
        self.design_principles = read_texts(input)?;
        self.external_dependencies = read_texts(input)?;
        self.usage = read_topics(input)?;
        self.design_points = read_topics(input)?;
        Ok(())
    }

    fn compute_object_hash(&self, version: u8) -> Hash32 {
        let mut object = ObjectHasher::new(ObjectKind::TechnicalSystem, version);
        object.symbol(self.qname);
        object.symbol(self.name);
        object.symbol(self.parent);
        object.hash(self.members);
        object.hash(self.modules);
        object.hash(self.layers);
        object.hash(self.constants);
        object.hash(self.variables);
        object.hash(self.position);
        object.texts(&self.responsibilities);
        object.texts(&self.non_responsibilities);
        object.texts(&self.features);
        object.texts(&self.non_features);
        object.texts(&self.invariants);
        object.texts(&self.constraints);
        object.texts(&self.design_principles);
        object.texts(&self.external_dependencies);
        object.topics(&self.usage);
        object.topics(&self.design_points);
        object.finish()
    }
}

impl ObjectCodec for TechnicalModule {
    fn load_into(&mut self, input: &mut dyn InputObject, store: &dyn Store) -> Result<()> {
        match input.version() {
            1 => self.load_v1(input, store),
            2 => self.load_v2(input),
            version => bail!("unsupported TechnicalModule version {version}"),
        }
    }

    fn save(&self, output: &mut dyn OutputObject) -> Result<Hash32> {
        ensure_writing_version(output, ObjectKind::TechnicalModule)?;
        let version = output.version();
        let object_hash = self.compute_object_hash(version);
        output.symbol(self.qname);
        output.symbol(self.name);
        output.symbol(self.parent);
        output.object(self.members);
        output.symbols(&self.dependencies);
        output.object(self.constants);
        output.object(self.variables);
        output.object(self.position);
        write_texts(output, &self.responsibilities);
        write_texts(output, &self.non_responsibilities);
        write_texts(output, &self.features);
        write_texts(output, &self.non_features);
        write_texts(output, &self.invariants);
        write_texts(output, &self.constraints);
        write_texts(output, &self.design_principles);
        write_topics(output, &self.usage);
        write_topics(output, &self.design_points);
        Ok(object_hash)
    }
}

impl TechnicalModule {
    fn load_v1(&mut self, input: &mut dyn InputObject, store: &dyn Store) -> Result<()> {
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.members = input.object()?;
        self.dependencies = input.symbols()?;
        self.constants = input.object()?;
        self.variables = input.object()?;
        self.position = input.object()?;
        self.responsibilities = legacy_texts(store, input.object()?)?;
        self.non_responsibilities = legacy_texts(store, input.object()?)?;
        self.features = legacy_texts(store, input.object()?)?;
        self.non_features = legacy_texts(store, input.object()?)?;
        self.invariants = legacy_texts(store, input.object()?)?;
        self.constraints = legacy_texts(store, input.object()?)?;
        self.design_principles = legacy_texts(store, input.object()?)?;
        self.usage = legacy_topics(store, input.object()?)?;
        self.design_points = legacy_topics(store, input.object()?)?;
        Ok(())
    }

    fn load_v2(&mut self, input: &mut dyn InputObject) -> Result<()> {
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.members = input.object()?;
        self.dependencies = input.symbols()?;
        self.constants = input.object()?;
        self.variables = input.object()?;
        self.position = input.object()?;
        self.responsibilities = read_texts(input)?;
        self.non_responsibilities = read_texts(input)?;
        self.features = read_texts(input)?;
        self.non_features = read_texts(input)?;
        self.invariants = read_texts(input)?;
        self.constraints = read_texts(input)?;
        self.design_principles = read_texts(input)?;
        self.usage = read_topics(input)?;
        self.design_points = read_topics(input)?;
        Ok(())
    }

    fn compute_object_hash(&self, version: u8) -> Hash32 {
        let mut object = ObjectHasher::new(ObjectKind::TechnicalModule, version);
        object.symbol(self.qname);
        object.symbol(self.name);
        object.symbol(self.parent);
        object.hash(self.members);
        object.symbols(&self.dependencies);
        object.hash(self.constants);
        object.hash(self.variables);
        object.hash(self.position);
        object.texts(&self.responsibilities);
        object.texts(&self.non_responsibilities);
        object.texts(&self.features);
        object.texts(&self.non_features);
        object.texts(&self.invariants);
        object.texts(&self.constraints);
        object.texts(&self.design_principles);
        object.topics(&self.usage);
        object.topics(&self.design_points);
        object.finish()
    }
}

impl ObjectCodec for Root {
    fn load_into(&mut self, input: &mut dyn InputObject, _store: &dyn Store) -> Result<()> {
        match input.version() {
            1 => self.load_v1(input),
            2 => self.load_v2(input),
            version => bail!("unsupported Root version {version}"),
        }
    }

    fn save(&self, output: &mut dyn OutputObject) -> Result<Hash32> {
        ensure_writing_version(output, ObjectKind::Root)?;
        let object_hash = self.compute_object_hash(output.version());
        output.symbol(self.qname);
        output.symbol(self.name);
        output.hash(self.source_commit.0);
        output.object(self.technical);
        output.object(self.requirement);
        output.object(self.concept);
        if output.version() >= 2 {
            output.object(self.interaction);
        }
        Ok(object_hash)
    }
}

impl Root {
    fn load_v1(&mut self, input: &mut dyn InputObject) -> Result<()> {
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.source_commit = crate::hash::GitCommit(input.hash()?);
        self.technical = input.object()?;
        self.requirement = input.object()?;
        self.concept = input.object()?;
        self.interaction = ObjectHash::ZERO;
        Ok(())
    }

    fn load_v2(&mut self, input: &mut dyn InputObject) -> Result<()> {
        self.load_v1(input)?;
        self.interaction = input.object()?;
        Ok(())
    }

    fn compute_object_hash(&self, version: u8) -> Hash32 {
        let mut object = ObjectHasher::new(ObjectKind::Root, version);
        object.symbol(self.qname);
        object.symbol(self.name);
        object.hash(self.source_commit.0);
        object.hash(self.technical);
        object.hash(self.requirement);
        object.hash(self.concept);
        if version >= 2 {
            object.hash(self.interaction);
        }
        object.finish()
    }
}

impl ObjectCodec for ProjectRoot {
    fn load_into(&mut self, input: &mut dyn InputObject, _store: &dyn Store) -> Result<()> {
        match input.version() {
            1 => self.load_v1(input),
            version => bail!("unsupported ProjectRoot version {version}"),
        }
    }

    fn save(&self, output: &mut dyn OutputObject) -> Result<Hash32> {
        ensure_writing_version(output, ObjectKind::ProjectRoot)?;
        let object_hash = self.compute_object_hash(output.version());
        output.symbol(self.qname);
        output.symbol(self.name);
        output.symbol(self.parent);
        output.object(self.document);
        Ok(object_hash)
    }
}

impl ProjectRoot {
    fn load_v1(&mut self, input: &mut dyn InputObject) -> Result<()> {
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.document = input.object()?;
        Ok(())
    }

    fn compute_object_hash(&self, version: u8) -> Hash32 {
        let mut object = ObjectHasher::new(ObjectKind::ProjectRoot, version);
        object.symbol(self.qname);
        object.symbol(self.name);
        object.symbol(self.parent);
        object.hash(self.document);
        object.finish()
    }
}

impl ObjectCodec for ProjectDocument {
    fn load_into(&mut self, input: &mut dyn InputObject, _store: &dyn Store) -> Result<()> {
        match input.version() {
            1 => self.load_v1(input),
            version => bail!("unsupported ProjectDocument version {version}"),
        }
    }

    fn save(&self, output: &mut dyn OutputObject) -> Result<Hash32> {
        ensure_writing_version(output, ObjectKind::ProjectDocument)?;
        let object_hash = self.compute_object_hash(output.version());
        output.symbol(self.qname);
        output.symbol(self.name);
        output.symbol(self.parent);
        output.object(self.document);
        Ok(object_hash)
    }
}

impl ProjectDocument {
    fn load_v1(&mut self, input: &mut dyn InputObject) -> Result<()> {
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.document = input.object()?;
        Ok(())
    }

    fn compute_object_hash(&self, version: u8) -> Hash32 {
        let mut object = ObjectHasher::new(ObjectKind::ProjectDocument, version);
        object.symbol(self.qname);
        object.symbol(self.name);
        object.symbol(self.parent);
        object.hash(self.document);
        object.finish()
    }
}

impl ObjectCodec for ObjectList {
    fn load_into(&mut self, input: &mut dyn InputObject, _store: &dyn Store) -> Result<()> {
        match input.version() {
            1 => self.load_v1(input),
            version => bail!("unsupported ObjectList version {version}"),
        }
    }

    fn save(&self, output: &mut dyn OutputObject) -> Result<Hash32> {
        ensure_writing_version(output, ObjectKind::ObjectList)?;
        let object_hash = self.compute_object_hash(output.version());
        output.symbol(self.qname);
        output.symbol(self.name);
        output.symbol(self.parent);
        output.objects(&self.items);
        Ok(object_hash)
    }
}

impl ObjectList {
    fn load_v1(&mut self, input: &mut dyn InputObject) -> Result<()> {
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.items = input.objects()?;
        Ok(())
    }

    fn compute_object_hash(&self, version: u8) -> Hash32 {
        let mut object = ObjectHasher::new(ObjectKind::ObjectList, version);
        object.symbol(self.qname);
        object.symbol(self.name);
        object.symbol(self.parent);
        object.objects(&self.items);
        object.finish()
    }
}

impl ObjectCodec for DocumentText {
    fn load_into(&mut self, input: &mut dyn InputObject, _store: &dyn Store) -> Result<()> {
        match input.version() {
            1 => self.load_v1(input),
            version => bail!("unsupported DocumentText version {version}"),
        }
    }

    fn save(&self, output: &mut dyn OutputObject) -> Result<Hash32> {
        ensure_writing_version(output, ObjectKind::DocumentText)?;
        let object_hash = self.compute_object_hash(output.version());
        output.symbol(self.qname);
        output.symbol(self.name);
        output.symbol(self.parent);
        output.text(&self.content);
        Ok(object_hash)
    }
}

impl DocumentText {
    fn load_v1(&mut self, input: &mut dyn InputObject) -> Result<()> {
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.content = input.text()?;
        Ok(())
    }

    fn compute_object_hash(&self, version: u8) -> Hash32 {
        let mut object = ObjectHasher::new(ObjectKind::DocumentText, version);
        object.symbol(self.qname);
        object.symbol(self.name);
        object.symbol(self.parent);
        object.text(&self.content);
        object.finish()
    }
}

impl ObjectCodec for DocumentList {
    fn load_into(&mut self, input: &mut dyn InputObject, _store: &dyn Store) -> Result<()> {
        match input.version() {
            1 => self.load_v1(input),
            version => bail!("unsupported DocumentList version {version}"),
        }
    }

    fn save(&self, output: &mut dyn OutputObject) -> Result<Hash32> {
        ensure_writing_version(output, ObjectKind::DocumentList)?;
        let object_hash = self.compute_object_hash(output.version());
        output.symbol(self.qname);
        output.symbol(self.name);
        output.symbol(self.parent);
        output.objects(&self.items);
        Ok(object_hash)
    }
}

impl DocumentList {
    fn load_v1(&mut self, input: &mut dyn InputObject) -> Result<()> {
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.items = input.objects()?;
        Ok(())
    }

    fn compute_object_hash(&self, version: u8) -> Hash32 {
        let mut object = ObjectHasher::new(ObjectKind::DocumentList, version);
        object.symbol(self.qname);
        object.symbol(self.name);
        object.symbol(self.parent);
        object.objects(&self.items);
        object.finish()
    }
}

impl ObjectCodec for DocumentParagraphList {
    fn load_into(&mut self, input: &mut dyn InputObject, _store: &dyn Store) -> Result<()> {
        match input.version() {
            1 => self.load_v1(input),
            version => bail!("unsupported DocumentParagraphList version {version}"),
        }
    }

    fn save(&self, output: &mut dyn OutputObject) -> Result<Hash32> {
        ensure_writing_version(output, ObjectKind::DocumentParagraphList)?;
        let object_hash = self.compute_object_hash(output.version());
        output.symbol(self.qname);
        output.symbol(self.name);
        output.symbol(self.parent);
        output.objects(&self.items);
        Ok(object_hash)
    }
}

impl DocumentParagraphList {
    fn load_v1(&mut self, input: &mut dyn InputObject) -> Result<()> {
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.items = input.objects()?;
        Ok(())
    }

    fn compute_object_hash(&self, version: u8) -> Hash32 {
        let mut object = ObjectHasher::new(ObjectKind::DocumentParagraphList, version);
        object.symbol(self.qname);
        object.symbol(self.name);
        object.symbol(self.parent);
        object.objects(&self.items);
        object.finish()
    }
}

impl ObjectCodec for DocumentTopic {
    fn load_into(&mut self, input: &mut dyn InputObject, _store: &dyn Store) -> Result<()> {
        match input.version() {
            1 => self.load_v1(input),
            version => bail!("unsupported DocumentTopic version {version}"),
        }
    }

    fn save(&self, output: &mut dyn OutputObject) -> Result<Hash32> {
        ensure_writing_version(output, ObjectKind::DocumentTopic)?;
        let object_hash = self.compute_object_hash(output.version());
        output.symbol(self.qname);
        output.symbol(self.name);
        output.symbol(self.parent);
        output.text(&self.title);
        output.object(self.body);
        Ok(object_hash)
    }
}

impl DocumentTopic {
    fn load_v1(&mut self, input: &mut dyn InputObject) -> Result<()> {
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.title = input.text()?;
        self.body = input.object()?;
        Ok(())
    }

    fn compute_object_hash(&self, version: u8) -> Hash32 {
        let mut object = ObjectHasher::new(ObjectKind::DocumentTopic, version);
        object.symbol(self.qname);
        object.symbol(self.name);
        object.symbol(self.parent);
        object.text(&self.title);
        object.hash(self.body);
        object.finish()
    }
}

impl ObjectCodec for DocumentCode {
    fn load_into(&mut self, input: &mut dyn InputObject, _store: &dyn Store) -> Result<()> {
        match input.version() {
            1 => self.load_v1(input),
            version => bail!("unsupported DocumentCode version {version}"),
        }
    }

    fn save(&self, output: &mut dyn OutputObject) -> Result<Hash32> {
        ensure_writing_version(output, ObjectKind::DocumentCode)?;
        let object_hash = self.compute_object_hash(output.version());
        output.symbol(self.qname);
        output.symbol(self.name);
        output.symbol(self.parent);
        output.text(&self.language);
        output.text(&self.source);
        Ok(object_hash)
    }
}

impl DocumentCode {
    fn load_v1(&mut self, input: &mut dyn InputObject) -> Result<()> {
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.language = input.text()?;
        self.source = input.text()?;
        Ok(())
    }

    fn compute_object_hash(&self, version: u8) -> Hash32 {
        let mut object = ObjectHasher::new(ObjectKind::DocumentCode, version);
        object.symbol(self.qname);
        object.symbol(self.name);
        object.symbol(self.parent);
        object.text(&self.language);
        object.text(&self.source);
        object.finish()
    }
}

impl ObjectCodec for DocumentMermaid {
    fn load_into(&mut self, input: &mut dyn InputObject, _store: &dyn Store) -> Result<()> {
        match input.version() {
            1 => self.load_v1(input),
            version => bail!("unsupported DocumentMermaid version {version}"),
        }
    }

    fn save(&self, output: &mut dyn OutputObject) -> Result<Hash32> {
        ensure_writing_version(output, ObjectKind::DocumentMermaid)?;
        let object_hash = self.compute_object_hash(output.version());
        output.symbol(self.qname);
        output.symbol(self.name);
        output.symbol(self.parent);
        output.text(&self.source);
        Ok(object_hash)
    }
}

impl DocumentMermaid {
    fn load_v1(&mut self, input: &mut dyn InputObject) -> Result<()> {
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.source = input.text()?;
        Ok(())
    }

    fn compute_object_hash(&self, version: u8) -> Hash32 {
        let mut object = ObjectHasher::new(ObjectKind::DocumentMermaid, version);
        object.symbol(self.qname);
        object.symbol(self.name);
        object.symbol(self.parent);
        object.text(&self.source);
        object.finish()
    }
}

impl ObjectCodec for DocumentHtml {
    fn load_into(&mut self, input: &mut dyn InputObject, _store: &dyn Store) -> Result<()> {
        match input.version() {
            1 => self.load_v1(input),
            version => bail!("unsupported DocumentHtml version {version}"),
        }
    }

    fn save(&self, output: &mut dyn OutputObject) -> Result<Hash32> {
        ensure_writing_version(output, ObjectKind::DocumentHtml)?;
        let object_hash = self.compute_object_hash(output.version());
        output.symbol(self.qname);
        output.symbol(self.name);
        output.symbol(self.parent);
        output.text(&self.source);
        Ok(object_hash)
    }
}

impl DocumentHtml {
    fn load_v1(&mut self, input: &mut dyn InputObject) -> Result<()> {
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.source = input.text()?;
        Ok(())
    }

    fn compute_object_hash(&self, version: u8) -> Hash32 {
        let mut object = ObjectHasher::new(ObjectKind::DocumentHtml, version);
        object.symbol(self.qname);
        object.symbol(self.name);
        object.symbol(self.parent);
        object.text(&self.source);
        object.finish()
    }
}

impl ObjectCodec for DocumentImage {
    fn load_into(&mut self, input: &mut dyn InputObject, _store: &dyn Store) -> Result<()> {
        match input.version() {
            1 => self.load_v1(input),
            version => bail!("unsupported DocumentImage version {version}"),
        }
    }

    fn save(&self, output: &mut dyn OutputObject) -> Result<Hash32> {
        ensure_writing_version(output, ObjectKind::DocumentImage)?;
        // The payload is encoded once: the name is computed over the same bytes the record
        // carries, and an image is the largest field any record has, so encoding twice means
        // two copies of it and two places that decide how it is written.
        let encoded = self.encoded_data();
        let object_hash = self.compute_object_hash_of(output.version(), &encoded);
        output.symbol(self.qname);
        output.symbol(self.name);
        output.symbol(self.parent);
        output.text(&self.media_type);
        output.text(&encoded);
        Ok(object_hash)
    }
}

impl DocumentImage {
    fn load_v1(&mut self, input: &mut dyn InputObject) -> Result<()> {
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.media_type = input.text()?;
        let encoded = input.text()?;
        self.data = base64::engine::general_purpose::STANDARD
            .decode(encoded.as_bytes())
            .map_err(|error| anyhow::anyhow!("invalid DocumentImage data: {error}"))?;
        Ok(())
    }

    fn encoded_data(&self) -> String {
        base64::engine::general_purpose::STANDARD.encode(&self.data)
    }

    fn compute_object_hash(&self, version: u8) -> Hash32 {
        self.compute_object_hash_of(version, &self.encoded_data())
    }

    /// The name of the record whose payload is already `encoded`.
    ///
    /// [`ObjectCodec::save`] encodes the payload once and hands the same text to both, so the
    /// name and the record can never be derived from two different encodings.
    fn compute_object_hash_of(&self, version: u8, encoded: &str) -> Hash32 {
        let mut object = ObjectHasher::new(ObjectKind::DocumentImage, version);
        object.symbol(self.qname);
        object.symbol(self.name);
        object.symbol(self.parent);
        object.text(&self.media_type);
        object.text(encoded);
        object.finish()
    }
}

impl ObjectCodec for Concept {
    fn load_into(&mut self, input: &mut dyn InputObject, store: &dyn Store) -> Result<()> {
        match input.version() {
            1 => self.load_v1(input, store),
            2 => self.load_v2(input),
            version => bail!("unsupported Concept version {version}"),
        }
    }

    fn save(&self, output: &mut dyn OutputObject) -> Result<Hash32> {
        ensure_writing_version(output, ObjectKind::Concept)?;
        let version = output.version();
        let object_hash = self.compute_object_hash(version);
        output.symbol(self.qname);
        output.symbol(self.name);
        output.symbol(self.parent);
        output.text(&self.display_name);
        write_paragraphs(output, &self.explanation);
        Ok(object_hash)
    }
}

impl Concept {
    fn load_v1(&mut self, input: &mut dyn InputObject, store: &dyn Store) -> Result<()> {
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.display_name = input.text()?;
        self.explanation = legacy_paragraphs(store, input.object()?)?;
        Ok(())
    }

    fn load_v2(&mut self, input: &mut dyn InputObject) -> Result<()> {
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.display_name = input.text()?;
        self.explanation = read_paragraphs(input)?;
        Ok(())
    }

    fn compute_object_hash(&self, version: u8) -> Hash32 {
        let mut object = ObjectHasher::new(ObjectKind::Concept, version);
        object.symbol(self.qname);
        object.symbol(self.name);
        object.symbol(self.parent);
        object.text(&self.display_name);
        object.paragraphs(&self.explanation);
        object.finish()
    }
}

impl ObjectCodec for RequirementUser {
    fn load_into(&mut self, input: &mut dyn InputObject, store: &dyn Store) -> Result<()> {
        match input.version() {
            1 | 2 => self.load_v1(input, store),
            3 => self.load_v3(input),
            version => bail!("unsupported RequirementUser version {version}"),
        }
    }

    fn save(&self, output: &mut dyn OutputObject) -> Result<Hash32> {
        ensure_writing_version(output, ObjectKind::RequirementUser)?;
        let version = output.version();
        let object_hash = self.compute_object_hash(version);
        output.symbol(self.qname);
        output.symbol(self.name);
        output.symbol(self.parent);
        output.text(&self.display_name);
        output.text(&self.age);
        output.text(&self.occupation);
        write_texts(output, &self.situations);
        write_texts(output, &self.hobbies);
        write_texts(output, &self.needs);
        output.u8(self.priority);
        output.symbols(&self.stories);
        Ok(object_hash)
    }
}

impl RequirementUser {
    fn load_v1(&mut self, input: &mut dyn InputObject, store: &dyn Store) -> Result<()> {
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        // v1 named this field real_name; v2 renamed it to display_name.
        self.display_name = input.text()?;
        self.age = input.text()?;
        self.occupation = input.text()?;
        self.situations = legacy_texts(store, input.object()?)?;
        self.hobbies = legacy_texts(store, input.object()?)?;
        self.needs = legacy_texts(store, input.object()?)?;
        self.priority = input.u8()?;
        self.stories = input.symbols()?;
        Ok(())
    }

    fn load_v3(&mut self, input: &mut dyn InputObject) -> Result<()> {
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.display_name = input.text()?;
        self.age = input.text()?;
        self.occupation = input.text()?;
        self.situations = read_texts(input)?;
        self.hobbies = read_texts(input)?;
        self.needs = read_texts(input)?;
        self.priority = input.u8()?;
        self.stories = input.symbols()?;
        Ok(())
    }

    fn compute_object_hash(&self, version: u8) -> Hash32 {
        let mut object = ObjectHasher::new(ObjectKind::RequirementUser, version);
        object.symbol(self.qname);
        object.symbol(self.name);
        object.symbol(self.parent);
        object.text(&self.display_name);
        object.text(&self.age);
        object.text(&self.occupation);
        object.texts(&self.situations);
        object.texts(&self.hobbies);
        object.texts(&self.needs);
        object.u8(self.priority);
        object.symbols(&self.stories);
        object.finish()
    }
}

impl ObjectCodec for RequirementStory {
    fn load_into(&mut self, input: &mut dyn InputObject, store: &dyn Store) -> Result<()> {
        match input.version() {
            1 => self.load_v1(input, store),
            2 => self.load_v2(input, store),
            3 => self.load_v3(input, store),
            4 => self.load_v4(input),
            version => bail!("unsupported RequirementStory version {version}"),
        }
    }

    fn save(&self, output: &mut dyn OutputObject) -> Result<Hash32> {
        ensure_writing_version(output, ObjectKind::RequirementStory)?;
        let version = output.version();
        // The record and its name are the same fields: `compute_object_hash` hashes
        // exactly what is written below, so nothing is dropped on the way out. A story
        // whose supporters name its protagonist is a data error `arche check` reports
        // ([`crate::requirement_check`], and [`crate::repo::Repository::check`] for the
        // reference fields); dropping the entry here hid it and stored the object's
        // name as the hash of bytes that were not its content.
        let object_hash = self.compute_object_hash(version);
        output.symbol(self.qname);
        output.symbol(self.name);
        output.symbol(self.parent);
        write_texts(output, &self.preconditions);
        output.u8(self.frequency);
        output.object(self.narrative);
        write_texts(output, &self.requirement);
        output.symbols(&self.supporters);
        output.symbols(&self.functions);
        output.symbol(self.protagonist);
        output.text(&self.display_name);
        Ok(object_hash)
    }
}

impl RequirementStory {
    fn load_v1(&mut self, input: &mut dyn InputObject, store: &dyn Store) -> Result<()> {
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.preconditions = legacy_texts(store, input.object()?)?;
        self.frequency = input.u8()?;
        self.narrative = input.object()?;
        self.requirement = legacy_texts(store, input.object()?)?;
        self.supporters = input.symbols()?;
        self.functions = input.symbols()?;
        // v1 had no protagonist or display_name fields.
        self.protagonist = SymbolHash::ZERO;
        self.display_name.clear();
        Ok(())
    }

    fn load_v2(&mut self, input: &mut dyn InputObject, store: &dyn Store) -> Result<()> {
        self.load_v1(input, store)?;
        self.protagonist = input.symbol()?;
        // The supporters are kept as the record wrote them, protagonist included: the
        // record is the object, and "the protagonist is also a supporter" is a data
        // error `arche check` reports rather than one a read may silently rewrite.
        // Old v2 stories stored a trailing flow document.
        match input.remaining() {
            0 => {}
            32 => {
                let _ = input.object()?;
            }
            remaining => bail!(
                "unsupported RequirementStory v2 payload: {remaining} bytes after protagonist"
            ),
        }
        Ok(())
    }

    fn load_v3(&mut self, input: &mut dyn InputObject, store: &dyn Store) -> Result<()> {
        self.load_v1(input, store)?;
        self.protagonist = input.symbol()?;
        self.display_name = input.text()?;
        if input.remaining() != 0 {
            bail!(
                "unsupported RequirementStory v3 payload: {} bytes after display_name",
                input.remaining()
            );
        }
        Ok(())
    }

    fn load_v4(&mut self, input: &mut dyn InputObject) -> Result<()> {
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.preconditions = read_texts(input)?;
        self.frequency = input.u8()?;
        self.narrative = input.object()?;
        self.requirement = read_texts(input)?;
        self.supporters = input.symbols()?;
        self.functions = input.symbols()?;
        self.protagonist = input.symbol()?;
        self.display_name = input.text()?;
        Ok(())
    }

    fn compute_object_hash(&self, version: u8) -> Hash32 {
        let mut object = ObjectHasher::new(ObjectKind::RequirementStory, version);
        object.symbol(self.qname);
        object.symbol(self.name);
        object.symbol(self.parent);
        object.texts(&self.preconditions);
        object.u8(self.frequency);
        object.hash(self.narrative);
        object.texts(&self.requirement);
        object.symbols(&self.supporters);
        object.symbols(&self.functions);
        if version >= 2 {
            object.symbol(self.protagonist);
        }
        if version >= 3 {
            object.text(&self.display_name);
        }
        object.finish()
    }
}

impl ObjectCodec for RequirementSystem {
    fn load_into(&mut self, input: &mut dyn InputObject, _store: &dyn Store) -> Result<()> {
        match input.version() {
            1 => self.load_v1(input),
            2 => self.load_v2(input),
            3 => self.load_v3(input),
            version => bail!("unsupported RequirementSystem version {version}"),
        }
    }

    fn save(&self, output: &mut dyn OutputObject) -> Result<Hash32> {
        ensure_writing_version(output, ObjectKind::RequirementSystem)?;
        let version = output.version();
        let object_hash = self.compute_object_hash(version);
        output.symbol(self.qname);
        output.symbol(self.name);
        output.symbol(self.parent);
        output.text(&self.display_name);
        output.object(self.position);
        output.object(self.app_form);
        output.symbols(&self.users);
        output.object(self.modules);
        Ok(object_hash)
    }
}

impl RequirementSystem {
    fn load_v1(&mut self, input: &mut dyn InputObject) -> Result<()> {
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.modules = input.object()?;
        self.app_form = input.object()?;
        // v1/v2-only fields are dropped; hash checking is disabled.
        let _ = input.object()?;
        let _ = input.object()?;
        let _ = input.object()?;
        let _ = input.object()?;
        Ok(())
    }

    fn load_v2(&mut self, input: &mut dyn InputObject) -> Result<()> {
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.position = input.object()?;
        self.modules = input.object()?;
        self.app_form = input.object()?;
        let _ = input.object()?;
        let _ = input.object()?;
        let _ = input.object()?;
        let _ = input.object()?;
        Ok(())
    }

    fn load_v3(&mut self, input: &mut dyn InputObject) -> Result<()> {
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.display_name = input.text()?;
        self.position = input.object()?;
        self.app_form = input.object()?;
        self.users = input.symbols()?;
        self.modules = input.object()?;
        Ok(())
    }

    fn compute_object_hash(&self, version: u8) -> Hash32 {
        let mut object = ObjectHasher::new(ObjectKind::RequirementSystem, version);
        object.symbol(self.qname);
        object.symbol(self.name);
        object.symbol(self.parent);
        object.text(&self.display_name);
        object.hash(self.position);
        object.hash(self.app_form);
        object.symbols(&self.users);
        object.hash(self.modules);
        object.finish()
    }
}

impl ObjectCodec for RequirementModule {
    fn load_into(&mut self, input: &mut dyn InputObject, _store: &dyn Store) -> Result<()> {
        match input.version() {
            1 => self.load_v1(input),
            2 => self.load_v2(input),
            version => bail!("unsupported RequirementModule version {version}"),
        }
    }

    fn save(&self, output: &mut dyn OutputObject) -> Result<Hash32> {
        ensure_writing_version(output, ObjectKind::RequirementModule)?;
        let version = output.version();
        let object_hash = self.compute_object_hash(version);
        output.symbol(self.qname);
        output.symbol(self.name);
        output.symbol(self.parent);
        output.text(&self.display_name);
        output.object(self.position);
        output.object(self.functions);
        Ok(object_hash)
    }
}

impl RequirementModule {
    fn load_v1(&mut self, input: &mut dyn InputObject) -> Result<()> {
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.functions = input.object()?;
        // v1-only fields are dropped; hash checking is disabled.
        let _ = input.object()?;
        let _ = input.object()?;
        let _ = input.object()?;
        let _ = input.object()?;
        Ok(())
    }

    fn load_v2(&mut self, input: &mut dyn InputObject) -> Result<()> {
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.display_name = input.text()?;
        self.position = input.object()?;
        self.functions = input.object()?;
        Ok(())
    }

    fn compute_object_hash(&self, version: u8) -> Hash32 {
        let mut object = ObjectHasher::new(ObjectKind::RequirementModule, version);
        object.symbol(self.qname);
        object.symbol(self.name);
        object.symbol(self.parent);
        object.text(&self.display_name);
        object.hash(self.position);
        object.hash(self.functions);
        object.finish()
    }
}

impl ObjectCodec for RequirementFunction {
    fn load_into(&mut self, input: &mut dyn InputObject, store: &dyn Store) -> Result<()> {
        match input.version() {
            1 => self.load_v1(input, store),
            2 => self.load_v2(input, store),
            3 => self.load_v3(input, store),
            4 => self.load_v4(input, store),
            5 => self.load_v5(input, store),
            6 => self.load_v6(input, store),
            7 => self.load_v7(input),
            version => bail!("unsupported RequirementFunction version {version}"),
        }
    }

    fn save(&self, output: &mut dyn OutputObject) -> Result<Hash32> {
        ensure_writing_version(output, ObjectKind::RequirementFunction)?;
        let version = output.version();
        let object_hash = self.compute_object_hash(version);
        output.symbol(self.qname);
        output.symbol(self.name);
        output.symbol(self.parent);
        output.text(&self.display_name);
        output.u8(self.function_type);
        output.object(self.position);
        write_texts(output, &self.preconditions);
        write_texts(output, &self.inputs);
        write_texts(output, &self.outputs);
        write_texts(output, &self.effects);
        Ok(object_hash)
    }
}

impl RequirementFunction {
    fn load_v1(&mut self, input: &mut dyn InputObject, store: &dyn Store) -> Result<()> {
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        let _ = input.object()?; // legacy flow
        let _ = input.object()?; // removed interactions field
        let _ = input.object()?; // legacy initiator
        let _ = input.object()?; // legacy system_change
        self.preconditions = legacy_texts(store, input.object()?)?;
        let _ = input.object()?; // legacy feedback
        let _ = input.object()?; // legacy description
        Ok(())
    }

    fn load_v2(&mut self, input: &mut dyn InputObject, store: &dyn Store) -> Result<()> {
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.display_name = input.text()?;
        self.function_type = input.u8()?;
        self.position = input.object()?;
        self.preconditions = legacy_texts(store, input.object()?)?;
        self.inputs = legacy_texts(store, input.object()?)?;
        self.outputs = legacy_texts(store, input.object()?)?;
        // v2 was extended in place. Detect the layouts from the remaining
        // record length instead of invalidating objects written earlier.
        self.effects = match input.remaining() {
            224 | 96 | 64 => legacy_texts(store, input.object()?)?,
            192 => Vec::new(),
            remaining => {
                bail!("unsupported RequirementFunction v2 payload: {remaining} bytes after outputs")
            }
        };
        match input.remaining() {
            192 => {
                let _ = input.object()?; // legacy flow
                let _ = input.object()?; // removed interactions field
                let _ = input.object()?; // legacy initiator
                let _ = input.object()?; // legacy system_change
                let _ = input.object()?; // legacy feedback
                let _ = input.object()?; // legacy description
            }
            64 => {
                let _ = input.object()?; // legacy flow
                let _ = input.object()?; // removed interactions field
            }
            32 => {
                let _ = input.object()?; // removed interactions field
            }
            remaining => {
                bail!("unsupported RequirementFunction v2 payload: {remaining} bytes after effects")
            }
        }
        Ok(())
    }

    fn load_v3(&mut self, input: &mut dyn InputObject, store: &dyn Store) -> Result<()> {
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.display_name = input.text()?;
        self.function_type = input.u8()?;
        let _ = input.object()?; // legacy flow
        let _ = input.object()?; // removed interactions field
        let _ = input.object()?; // legacy initiator
        let _ = input.object()?; // legacy system_change
        self.preconditions = legacy_texts(store, input.object()?)?;
        let _ = input.object()?; // legacy feedback
        let _ = input.object()?; // legacy description
        Ok(())
    }

    fn load_v4(&mut self, input: &mut dyn InputObject, store: &dyn Store) -> Result<()> {
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.display_name = input.text()?;
        self.function_type = input.u8()?;
        self.position = input.object()?;
        let _ = input.object()?; // legacy flow
        let _ = input.object()?; // removed interactions field
        let _ = input.object()?; // legacy initiator
        let _ = input.object()?; // legacy system_change
        self.preconditions = legacy_texts(store, input.object()?)?;
        let _ = input.object()?; // legacy feedback
        let _ = input.object()?; // legacy description
        Ok(())
    }

    fn load_v5(&mut self, input: &mut dyn InputObject, store: &dyn Store) -> Result<()> {
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.display_name = input.text()?;
        self.function_type = input.u8()?;
        self.position = input.object()?;
        self.preconditions = legacy_texts(store, input.object()?)?;
        let _ = input.object()?; // legacy flow
        let _ = input.object()?; // removed interactions field
        let _ = input.object()?; // legacy initiator
        let _ = input.object()?; // legacy system_change
        let _ = input.object()?; // legacy feedback
        let _ = input.object()?; // legacy description
        Ok(())
    }

    fn load_v6(&mut self, input: &mut dyn InputObject, store: &dyn Store) -> Result<()> {
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.display_name = input.text()?;
        self.function_type = input.u8()?;
        self.position = input.object()?;
        self.preconditions = legacy_texts(store, input.object()?)?;
        self.inputs = legacy_texts(store, input.object()?)?;
        self.outputs = legacy_texts(store, input.object()?)?;
        self.effects = legacy_texts(store, input.object()?)?;
        Ok(())
    }

    fn load_v7(&mut self, input: &mut dyn InputObject) -> Result<()> {
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.display_name = input.text()?;
        self.function_type = input.u8()?;
        self.position = input.object()?;
        self.preconditions = read_texts(input)?;
        self.inputs = read_texts(input)?;
        self.outputs = read_texts(input)?;
        self.effects = read_texts(input)?;
        Ok(())
    }

    fn compute_object_hash(&self, version: u8) -> Hash32 {
        let mut object = ObjectHasher::new(ObjectKind::RequirementFunction, version);
        object.symbol(self.qname);
        object.symbol(self.name);
        object.symbol(self.parent);
        object.text(&self.display_name);
        object.u8(self.function_type);
        object.hash(self.position);
        object.texts(&self.preconditions);
        object.texts(&self.inputs);
        object.texts(&self.outputs);
        object.texts(&self.effects);
        object.finish()
    }
}

impl ObjectCodec for TechnicalDirectory {
    fn load_into(&mut self, input: &mut dyn InputObject, _store: &dyn Store) -> Result<()> {
        match input.version() {
            1 => self.load_v1(input),
            version => bail!("unsupported TechnicalDirectory version {version}"),
        }
    }

    fn save(&self, output: &mut dyn OutputObject) -> Result<Hash32> {
        ensure_writing_version(output, ObjectKind::TechnicalDirectory)?;
        let object_hash = self.compute_object_hash(output.version());
        output.symbol(self.qname);
        output.symbol(self.name);
        output.symbol(self.parent);
        output.source_path(self.source);
        output.object(self.children);
        output.object(self.position);
        Ok(object_hash)
    }
}

impl TechnicalDirectory {
    fn load_v1(&mut self, input: &mut dyn InputObject) -> Result<()> {
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.source = input.source_path()?;
        self.children = input.object()?;
        self.position = input.object()?;
        Ok(())
    }

    fn compute_object_hash(&self, version: u8) -> Hash32 {
        let mut object = ObjectHasher::new(ObjectKind::TechnicalDirectory, version);
        object.symbol(self.qname);
        object.symbol(self.name);
        object.symbol(self.parent);
        object.source_path(self.source);
        object.hash(self.children);
        object.hash(self.position);
        object.finish()
    }
}

impl ObjectCodec for TechnicalFile {
    fn load_into(&mut self, input: &mut dyn InputObject, _store: &dyn Store) -> Result<()> {
        match input.version() {
            1 => self.load_v1(input),
            version => bail!("unsupported TechnicalFile version {version}"),
        }
    }

    fn save(&self, output: &mut dyn OutputObject) -> Result<Hash32> {
        ensure_writing_version(output, ObjectKind::TechnicalFile)?;
        let object_hash = self.compute_object_hash(output.version());
        output.symbol(self.qname);
        output.symbol(self.name);
        output.symbol(self.parent);
        output.source_path(self.source);
        output.object(self.entities);
        output.object(self.position);
        Ok(object_hash)
    }
}

impl TechnicalFile {
    fn load_v1(&mut self, input: &mut dyn InputObject) -> Result<()> {
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.source = input.source_path()?;
        self.entities = input.object()?;
        self.position = input.object()?;
        Ok(())
    }

    fn compute_object_hash(&self, version: u8) -> Hash32 {
        let mut object = ObjectHasher::new(ObjectKind::TechnicalFile, version);
        object.symbol(self.qname);
        object.symbol(self.name);
        object.symbol(self.parent);
        object.source_path(self.source);
        object.hash(self.entities);
        object.hash(self.position);
        object.finish()
    }
}

impl ObjectCodec for TechnicalLayer {
    fn load_into(&mut self, input: &mut dyn InputObject, _store: &dyn Store) -> Result<()> {
        match input.version() {
            1 => self.load_v1(input),
            version => bail!("unsupported TechnicalLayer version {version}"),
        }
    }

    fn save(&self, output: &mut dyn OutputObject) -> Result<Hash32> {
        ensure_writing_version(output, ObjectKind::TechnicalLayer)?;
        let object_hash = self.compute_object_hash(output.version());
        output.symbol(self.qname);
        output.symbol(self.name);
        output.symbol(self.parent);
        output.object(self.members);
        output.symbols(&self.dependencies);
        output.object(self.position);
        Ok(object_hash)
    }
}

impl TechnicalLayer {
    fn load_v1(&mut self, input: &mut dyn InputObject) -> Result<()> {
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.members = input.object()?;
        self.dependencies = input.symbols()?;
        self.position = input.object()?;
        Ok(())
    }

    fn compute_object_hash(&self, version: u8) -> Hash32 {
        let mut object = ObjectHasher::new(ObjectKind::TechnicalLayer, version);
        object.symbol(self.qname);
        object.symbol(self.name);
        object.symbol(self.parent);
        object.hash(self.members);
        object.symbols(&self.dependencies);
        object.hash(self.position);
        object.finish()
    }
}

impl ObjectCodec for TechnicalNamespace {
    fn load_into(&mut self, input: &mut dyn InputObject, _store: &dyn Store) -> Result<()> {
        match input.version() {
            1 => self.load_v1(input),
            version => bail!("unsupported TechnicalNamespace version {version}"),
        }
    }

    fn save(&self, output: &mut dyn OutputObject) -> Result<Hash32> {
        ensure_writing_version(output, ObjectKind::TechnicalNamespace)?;
        let object_hash = self.compute_object_hash(output.version());
        output.symbol(self.qname);
        output.symbol(self.name);
        output.symbol(self.parent);
        output.object(self.children);
        output.object(self.entities);
        output.object(self.constants);
        output.object(self.variables);
        output.object(self.position);
        Ok(object_hash)
    }
}

impl TechnicalNamespace {
    fn load_v1(&mut self, input: &mut dyn InputObject) -> Result<()> {
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.children = input.object()?;
        self.entities = input.object()?;
        self.constants = input.object()?;
        self.variables = input.object()?;
        self.position = input.object()?;
        Ok(())
    }

    fn compute_object_hash(&self, version: u8) -> Hash32 {
        let mut object = ObjectHasher::new(ObjectKind::TechnicalNamespace, version);
        object.symbol(self.qname);
        object.symbol(self.name);
        object.symbol(self.parent);
        object.hash(self.children);
        object.hash(self.entities);
        object.hash(self.constants);
        object.hash(self.variables);
        object.hash(self.position);
        object.finish()
    }
}

impl ObjectCodec for TechnicalClass {
    fn load_into(&mut self, input: &mut dyn InputObject, store: &dyn Store) -> Result<()> {
        match input.version() {
            1 | 2 => self.load_v1(input, store),
            version => bail!("unsupported TechnicalClass version {version}"),
        }
    }

    fn save(&self, output: &mut dyn OutputObject) -> Result<Hash32> {
        ensure_writing_version(output, ObjectKind::TechnicalClass)?;
        let object_hash = self.compute_object_hash(output.version());
        output.symbol(self.qname);
        output.symbol(self.name);
        output.symbol(self.parent);
        output.symbol(self.namespace);
        output.symbol(self.file);
        output.symbol(self.module);
        output.source_span(self.source);
        output.symbol(self.superclass);
        output.symbols(&self.interfaces);
        output.symbols(&self.mixins);
        output.symbols(&self.explicit_dependencies);
        output.symbols(&self.implicit_dependencies);
        output.object(self.method);
        output.object(self.types);
        output.object(self.parts);
        output.object(self.constants);
        output.object(self.members);
        output.object(self.properties);
        output.object(self.position);
        write_texts(output, &self.responsibilities);
        write_texts(output, &self.non_responsibilities);
        write_texts(output, &self.features);
        write_texts(output, &self.non_features);
        write_texts(output, &self.invariants);
        write_texts(output, &self.constraints);
        write_texts(output, &self.design_principles);
        write_topics(output, &self.usage);
        write_topics(output, &self.design_points);
        Ok(object_hash)
    }
}

impl TechnicalClass {
    fn load_v1(&mut self, input: &mut dyn InputObject, store: &dyn Store) -> Result<()> {
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.namespace = input.symbol()?;
        self.file = input.symbol()?;
        self.module = input.symbol()?;
        self.source = input.source_span()?;
        self.superclass = input.symbol()?;
        self.interfaces = input.symbols()?;
        self.mixins = input.symbols()?;
        self.explicit_dependencies = input.symbols()?;
        self.implicit_dependencies = input.symbols()?;
        self.method = input.object()?;
        self.types = input.object()?;
        self.parts = input.object()?;
        self.constants = input.object()?;
        self.members = input.object()?;
        self.properties = input.object()?;
        self.position = input.object()?;
        if input.version() >= 2 {
            self.responsibilities = read_texts(input)?;
            self.non_responsibilities = read_texts(input)?;
            self.features = read_texts(input)?;
            self.non_features = read_texts(input)?;
            self.invariants = read_texts(input)?;
            self.constraints = read_texts(input)?;
            self.design_principles = read_texts(input)?;
            self.usage = read_topics(input)?;
            self.design_points = read_topics(input)?;
            return Ok(());
        }
        self.responsibilities = legacy_texts(store, input.object()?)?;
        self.non_responsibilities = legacy_texts(store, input.object()?)?;
        self.features = legacy_texts(store, input.object()?)?;
        self.non_features = legacy_texts(store, input.object()?)?;
        self.invariants = legacy_texts(store, input.object()?)?;
        self.constraints = legacy_texts(store, input.object()?)?;
        self.design_principles = legacy_texts(store, input.object()?)?;
        self.usage = legacy_topics(store, input.object()?)?;
        self.design_points = legacy_topics(store, input.object()?)?;
        Ok(())
    }

    fn compute_object_hash(&self, version: u8) -> Hash32 {
        let mut object = ObjectHasher::new(ObjectKind::TechnicalClass, version);
        object.symbol(self.qname);
        object.symbol(self.name);
        object.symbol(self.parent);
        object.symbol(self.namespace);
        object.symbol(self.file);
        object.symbol(self.module);
        object.source_span(self.source);
        object.symbol(self.superclass);
        object.symbols(&self.interfaces);
        object.symbols(&self.mixins);
        object.symbols(&self.explicit_dependencies);
        object.symbols(&self.implicit_dependencies);
        object.hash(self.method);
        object.hash(self.types);
        object.hash(self.parts);
        object.hash(self.constants);
        object.hash(self.members);
        object.hash(self.properties);
        object.hash(self.position);
        object.texts(&self.responsibilities);
        object.texts(&self.non_responsibilities);
        object.texts(&self.features);
        object.texts(&self.non_features);
        object.texts(&self.invariants);
        object.texts(&self.constraints);
        object.texts(&self.design_principles);
        object.topics(&self.usage);
        object.topics(&self.design_points);
        object.finish()
    }
}

impl ObjectCodec for TechnicalStruct {
    fn load_into(&mut self, input: &mut dyn InputObject, store: &dyn Store) -> Result<()> {
        match input.version() {
            1 | 2 => self.load_v1(input, store),
            version => bail!("unsupported TechnicalStruct version {version}"),
        }
    }

    fn save(&self, output: &mut dyn OutputObject) -> Result<Hash32> {
        ensure_writing_version(output, ObjectKind::TechnicalStruct)?;
        let object_hash = self.compute_object_hash(output.version());
        output.symbol(self.qname);
        output.symbol(self.name);
        output.symbol(self.parent);
        output.symbol(self.namespace);
        output.symbol(self.file);
        output.symbol(self.module);
        output.source_span(self.source);
        output.symbols(&self.dependencies);
        output.object(self.method);
        output.object(self.types);
        output.object(self.constants);
        output.object(self.members);
        output.object(self.position);
        write_texts(output, &self.invariants);
        Ok(object_hash)
    }
}

impl TechnicalStruct {
    fn load_v1(&mut self, input: &mut dyn InputObject, store: &dyn Store) -> Result<()> {
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.namespace = input.symbol()?;
        self.file = input.symbol()?;
        self.module = input.symbol()?;
        self.source = input.source_span()?;
        self.dependencies = input.symbols()?;
        self.method = input.object()?;
        self.types = input.object()?;
        self.constants = input.object()?;
        self.members = input.object()?;
        self.position = input.object()?;
        if input.version() >= 2 {
            self.invariants = read_texts(input)?;
            return Ok(());
        }
        self.invariants = legacy_texts(store, input.object()?)?;
        Ok(())
    }

    fn compute_object_hash(&self, version: u8) -> Hash32 {
        let mut object = ObjectHasher::new(ObjectKind::TechnicalStruct, version);
        object.symbol(self.qname);
        object.symbol(self.name);
        object.symbol(self.parent);
        object.symbol(self.namespace);
        object.symbol(self.file);
        object.symbol(self.module);
        object.source_span(self.source);
        object.symbols(&self.dependencies);
        object.hash(self.method);
        object.hash(self.types);
        object.hash(self.constants);
        object.hash(self.members);
        object.hash(self.position);
        object.texts(&self.invariants);
        object.finish()
    }
}

impl ObjectCodec for TechnicalEnum {
    fn load_into(&mut self, input: &mut dyn InputObject, _store: &dyn Store) -> Result<()> {
        match input.version() {
            1 => self.load_v1(input),
            version => bail!("unsupported TechnicalEnum version {version}"),
        }
    }

    fn save(&self, output: &mut dyn OutputObject) -> Result<Hash32> {
        ensure_writing_version(output, ObjectKind::TechnicalEnum)?;
        let object_hash = self.compute_object_hash(output.version());
        output.symbol(self.qname);
        output.symbol(self.name);
        output.symbol(self.parent);
        output.symbol(self.namespace);
        output.symbol(self.file);
        output.symbol(self.module);
        output.source_span(self.source);
        output.symbols(&self.dependencies);
        output.object(self.values);
        output.object(self.position);
        Ok(object_hash)
    }
}

impl TechnicalEnum {
    fn load_v1(&mut self, input: &mut dyn InputObject) -> Result<()> {
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.namespace = input.symbol()?;
        self.file = input.symbol()?;
        self.module = input.symbol()?;
        self.source = input.source_span()?;
        self.dependencies = input.symbols()?;
        self.values = input.object()?;
        self.position = input.object()?;
        Ok(())
    }

    fn compute_object_hash(&self, version: u8) -> Hash32 {
        let mut object = ObjectHasher::new(ObjectKind::TechnicalEnum, version);
        object.symbol(self.qname);
        object.symbol(self.name);
        object.symbol(self.parent);
        object.symbol(self.namespace);
        object.symbol(self.file);
        object.symbol(self.module);
        object.source_span(self.source);
        object.symbols(&self.dependencies);
        object.hash(self.values);
        object.hash(self.position);
        object.finish()
    }
}

impl ObjectCodec for TechnicalInterface {
    fn load_into(&mut self, input: &mut dyn InputObject, store: &dyn Store) -> Result<()> {
        match input.version() {
            1 | 2 => self.load_v1(input, store),
            version => bail!("unsupported TechnicalInterface version {version}"),
        }
    }

    fn save(&self, output: &mut dyn OutputObject) -> Result<Hash32> {
        ensure_writing_version(output, ObjectKind::TechnicalInterface)?;
        let object_hash = self.compute_object_hash(output.version());
        output.symbol(self.qname);
        output.symbol(self.name);
        output.symbol(self.parent);
        output.symbol(self.namespace);
        output.symbol(self.file);
        output.symbol(self.module);
        output.source_span(self.source);
        output.symbol(self.extends);
        output.symbols(&self.dependencies);
        output.object(self.methods);
        output.object(self.position);
        write_texts(output, &self.responsibilities);
        write_texts(output, &self.non_responsibilities);
        write_texts(output, &self.features);
        write_texts(output, &self.non_features);
        write_texts(output, &self.invariants);
        write_topics(output, &self.usage);
        write_topics(output, &self.design_points);
        Ok(object_hash)
    }
}

impl TechnicalInterface {
    fn load_v1(&mut self, input: &mut dyn InputObject, store: &dyn Store) -> Result<()> {
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.namespace = input.symbol()?;
        self.file = input.symbol()?;
        self.module = input.symbol()?;
        self.source = input.source_span()?;
        self.extends = input.symbol()?;
        self.dependencies = input.symbols()?;
        self.methods = input.object()?;
        self.position = input.object()?;
        if input.version() >= 2 {
            self.responsibilities = read_texts(input)?;
            self.non_responsibilities = read_texts(input)?;
            self.features = read_texts(input)?;
            self.non_features = read_texts(input)?;
            self.invariants = read_texts(input)?;
            self.usage = read_topics(input)?;
            self.design_points = read_topics(input)?;
            return Ok(());
        }
        self.responsibilities = legacy_texts(store, input.object()?)?;
        self.non_responsibilities = legacy_texts(store, input.object()?)?;
        self.features = legacy_texts(store, input.object()?)?;
        self.non_features = legacy_texts(store, input.object()?)?;
        self.invariants = legacy_texts(store, input.object()?)?;
        self.usage = legacy_topics(store, input.object()?)?;
        self.design_points = legacy_topics(store, input.object()?)?;
        Ok(())
    }

    fn compute_object_hash(&self, version: u8) -> Hash32 {
        let mut object = ObjectHasher::new(ObjectKind::TechnicalInterface, version);
        object.symbol(self.qname);
        object.symbol(self.name);
        object.symbol(self.parent);
        object.symbol(self.namespace);
        object.symbol(self.file);
        object.symbol(self.module);
        object.source_span(self.source);
        object.symbol(self.extends);
        object.symbols(&self.dependencies);
        object.hash(self.methods);
        object.hash(self.position);
        object.texts(&self.responsibilities);
        object.texts(&self.non_responsibilities);
        object.texts(&self.features);
        object.texts(&self.non_features);
        object.texts(&self.invariants);
        object.topics(&self.usage);
        object.topics(&self.design_points);
        object.finish()
    }
}

impl ObjectCodec for TechnicalMethod {
    fn load_into(&mut self, input: &mut dyn InputObject, store: &dyn Store) -> Result<()> {
        match input.version() {
            1 | 2 => self.load_v1(input, store),
            version => bail!("unsupported TechnicalMethod version {version}"),
        }
    }

    fn save(&self, output: &mut dyn OutputObject) -> Result<Hash32> {
        ensure_writing_version(output, ObjectKind::TechnicalMethod)?;
        let object_hash = self.compute_object_hash(output.version());
        output.symbol(self.qname);
        output.symbol(self.name);
        output.symbol(self.parent);
        output.source_span(self.source);
        output.bool(self.is_static);
        output.bool(self.is_async);
        output.bool(self.is_abstract);
        output.bool(self.is_const);
        output.symbol(self.overrides);
        output.symbols(&self.explicit_dependencies);
        output.symbols(&self.implicit_dependencies);
        output.object(self.position);
        output.object(self.arguments);
        output.object(self.return_value);
        write_topics(output, &self.usage);
        write_topics(output, &self.design_points);
        Ok(object_hash)
    }
}

impl TechnicalMethod {
    fn load_v1(&mut self, input: &mut dyn InputObject, store: &dyn Store) -> Result<()> {
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.source = input.source_span()?;
        self.is_static = input.bool()?;
        self.is_async = input.bool()?;
        self.is_abstract = input.bool()?;
        self.is_const = input.bool()?;
        self.overrides = input.symbol()?;
        self.explicit_dependencies = input.symbols()?;
        self.implicit_dependencies = input.symbols()?;
        self.position = input.object()?;
        self.arguments = input.object()?;
        self.return_value = input.object()?;
        if input.version() >= 2 {
            self.usage = read_topics(input)?;
            self.design_points = read_topics(input)?;
            return Ok(());
        }
        self.usage = legacy_topics(store, input.object()?)?;
        self.design_points = legacy_topics(store, input.object()?)?;
        Ok(())
    }

    fn compute_object_hash(&self, version: u8) -> Hash32 {
        let mut object = ObjectHasher::new(ObjectKind::TechnicalMethod, version);
        object.symbol(self.qname);
        object.symbol(self.name);
        object.symbol(self.parent);
        object.source_span(self.source);
        object.bool(self.is_static);
        object.bool(self.is_async);
        object.bool(self.is_abstract);
        object.bool(self.is_const);
        object.symbol(self.overrides);
        object.symbols(&self.explicit_dependencies);
        object.symbols(&self.implicit_dependencies);
        object.hash(self.position);
        object.hash(self.arguments);
        object.hash(self.return_value);
        object.topics(&self.usage);
        object.topics(&self.design_points);
        object.finish()
    }
}

impl ObjectCodec for TechnicalFunction {
    fn load_into(&mut self, input: &mut dyn InputObject, store: &dyn Store) -> Result<()> {
        match input.version() {
            1 | 2 => self.load_v1(input, store),
            version => bail!("unsupported TechnicalFunction version {version}"),
        }
    }

    fn save(&self, output: &mut dyn OutputObject) -> Result<Hash32> {
        ensure_writing_version(output, ObjectKind::TechnicalFunction)?;
        let object_hash = self.compute_object_hash(output.version());
        output.symbol(self.qname);
        output.symbol(self.name);
        output.symbol(self.parent);
        output.symbol(self.namespace);
        output.symbol(self.file);
        output.symbol(self.module);
        output.source_span(self.source);
        output.bool(self.is_async);
        output.symbols(&self.explicit_dependencies);
        output.symbols(&self.implicit_dependencies);
        output.object(self.position);
        output.object(self.arguments);
        output.object(self.return_value);
        write_topics(output, &self.usage);
        write_topics(output, &self.design_points);
        Ok(object_hash)
    }
}

impl TechnicalFunction {
    fn load_v1(&mut self, input: &mut dyn InputObject, store: &dyn Store) -> Result<()> {
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.namespace = input.symbol()?;
        self.file = input.symbol()?;
        self.module = input.symbol()?;
        self.source = input.source_span()?;
        self.is_async = input.bool()?;
        self.explicit_dependencies = input.symbols()?;
        self.implicit_dependencies = input.symbols()?;
        self.position = input.object()?;
        self.arguments = input.object()?;
        self.return_value = input.object()?;
        if input.version() >= 2 {
            self.usage = read_topics(input)?;
            self.design_points = read_topics(input)?;
            return Ok(());
        }
        self.usage = legacy_topics(store, input.object()?)?;
        self.design_points = legacy_topics(store, input.object()?)?;
        Ok(())
    }

    fn compute_object_hash(&self, version: u8) -> Hash32 {
        let mut object = ObjectHasher::new(ObjectKind::TechnicalFunction, version);
        object.symbol(self.qname);
        object.symbol(self.name);
        object.symbol(self.parent);
        object.symbol(self.namespace);
        object.symbol(self.file);
        object.symbol(self.module);
        object.source_span(self.source);
        object.bool(self.is_async);
        object.symbols(&self.explicit_dependencies);
        object.symbols(&self.implicit_dependencies);
        object.hash(self.position);
        object.hash(self.arguments);
        object.hash(self.return_value);
        object.topics(&self.usage);
        object.topics(&self.design_points);
        object.finish()
    }
}

impl ObjectCodec for TechnicalMixin {
    fn load_into(&mut self, input: &mut dyn InputObject, store: &dyn Store) -> Result<()> {
        match input.version() {
            1 | 2 => self.load_v1(input, store),
            version => bail!("unsupported TechnicalMixin version {version}"),
        }
    }

    fn save(&self, output: &mut dyn OutputObject) -> Result<Hash32> {
        ensure_writing_version(output, ObjectKind::TechnicalMixin)?;
        let object_hash = self.compute_object_hash(output.version());
        output.symbol(self.qname);
        output.symbol(self.name);
        output.symbol(self.parent);
        output.symbol(self.namespace);
        output.symbol(self.file);
        output.symbol(self.module);
        output.source_span(self.source);
        output.symbols(&self.on);
        output.symbol(self.superclass);
        output.symbols(&self.interfaces);
        output.symbols(&self.mixins);
        output.symbols(&self.explicit_dependencies);
        output.symbols(&self.implicit_dependencies);
        output.object(self.methods);
        output.object(self.types);
        output.object(self.position);
        write_texts(output, &self.responsibilities);
        write_texts(output, &self.non_responsibilities);
        write_texts(output, &self.features);
        write_texts(output, &self.non_features);
        write_texts(output, &self.invariants);
        write_topics(output, &self.usage);
        write_topics(output, &self.design_points);
        Ok(object_hash)
    }
}

impl TechnicalMixin {
    fn load_v1(&mut self, input: &mut dyn InputObject, store: &dyn Store) -> Result<()> {
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.namespace = input.symbol()?;
        self.file = input.symbol()?;
        self.module = input.symbol()?;
        self.source = input.source_span()?;
        self.on = input.symbols()?;
        self.superclass = input.symbol()?;
        self.interfaces = input.symbols()?;
        self.mixins = input.symbols()?;
        self.explicit_dependencies = input.symbols()?;
        self.implicit_dependencies = input.symbols()?;
        self.methods = input.object()?;
        self.types = input.object()?;
        self.position = input.object()?;
        if input.version() >= 2 {
            self.responsibilities = read_texts(input)?;
            self.non_responsibilities = read_texts(input)?;
            self.features = read_texts(input)?;
            self.non_features = read_texts(input)?;
            self.invariants = read_texts(input)?;
            self.usage = read_topics(input)?;
            self.design_points = read_topics(input)?;
            return Ok(());
        }
        self.responsibilities = legacy_texts(store, input.object()?)?;
        self.non_responsibilities = legacy_texts(store, input.object()?)?;
        self.features = legacy_texts(store, input.object()?)?;
        self.non_features = legacy_texts(store, input.object()?)?;
        self.invariants = legacy_texts(store, input.object()?)?;
        self.usage = legacy_topics(store, input.object()?)?;
        self.design_points = legacy_topics(store, input.object()?)?;
        Ok(())
    }

    fn compute_object_hash(&self, version: u8) -> Hash32 {
        let mut object = ObjectHasher::new(ObjectKind::TechnicalMixin, version);
        object.symbol(self.qname);
        object.symbol(self.name);
        object.symbol(self.parent);
        object.symbol(self.namespace);
        object.symbol(self.file);
        object.symbol(self.module);
        object.source_span(self.source);
        object.symbols(&self.on);
        object.symbol(self.superclass);
        object.symbols(&self.interfaces);
        object.symbols(&self.mixins);
        object.symbols(&self.explicit_dependencies);
        object.symbols(&self.implicit_dependencies);
        object.hash(self.methods);
        object.hash(self.types);
        object.hash(self.position);
        object.texts(&self.responsibilities);
        object.texts(&self.non_responsibilities);
        object.texts(&self.features);
        object.texts(&self.non_features);
        object.texts(&self.invariants);
        object.topics(&self.usage);
        object.topics(&self.design_points);
        object.finish()
    }
}

impl ObjectCodec for TechnicalPart {
    fn load_into(&mut self, input: &mut dyn InputObject, _store: &dyn Store) -> Result<()> {
        match input.version() {
            1 => self.load_v1(input),
            version => bail!("unsupported TechnicalPart version {version}"),
        }
    }

    fn save(&self, output: &mut dyn OutputObject) -> Result<Hash32> {
        ensure_writing_version(output, ObjectKind::TechnicalPart)?;
        let object_hash = self.compute_object_hash(output.version());
        output.symbol(self.qname);
        output.symbol(self.name);
        output.symbol(self.parent);
        output.source_span(self.source);
        output.symbols(&self.explicit_dependencies);
        output.symbols(&self.implicit_dependencies);
        output.object(self.members);
        output.object(self.methods);
        output.object(self.types);
        Ok(object_hash)
    }
}

impl TechnicalPart {
    fn load_v1(&mut self, input: &mut dyn InputObject) -> Result<()> {
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.source = input.source_span()?;
        self.explicit_dependencies = input.symbols()?;
        self.implicit_dependencies = input.symbols()?;
        self.members = input.object()?;
        self.methods = input.object()?;
        self.types = input.object()?;
        Ok(())
    }

    fn compute_object_hash(&self, version: u8) -> Hash32 {
        let mut object = ObjectHasher::new(ObjectKind::TechnicalPart, version);
        object.symbol(self.qname);
        object.symbol(self.name);
        object.symbol(self.parent);
        object.source_span(self.source);
        object.symbols(&self.explicit_dependencies);
        object.symbols(&self.implicit_dependencies);
        object.hash(self.members);
        object.hash(self.methods);
        object.hash(self.types);
        object.finish()
    }
}

impl ObjectCodec for TechnicalVariable {
    fn load_into(&mut self, input: &mut dyn InputObject, _store: &dyn Store) -> Result<()> {
        match input.version() {
            1 => self.load_v1(input),
            version => bail!("unsupported TechnicalVariable version {version}"),
        }
    }

    fn save(&self, output: &mut dyn OutputObject) -> Result<Hash32> {
        ensure_writing_version(output, ObjectKind::TechnicalVariable)?;
        let object_hash = self.compute_object_hash(output.version());
        output.symbol(self.qname);
        output.symbol(self.name);
        output.symbol(self.parent);
        output.source_span(self.source);
        output.symbol(self.ty);
        output.object(self.position);
        Ok(object_hash)
    }
}

impl TechnicalVariable {
    fn load_v1(&mut self, input: &mut dyn InputObject) -> Result<()> {
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.source = input.source_span()?;
        self.ty = input.symbol()?;
        self.position = input.object()?;
        Ok(())
    }

    fn compute_object_hash(&self, version: u8) -> Hash32 {
        let mut object = ObjectHasher::new(ObjectKind::TechnicalVariable, version);
        object.symbol(self.qname);
        object.symbol(self.name);
        object.symbol(self.parent);
        object.source_span(self.source);
        object.symbol(self.ty);
        object.hash(self.position);
        object.finish()
    }
}

impl ObjectCodec for TechnicalConstant {
    fn load_into(&mut self, input: &mut dyn InputObject, _store: &dyn Store) -> Result<()> {
        match input.version() {
            1 => self.load_v1(input),
            version => bail!("unsupported TechnicalConstant version {version}"),
        }
    }

    fn save(&self, output: &mut dyn OutputObject) -> Result<Hash32> {
        ensure_writing_version(output, ObjectKind::TechnicalConstant)?;
        let object_hash = self.compute_object_hash(output.version());
        output.symbol(self.qname);
        output.symbol(self.name);
        output.symbol(self.parent);
        output.source_span(self.source);
        output.symbol(self.ty);
        output.object(self.position);
        Ok(object_hash)
    }
}

impl TechnicalConstant {
    fn load_v1(&mut self, input: &mut dyn InputObject) -> Result<()> {
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.source = input.source_span()?;
        self.ty = input.symbol()?;
        self.position = input.object()?;
        Ok(())
    }

    fn compute_object_hash(&self, version: u8) -> Hash32 {
        let mut object = ObjectHasher::new(ObjectKind::TechnicalConstant, version);
        object.symbol(self.qname);
        object.symbol(self.name);
        object.symbol(self.parent);
        object.source_span(self.source);
        object.symbol(self.ty);
        object.hash(self.position);
        object.finish()
    }
}

impl ObjectCodec for TechnicalMember {
    fn load_into(&mut self, input: &mut dyn InputObject, _store: &dyn Store) -> Result<()> {
        match input.version() {
            1 => self.load_v1(input),
            version => bail!("unsupported TechnicalMember version {version}"),
        }
    }

    fn save(&self, output: &mut dyn OutputObject) -> Result<Hash32> {
        ensure_writing_version(output, ObjectKind::TechnicalMember)?;
        let object_hash = self.compute_object_hash(output.version());
        output.symbol(self.qname);
        output.symbol(self.name);
        output.symbol(self.parent);
        output.source_span(self.source);
        output.symbol(self.ty);
        output.bool(self.is_static);
        output.bool(self.is_const);
        output.object(self.position);
        Ok(object_hash)
    }
}

impl TechnicalMember {
    fn load_v1(&mut self, input: &mut dyn InputObject) -> Result<()> {
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.source = input.source_span()?;
        self.ty = input.symbol()?;
        self.is_static = input.bool()?;
        self.is_const = input.bool()?;
        self.position = input.object()?;
        Ok(())
    }

    fn compute_object_hash(&self, version: u8) -> Hash32 {
        let mut object = ObjectHasher::new(ObjectKind::TechnicalMember, version);
        object.symbol(self.qname);
        object.symbol(self.name);
        object.symbol(self.parent);
        object.source_span(self.source);
        object.symbol(self.ty);
        object.bool(self.is_static);
        object.bool(self.is_const);
        object.hash(self.position);
        object.finish()
    }
}

impl ObjectCodec for TechnicalProperty {
    fn load_into(&mut self, input: &mut dyn InputObject, _store: &dyn Store) -> Result<()> {
        match input.version() {
            1 => self.load_v1(input),
            version => bail!("unsupported TechnicalProperty version {version}"),
        }
    }

    fn save(&self, output: &mut dyn OutputObject) -> Result<Hash32> {
        ensure_writing_version(output, ObjectKind::TechnicalProperty)?;
        let object_hash = self.compute_object_hash(output.version());
        output.symbol(self.qname);
        output.symbol(self.name);
        output.symbol(self.parent);
        output.symbol(self.ty);
        output.source_span(self.getter);
        output.source_span(self.setter);
        output.object(self.position);
        Ok(object_hash)
    }
}

impl TechnicalProperty {
    fn load_v1(&mut self, input: &mut dyn InputObject) -> Result<()> {
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.ty = input.symbol()?;
        self.getter = input.source_span()?;
        self.setter = input.source_span()?;
        self.position = input.object()?;
        Ok(())
    }

    fn compute_object_hash(&self, version: u8) -> Hash32 {
        let mut object = ObjectHasher::new(ObjectKind::TechnicalProperty, version);
        object.symbol(self.qname);
        object.symbol(self.name);
        object.symbol(self.parent);
        object.symbol(self.ty);
        object.source_span(self.getter);
        object.source_span(self.setter);
        object.hash(self.position);
        object.finish()
    }
}

impl ObjectCodec for TechnicalEnumValue {
    fn load_into(&mut self, input: &mut dyn InputObject, _store: &dyn Store) -> Result<()> {
        match input.version() {
            1 => self.load_v1(input),
            version => bail!("unsupported TechnicalEnumValue version {version}"),
        }
    }

    fn save(&self, output: &mut dyn OutputObject) -> Result<Hash32> {
        ensure_writing_version(output, ObjectKind::TechnicalEnumValue)?;
        let object_hash = self.compute_object_hash(output.version());
        output.symbol(self.qname);
        output.symbol(self.name);
        output.symbol(self.parent);
        output.source_span(self.source);
        output.object(self.position);
        Ok(object_hash)
    }
}

impl TechnicalEnumValue {
    fn load_v1(&mut self, input: &mut dyn InputObject) -> Result<()> {
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.source = input.source_span()?;
        self.position = input.object()?;
        Ok(())
    }

    fn compute_object_hash(&self, version: u8) -> Hash32 {
        let mut object = ObjectHasher::new(ObjectKind::TechnicalEnumValue, version);
        object.symbol(self.qname);
        object.symbol(self.name);
        object.symbol(self.parent);
        object.source_span(self.source);
        object.hash(self.position);
        object.finish()
    }
}

impl ObjectCodec for TechnicalArgument {
    fn load_into(&mut self, input: &mut dyn InputObject, _store: &dyn Store) -> Result<()> {
        match input.version() {
            1 => self.load_v1(input),
            version => bail!("unsupported TechnicalArgument version {version}"),
        }
    }

    fn save(&self, output: &mut dyn OutputObject) -> Result<Hash32> {
        ensure_writing_version(output, ObjectKind::TechnicalArgument)?;
        let object_hash = self.compute_object_hash(output.version());
        output.symbol(self.qname);
        output.symbol(self.name);
        output.symbol(self.parent);
        output.source_span(self.source);
        output.symbol(self.ty);
        output.object(self.position);
        Ok(object_hash)
    }
}

impl TechnicalArgument {
    fn load_v1(&mut self, input: &mut dyn InputObject) -> Result<()> {
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.source = input.source_span()?;
        self.ty = input.symbol()?;
        self.position = input.object()?;
        Ok(())
    }

    fn compute_object_hash(&self, version: u8) -> Hash32 {
        let mut object = ObjectHasher::new(ObjectKind::TechnicalArgument, version);
        object.symbol(self.qname);
        object.symbol(self.name);
        object.symbol(self.parent);
        object.source_span(self.source);
        object.symbol(self.ty);
        object.hash(self.position);
        object.finish()
    }
}

impl ObjectCodec for TechnicalReturnValue {
    fn load_into(&mut self, input: &mut dyn InputObject, _store: &dyn Store) -> Result<()> {
        match input.version() {
            1 => self.load_v1(input),
            version => bail!("unsupported TechnicalReturnValue version {version}"),
        }
    }

    fn save(&self, output: &mut dyn OutputObject) -> Result<Hash32> {
        ensure_writing_version(output, ObjectKind::TechnicalReturnValue)?;
        let object_hash = self.compute_object_hash(output.version());
        output.symbol(self.qname);
        output.symbol(self.name);
        output.symbol(self.parent);
        output.source_span(self.source);
        output.symbol(self.ty);
        output.object(self.position);
        Ok(object_hash)
    }
}

impl TechnicalReturnValue {
    fn load_v1(&mut self, input: &mut dyn InputObject) -> Result<()> {
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.source = input.source_span()?;
        self.ty = input.symbol()?;
        self.position = input.object()?;
        Ok(())
    }

    fn compute_object_hash(&self, version: u8) -> Hash32 {
        let mut object = ObjectHasher::new(ObjectKind::TechnicalReturnValue, version);
        object.symbol(self.qname);
        object.symbol(self.name);
        object.symbol(self.parent);
        object.source_span(self.source);
        object.symbol(self.ty);
        object.hash(self.position);
        object.finish()
    }
}

impl ObjectCodec for InteractionRoot {
    fn load_into(&mut self, input: &mut dyn InputObject, _store: &dyn Store) -> Result<()> {
        if input.version() != 1 {
            bail!("unsupported InteractionRoot version {}", input.version());
        }
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.system = input.object()?;
        self.flow = input.object()?;
        Ok(())
    }
    fn save(&self, output: &mut dyn OutputObject) -> Result<Hash32> {
        ensure_writing_version(output, ObjectKind::InteractionRoot)?;
        let hash = self.compute_object_hash(output.version());
        output.symbol(self.qname);
        output.symbol(self.name);
        output.symbol(self.parent);
        output.object(self.system);
        output.object(self.flow);
        Ok(hash)
    }
}
impl InteractionRoot {
    fn compute_object_hash(&self, version: u8) -> Hash32 {
        let mut object = ObjectHasher::new(ObjectKind::InteractionRoot, version);
        object.symbol(self.qname);
        object.symbol(self.name);
        object.symbol(self.parent);
        object.hash(self.system);
        object.hash(self.flow);
        object.finish()
    }
}

impl ObjectCodec for InteractionSystemRoot {
    fn load_into(&mut self, input: &mut dyn InputObject, _store: &dyn Store) -> Result<()> {
        if input.version() != 1 {
            bail!(
                "unsupported InteractionSystemRoot version {}",
                input.version()
            );
        }
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.systems = input.objects()?;
        Ok(())
    }
    fn save(&self, output: &mut dyn OutputObject) -> Result<Hash32> {
        ensure_writing_version(output, ObjectKind::InteractionSystemRoot)?;
        let hash = self.compute_object_hash(output.version());
        output.symbol(self.qname);
        output.symbol(self.name);
        output.symbol(self.parent);
        output.objects(&self.systems);
        Ok(hash)
    }
}
impl InteractionSystemRoot {
    fn compute_object_hash(&self, version: u8) -> Hash32 {
        let mut object = ObjectHasher::new(ObjectKind::InteractionSystemRoot, version);
        object.symbol(self.qname);
        object.symbol(self.name);
        object.symbol(self.parent);
        object.objects(&self.systems);
        object.finish()
    }
}

impl ObjectCodec for InteractionFlowRoot {
    fn load_into(&mut self, input: &mut dyn InputObject, _store: &dyn Store) -> Result<()> {
        if input.version() != 1 {
            bail!(
                "unsupported InteractionFlowRoot version {}",
                input.version()
            );
        }
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.directories = input.objects()?;
        self.flows = input.objects()?;
        Ok(())
    }
    fn save(&self, output: &mut dyn OutputObject) -> Result<Hash32> {
        ensure_writing_version(output, ObjectKind::InteractionFlowRoot)?;
        let hash = self.compute_object_hash(output.version());
        output.symbol(self.qname);
        output.symbol(self.name);
        output.symbol(self.parent);
        output.objects(&self.directories);
        output.objects(&self.flows);
        Ok(hash)
    }
}
impl InteractionFlowRoot {
    fn compute_object_hash(&self, version: u8) -> Hash32 {
        let mut object = ObjectHasher::new(ObjectKind::InteractionFlowRoot, version);
        object.symbol(self.qname);
        object.symbol(self.name);
        object.symbol(self.parent);
        object.objects(&self.directories);
        object.objects(&self.flows);
        object.finish()
    }
}

impl ObjectCodec for InteractionFlowDirectory {
    fn load_into(&mut self, input: &mut dyn InputObject, _store: &dyn Store) -> Result<()> {
        if input.version() != 1 {
            bail!(
                "unsupported InteractionFlowDirectory version {}",
                input.version()
            );
        }
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.directories = input.objects()?;
        self.flows = input.objects()?;
        Ok(())
    }
    fn save(&self, output: &mut dyn OutputObject) -> Result<Hash32> {
        ensure_writing_version(output, ObjectKind::InteractionFlowDirectory)?;
        let hash = self.compute_object_hash(output.version());
        output.symbol(self.qname);
        output.symbol(self.name);
        output.symbol(self.parent);
        output.objects(&self.directories);
        output.objects(&self.flows);
        Ok(hash)
    }
}
impl InteractionFlowDirectory {
    fn compute_object_hash(&self, version: u8) -> Hash32 {
        let mut object = ObjectHasher::new(ObjectKind::InteractionFlowDirectory, version);
        object.symbol(self.qname);
        object.symbol(self.name);
        object.symbol(self.parent);
        object.objects(&self.directories);
        object.objects(&self.flows);
        object.finish()
    }
}

impl ObjectCodec for InteractionSystem {
    fn load_into(&mut self, input: &mut dyn InputObject, _store: &dyn Store) -> Result<()> {
        if input.version() != 1 {
            bail!("unsupported InteractionSystem version {}", input.version());
        }
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.requirement_system = input.symbol()?;
        self.medium = input.u8()?;
        self.top_level = input.objects()?;
        self.entry = input.symbol()?;
        Ok(())
    }
    fn save(&self, output: &mut dyn OutputObject) -> Result<Hash32> {
        ensure_writing_version(output, ObjectKind::InteractionSystem)?;
        let hash = self.compute_object_hash(output.version());
        output.symbol(self.qname);
        output.symbol(self.name);
        output.symbol(self.parent);
        output.symbol(self.requirement_system);
        output.u8(self.medium);
        output.objects(&self.top_level);
        output.symbol(self.entry);
        Ok(hash)
    }
}
impl InteractionSystem {
    fn compute_object_hash(&self, version: u8) -> Hash32 {
        let mut object = ObjectHasher::new(ObjectKind::InteractionSystem, version);
        object.symbol(self.qname);
        object.symbol(self.name);
        object.symbol(self.parent);
        object.symbol(self.requirement_system);
        object.u8(self.medium);
        object.objects(&self.top_level);
        object.symbol(self.entry);
        object.finish()
    }
}

fn write_texts(output: &mut dyn OutputObject, values: &[String]) {
    output.u32(crate::codec::record_count(values.len()));
    for value in values {
        output.text(value);
    }
}

fn read_texts(input: &mut dyn InputObject) -> Result<Vec<String>> {
    // Every text carries at least its four-byte length prefix, so a count the
    // record cannot hold is rejected before it becomes a capacity.
    let len = input.bounded_count(4)?;
    // Four bytes on the wire per element, 24 bytes in memory: see `read_topics`.
    let mut values = Vec::new();
    for _ in 0..len {
        values.push(input.text()?);
    }
    Ok(values)
}

impl ObjectCodec for InteractionElement {
    fn load_into(&mut self, input: &mut dyn InputObject, store: &dyn Store) -> Result<()> {
        match input.version() {
            1..=3 => {}
            version => bail!("unsupported InteractionElement version {version}"),
        }
        let version = input.version();
        self.common.qname = input.symbol()?;
        self.common.name = input.symbol()?;
        self.common.parent = input.symbol()?;
        self.common.display_name = input.text()?;
        self.common.position = input.text()?;
        self.common.notes = read_texts(input)?;
        self.common.children = input.objects()?;
        if version == 3 {
            self.common.ui_mockups = read_topics(input)?;
        } else if version == 2 {
            self.common.ui_mockups = legacy_topics(store, input.object()?)?;
        }
        let kind = InteractionElementKind::from_tag(input.u8()?)
            .ok_or_else(|| anyhow::anyhow!("invalid InteractionElement kind tag"))?;
        self.data = InteractionElementData::from_json(kind, &input.text()?)?;
        Ok(())
    }
    fn save(&self, output: &mut dyn OutputObject) -> Result<Hash32> {
        ensure_writing_version(output, ObjectKind::InteractionElement)?;
        let hash = self.compute_object_hash(output.version());
        output.symbol(self.common.qname);
        output.symbol(self.common.name);
        output.symbol(self.common.parent);
        output.text(&self.common.display_name);
        output.text(&self.common.position);
        write_texts(output, &self.common.notes);
        output.objects(&self.common.children);
        write_topics(output, &self.common.ui_mockups);
        output.u8(self.data.kind().tag());
        output.text(&self.data.to_json());
        Ok(hash)
    }
}
impl InteractionElement {
    fn compute_object_hash(&self, version: u8) -> Hash32 {
        let mut object = ObjectHasher::new(ObjectKind::InteractionElement, version);
        object.symbol(self.common.qname);
        object.symbol(self.common.name);
        object.symbol(self.common.parent);
        object.text(&self.common.display_name);
        object.text(&self.common.position);
        object.texts(&self.common.notes);
        object.objects(&self.common.children);
        if version >= 3 {
            object.topics(&self.common.ui_mockups);
        }
        object.u8(self.data.kind().tag());
        object.text(&self.data.to_json());
        object.finish()
    }
}

impl ObjectCodec for InteractionFlow {
    fn load_into(&mut self, input: &mut dyn InputObject, _store: &dyn Store) -> Result<()> {
        if input.version() != 1 {
            bail!("unsupported InteractionFlow version {}", input.version());
        }
        self.qname = input.symbol()?;
        self.name = input.symbol()?;
        self.parent = input.symbol()?;
        self.function = input.symbol()?;
        self.elements = input.objects()?;
        self.description = input.text()?;
        Ok(())
    }
    fn save(&self, output: &mut dyn OutputObject) -> Result<Hash32> {
        ensure_writing_version(output, ObjectKind::InteractionFlow)?;
        let hash = self.compute_object_hash(output.version());
        output.symbol(self.qname);
        output.symbol(self.name);
        output.symbol(self.parent);
        output.symbol(self.function);
        output.objects(&self.elements);
        output.text(&self.description);
        Ok(hash)
    }
}
impl InteractionFlow {
    fn compute_object_hash(&self, version: u8) -> Hash32 {
        let mut object = ObjectHasher::new(ObjectKind::InteractionFlow, version);
        object.symbol(self.qname);
        object.symbol(self.name);
        object.symbol(self.parent);
        object.symbol(self.function);
        object.objects(&self.elements);
        object.text(&self.description);
        object.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hash::GitCommit;
    use crate::repo::Repository;
    use crate::source::{SourcePath, SourceSpan};
    use tempfile::TempDir;

    fn sym(text: &str) -> SymbolHash {
        SymbolHash::of(text)
    }

    fn zero_refs<const N: usize>() -> [ObjectHash; N] {
        [ObjectHash::ZERO; N]
    }

    /// An output that declares the version and kind a test gives it and publishes nothing: what
    /// these cases exercise is the check inside a codec, not what a store would keep.
    struct MisdeclaredOutput {
        version: u8,
        kind: ObjectKind,
    }

    impl OutputObject for MisdeclaredOutput {
        fn version(&self) -> u8 {
            self.version
        }

        fn kind(&self) -> ObjectKind {
            self.kind
        }

        fn u8(&mut self, _value: u8) {}
        fn u16(&mut self, _value: u16) {}
        fn u32(&mut self, _value: u32) {}
        fn u64(&mut self, _value: u64) {}
        fn u128(&mut self, _value: u128) {}
        fn i8(&mut self, _value: i8) {}
        fn i16(&mut self, _value: i16) {}
        fn i32(&mut self, _value: i32) {}
        fn i64(&mut self, _value: i64) {}
        fn i128(&mut self, _value: i128) {}
        fn f32(&mut self, _value: f32) {}
        fn f64(&mut self, _value: f64) {}
        fn hash(&mut self, _value: Hash32) {}
        fn object(&mut self, _value: ObjectHash) {}
        fn symbol(&mut self, _value: SymbolHash) {}
        fn text(&mut self, _value: &str) {}
        fn objects(&mut self, _values: &[ObjectHash]) {}
        fn symbols(&mut self, _values: &[SymbolHash]) {}

        fn commit(self: Box<Self>) -> Result<ObjectHash> {
            Ok(ObjectHash::ZERO)
        }
    }

    /// A codec implements one layout: the version `object_version(kind)` names. An output that
    /// declares another version has to be refused by the codec itself. Written anyway, the
    /// record is stored under the content hash of bytes no reader can decode (`version + 1`
    /// used to be written with the current layout, and the failure only appeared later, at the
    /// read of an otherwise intact record).
    #[test]
    fn a_codec_refuses_to_write_a_version_it_does_not_implement() {
        let objects = vec![
            Object::TechnicalRoot(TechnicalRoot::default()),
            Object::RequirementRoot(RequirementRoot::default()),
            Object::ConceptDirectory(ConceptDirectory::default()),
            Object::ObjectList(ObjectList::default()),
            Object::DocumentText(DocumentText::default()),
            Object::DocumentList(DocumentList::default()),
            Object::DocumentParagraphList(DocumentParagraphList::default()),
            Object::DocumentTopic(DocumentTopic::default()),
            Object::DocumentCode(DocumentCode::default()),
            Object::DocumentMermaid(DocumentMermaid::default()),
            Object::DocumentHtml(DocumentHtml::default()),
            Object::DocumentImage(DocumentImage::default()),
            Object::ProjectRoot(ProjectRoot::default()),
            Object::ProjectDocument(ProjectDocument::default()),
            Object::InteractionRoot(InteractionRoot::default()),
            Object::InteractionSystemRoot(InteractionSystemRoot::default()),
            Object::InteractionFlowRoot(InteractionFlowRoot::default()),
            Object::InteractionSystem(InteractionSystem::default()),
            Object::InteractionElement(InteractionElement::default()),
            Object::InteractionFlow(InteractionFlow::default()),
            Object::InteractionFlowDirectory(InteractionFlowDirectory::default()),
        ];
        for object in objects {
            let kind = object.kind();
            let expected = object_version(kind);
            let mut output = MisdeclaredOutput {
                version: expected,
                kind,
            };
            object
                .write(&mut output)
                .unwrap_or_else(|error| panic!("{} refused v{expected}: {error:#}", kind.name()));
            let mut output = MisdeclaredOutput {
                version: expected + 1,
                kind,
            };
            let error = object.write(&mut output).expect_err(&format!(
                "{} wrote v{} although its layout is v{expected}",
                kind.name(),
                expected + 1
            ));
            assert!(
                format!("{error:#}").contains("read-only"),
                "{}: unexpected error {error:#}",
                kind.name()
            );
        }
    }

    /// The name a record is stored under is the name of the bytes that were written: `save`
    /// asks the store for it instead of naming the record itself, so a field list that drifted
    /// from a second name computation can no longer publish a record under a name its content
    /// does not hash to.
    #[test]
    fn a_saved_record_is_stored_under_the_name_of_its_own_bytes() {
        use crate::listing::relative_record;
        use crate::store::object_record_name;

        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let objects = vec![
            Object::TechnicalRoot(TechnicalRoot::default()),
            Object::ObjectList(ObjectList::default()),
            Object::DocumentText(DocumentText {
                qname: sym("technical/app/position"),
                name: sym("position"),
                parent: sym("technical/app"),
                content: "the text the record holds".to_owned(),
            }),
            Object::InteractionSystem(InteractionSystem {
                qname: sym("interaction/system/app"),
                name: sym("app"),
                parent: sym("interaction/system"),
                requirement_system: sym("requirement/system/app"),
                medium: 1,
                top_level: Vec::new(),
                entry: SymbolHash::ZERO,
            }),
        ];
        for object in objects {
            let hash = object.save(&repo).unwrap();
            let record = repo
                .record_bytes(&relative_record("objects", hash.0))
                .unwrap()
                .expect("the saved record is stored");
            assert_eq!(
                object_record_name(&record).unwrap(),
                hash,
                "{} was stored under a name its bytes do not hash to",
                object.kind().name()
            );
            assert_eq!(
                Object::load(&repo, hash).unwrap(),
                object,
                "{} did not load back from the record it wrote",
                object.kind().name()
            );
        }
    }

    #[test]
    fn every_object_kind_round_trips() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let [
            a,
            b,
            c,
            d,
            e,
            f,
            g,
            h,
            i,
            j,
            k,
            l,
            m,
            n,
            o,
            p,
            q,
            r,
            s,
            t,
            u,
            v,
            w,
            x,
            y,
            z,
            aa,
            ab,
        ] = zero_refs::<28>();
        let _ = (
            g, i, j, k, l, m, n, o, p, q, r, s, t, u, v, w, x, y, z, aa, ab,
        );

        let objects = vec![
            Object::TechnicalRoot(TechnicalRoot {
                qname: sym("technical"),
                name: sym("technical"),
                parent: sym("root"),
                file: a,
                directory: b,
                namespace: b,
                system: c,
            }),
            Object::RequirementRoot(RequirementRoot {
                qname: sym("requirement"),
                name: sym("requirement"),
                parent: sym("root"),
                user: a,
                story: b,
                system: c,
            }),
            Object::ConceptDirectory(ConceptDirectory {
                qname: sym("concept"),
                name: sym("concept"),
                parent: sym("root"),
                directories: a,
                concepts: b,
            }),
            Object::TechnicalSystem(TechnicalSystem {
                qname: sym("technical/app"),
                name: sym("app"),
                parent: sym("technical"),
                members: a,
                modules: b,
                layers: c,
                constants: d,
                variables: e,
                position: d,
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
            }),
            Object::TechnicalModule(TechnicalModule {
                qname: sym("technical/app/module"),
                name: sym("module"),
                parent: sym("technical/app"),
                members: a,
                dependencies: Vec::new(),
                constants: d,
                variables: e,
                position: d,
                responsibilities: Vec::new(),
                non_responsibilities: Vec::new(),
                features: Vec::new(),
                non_features: Vec::new(),
                invariants: Vec::new(),
                constraints: Vec::new(),
                design_principles: Vec::new(),
                usage: TopicList::default(),
                design_points: TopicList::default(),
            }),
            Object::Root(Root {
                qname: sym("root"),
                name: sym("root"),
                source_commit: GitCommit::ZERO,
                technical: a,
                requirement: ObjectHash::ZERO,
                concept: c,
                interaction: ObjectHash::ZERO,
            }),
            Object::ObjectList(ObjectList {
                qname: sym("list"),
                name: sym("list"),
                parent: sym("owner"),
                items: Vec::new(),
            }),
            Object::DocumentText(DocumentText {
                qname: sym("text"),
                name: sym("text"),
                parent: sym("parent"),
                content: "text".into(),
            }),
            Object::DocumentList(DocumentList {
                qname: sym("doc-list"),
                name: sym("doc-list"),
                parent: sym("parent"),
                items: Vec::new(),
            }),
            Object::DocumentParagraphList(DocumentParagraphList {
                qname: sym("paragraphs"),
                name: sym("paragraphs"),
                parent: sym("parent"),
                items: Vec::new(),
            }),
            Object::DocumentTopic(DocumentTopic {
                qname: sym("topic"),
                name: sym("topic"),
                parent: sym("parent"),
                title: "title".into(),
                body: a,
            }),
            Object::DocumentCode(DocumentCode {
                qname: sym("code"),
                name: sym("code"),
                parent: sym("parent"),
                language: "rust".into(),
                source: "fn main() {}".into(),
            }),
            Object::DocumentMermaid(DocumentMermaid {
                qname: sym("mermaid"),
                name: sym("mermaid"),
                parent: sym("parent"),
                source: "flowchart TD".into(),
            }),
            Object::DocumentHtml(DocumentHtml {
                qname: sym("html"),
                name: sym("html"),
                parent: sym("parent"),
                source: "<div></div>".into(),
            }),
            Object::Concept(Concept {
                qname: sym("concept/domain/agent"),
                name: sym("agent"),
                parent: sym("concept/domain"),
                display_name: "智能体".to_owned(),
                explanation: ParagraphList::default(),
            }),
            Object::RequirementUser(RequirementUser {
                qname: sym("requirement/user/u"),
                name: sym("u"),
                parent: sym("requirement"),
                display_name: "Alice".to_owned(),
                age: "30".to_owned(),
                occupation: "engineer".to_owned(),
                situations: Vec::new(),
                hobbies: Vec::new(),
                needs: Vec::new(),
                priority: 3,
                stories: Vec::new(),
            }),
            Object::RequirementStory(RequirementStory {
                qname: sym("requirement/story/s"),
                name: sym("s"),
                parent: sym("requirement"),
                display_name: "Story".to_owned(),
                preconditions: Vec::new(),
                frequency: 2,
                narrative: c,
                requirement: Vec::new(),
                supporters: Vec::new(),
                functions: Vec::new(),
                protagonist: sym("requirement/user/u"),
            }),
            Object::RequirementSystem(RequirementSystem {
                qname: sym("requirement/system/sys"),
                name: sym("sys"),
                parent: sym("requirement/system"),
                display_name: "仓库系统".to_owned(),
                position: b,
                modules: a,
                app_form: b,
                users: vec![sym("requirement/user/u")],
            }),
            Object::RequirementModule(RequirementModule {
                qname: sym("requirement/system/sys/module"),
                name: sym("module"),
                parent: sym("requirement/system/sys"),
                display_name: "订单管理".to_owned(),
                position: b,
                functions: a,
            }),
            Object::RequirementFunction(RequirementFunction {
                qname: sym("requirement/system/sys/module/function"),
                name: sym("function"),
                parent: sym("requirement/system/sys/module"),
                display_name: "创建订单".to_owned(),
                function_type: 1,
                position: h,
                preconditions: Vec::new(),
                inputs: Vec::new(),
                outputs: Vec::new(),
                effects: Vec::new(),
            }),
            Object::TechnicalDirectory(TechnicalDirectory {
                qname: sym("technical/directory"),
                name: sym("directory"),
                parent: sym("technical"),
                source: SourcePath {
                    path: sym("src/directory"),
                },
                children: a,
                position: b,
            }),
            Object::TechnicalFile(TechnicalFile {
                qname: sym("technical/file"),
                name: sym("file"),
                parent: sym("technical/directory"),
                source: SourcePath {
                    path: sym("src/file"),
                },
                entities: a,
                position: b,
            }),
            Object::TechnicalLayer(TechnicalLayer {
                qname: sym("technical/layer"),
                name: sym("layer"),
                parent: sym("technical"),
                members: a,
                dependencies: Vec::new(),
                position: b,
            }),
            Object::TechnicalNamespace(TechnicalNamespace {
                qname: sym("technical/namespace"),
                name: sym("namespace"),
                parent: sym("technical"),
                children: a,
                entities: c,
                constants: d,
                variables: e,
                position: b,
            }),
            Object::TechnicalClass(TechnicalClass {
                qname: sym("technical/class"),
                name: sym("class"),
                parent: sym("technical"),
                namespace: sym("technical/namespace"),
                file: sym("technical/file"),
                module: sym("technical/module"),
                source: SourceSpan {
                    path: sym("src/class"),
                    start: 0,
                    end: 0,
                },
                superclass: sym("base"),
                interfaces: Vec::new(),
                mixins: Vec::new(),
                explicit_dependencies: Vec::new(),
                implicit_dependencies: Vec::new(),
                method: a,
                types: b,
                parts: c,
                constants: d,
                members: e,
                properties: f,
                position: d,
                responsibilities: Vec::new(),
                non_responsibilities: Vec::new(),
                features: Vec::new(),
                non_features: Vec::new(),
                invariants: Vec::new(),
                constraints: Vec::new(),
                design_principles: Vec::new(),
                usage: TopicList::default(),
                design_points: TopicList::default(),
            }),
            Object::TechnicalStruct(TechnicalStruct {
                qname: sym("technical/struct"),
                name: sym("struct"),
                parent: sym("technical"),
                namespace: sym("technical/namespace"),
                file: sym("technical/file"),
                module: sym("technical/module"),
                source: SourceSpan {
                    path: sym("src/struct"),
                    start: 0,
                    end: 0,
                },
                dependencies: Vec::new(),
                method: a,
                types: b,
                constants: d,
                members: e,
                position: d,
                invariants: Vec::new(),
            }),
            Object::TechnicalEnum(TechnicalEnum {
                qname: sym("technical/enum"),
                name: sym("enum"),
                parent: sym("technical"),
                namespace: sym("technical/namespace"),
                file: sym("technical/file"),
                module: sym("technical/module"),
                source: SourceSpan {
                    path: sym("src/enum"),
                    start: 0,
                    end: 0,
                },
                dependencies: Vec::new(),
                values: a,
                position: c,
            }),
            Object::TechnicalEnumValue(TechnicalEnumValue {
                qname: sym("technical/enum/RED"),
                name: sym("RED"),
                parent: sym("technical/enum"),
                source: SourceSpan {
                    path: sym("src/enum"),
                    start: 3,
                    end: 6,
                },
                position: b,
            }),
            Object::TechnicalArgument(TechnicalArgument {
                qname: sym("technical/method/arg"),
                name: sym("arg"),
                parent: sym("technical/method"),
                source: SourceSpan {
                    path: sym("src/method"),
                    start: 5,
                    end: 10,
                },
                ty: sym("int"),
                position: a,
            }),
            Object::TechnicalReturnValue(TechnicalReturnValue {
                qname: sym("technical/method/return"),
                name: sym("return"),
                parent: sym("technical/method"),
                source: SourceSpan {
                    path: sym("src/method"),
                    start: 11,
                    end: 14,
                },
                ty: sym("int"),
                position: a,
            }),
            Object::TechnicalInterface(TechnicalInterface {
                qname: sym("technical/interface"),
                name: sym("interface"),
                parent: sym("technical"),
                namespace: sym("technical/namespace"),
                file: sym("technical/file"),
                module: sym("technical/module"),
                source: SourceSpan {
                    path: sym("src/interface"),
                    start: 0,
                    end: 0,
                },
                extends: sym("base"),
                dependencies: Vec::new(),
                methods: a,
                position: d,
                responsibilities: Vec::new(),
                non_responsibilities: Vec::new(),
                features: Vec::new(),
                non_features: Vec::new(),
                invariants: Vec::new(),
                usage: TopicList::default(),
                design_points: TopicList::default(),
            }),
            Object::TechnicalMethod(TechnicalMethod {
                qname: sym("technical/method"),
                name: sym("method"),
                parent: sym("technical/class"),
                source: SourceSpan {
                    path: sym("src/method"),
                    start: 0,
                    end: 0,
                },
                is_static: false,
                is_async: true,
                is_abstract: true,
                is_const: false,
                overrides: sym("base.method"),
                explicit_dependencies: Vec::new(),
                implicit_dependencies: Vec::new(),
                position: a,
                arguments: c,
                return_value: d,
                usage: TopicList::default(),
                design_points: TopicList::default(),
            }),
            Object::TechnicalFunction(TechnicalFunction {
                qname: sym("technical/function"),
                name: sym("function"),
                parent: sym("technical/namespace"),
                namespace: sym("technical/namespace"),
                file: sym("technical/file"),
                module: sym("technical/module"),
                source: SourceSpan {
                    path: sym("src/function"),
                    start: 0,
                    end: 0,
                },
                is_async: true,
                explicit_dependencies: Vec::new(),
                implicit_dependencies: Vec::new(),
                position: a,
                arguments: c,
                return_value: d,
                usage: TopicList::default(),
                design_points: TopicList::default(),
            }),
            Object::TechnicalMixin(TechnicalMixin {
                qname: sym("technical/mixin"),
                name: sym("mixin"),
                parent: sym("technical"),
                namespace: sym("technical/namespace"),
                file: sym("technical/file"),
                module: sym("technical/module"),
                source: SourceSpan {
                    path: sym("src/mixin"),
                    start: 0,
                    end: 0,
                },
                on: Vec::new(),
                superclass: sym("base"),
                interfaces: Vec::new(),
                mixins: Vec::new(),
                explicit_dependencies: Vec::new(),
                implicit_dependencies: Vec::new(),
                methods: a,
                types: b,
                position: d,
                responsibilities: Vec::new(),
                non_responsibilities: Vec::new(),
                features: Vec::new(),
                non_features: Vec::new(),
                invariants: Vec::new(),
                usage: TopicList::default(),
                design_points: TopicList::default(),
            }),
            Object::TechnicalPart(TechnicalPart {
                qname: sym("technical/part"),
                name: sym("part"),
                parent: sym("technical"),
                source: SourceSpan {
                    path: sym("src/part"),
                    start: 0,
                    end: 0,
                },
                explicit_dependencies: Vec::new(),
                implicit_dependencies: Vec::new(),
                members: a,
                methods: b,
                types: c,
            }),
            Object::TechnicalVariable(TechnicalVariable {
                qname: sym("technical/variable"),
                name: sym("variable"),
                parent: sym("technical"),
                source: SourceSpan {
                    path: sym("src/variable"),
                    start: 0,
                    end: 0,
                },
                ty: sym("int"),
                position: a,
            }),
            Object::TechnicalConstant(TechnicalConstant {
                qname: sym("technical/constant"),
                name: sym("constant"),
                parent: sym("technical"),
                source: SourceSpan {
                    path: sym("src/constant"),
                    start: 0,
                    end: 0,
                },
                ty: sym("int"),
                position: a,
            }),
            Object::TechnicalMember(TechnicalMember {
                qname: sym("technical/member"),
                name: sym("member"),
                parent: sym("technical/class"),
                source: SourceSpan {
                    path: sym("src/member"),
                    start: 0,
                    end: 0,
                },
                ty: sym("int"),
                is_static: true,
                is_const: true,
                position: a,
            }),
            Object::TechnicalProperty(TechnicalProperty {
                qname: sym("technical/property"),
                name: sym("property"),
                parent: sym("technical/class"),
                ty: sym("int"),
                getter: SourceSpan {
                    path: sym("src/property"),
                    start: 0,
                    end: 4,
                },
                setter: SourceSpan {
                    path: sym("src/property"),
                    start: 5,
                    end: 9,
                },
                position: a,
            }),
        ];

        for object in objects {
            let hash = object.save(&repo).unwrap();
            let loaded = Object::load(&repo, hash).unwrap();
            assert_eq!(
                loaded,
                object,
                "{} did not round trip",
                object.kind().name()
            );
        }
    }

    #[test]
    fn legacy_child_documents_are_normalized_to_inline_lists() {
        use crate::object::repo::Repository;

        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let parent = SymbolHash::of("concept/domain/agent");
        let text = Object::new_document_text(
            &repo,
            "concept/domain/agent",
            None,
            "能够感知环境并采取行动的系统。".to_owned(),
        )
        .unwrap();
        let text_hash = text.save(&repo).unwrap();
        let list_qname = repo.intern("concept/domain/agent/explanation").unwrap();
        let list = Object::new_document_paragraph_list(
            list_qname,
            SymbolHash::of("explanation"),
            parent,
            vec![text_hash],
        );
        let list_hash = list.save(&repo).unwrap();

        let qname = parent;
        let name = SymbolHash::of("agent");
        let display_name = "智能体";
        let mut output = repo.create_object(1, ObjectKind::Concept).unwrap();
        output.symbol(qname);
        output.symbol(name);
        output.symbol(SymbolHash::of("concept/domain"));
        output.text(display_name);
        output.object(list_hash);
        let hash = output.commit().unwrap();

        let loaded = Object::load(&repo, hash).unwrap();
        let Object::Concept(concept) = loaded else {
            panic!("not a concept");
        };
        assert_eq!(
            concept.explanation().items(),
            ["能够感知环境并采取行动的系统。"]
        );
    }

    #[test]
    fn legacy_technical_system_documents_are_normalized() {
        use crate::object::repo::Repository;

        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let qname = SymbolHash::of("technical/app");

        let text =
            Object::new_document_text(&repo, "technical/app", None, "承担交付职责。".to_owned())
                .unwrap();
        let text_hash = text.save(&repo).unwrap();
        let responsibilities = Object::DocumentList(DocumentList {
            qname: repo.intern("technical/app/responsibilities").unwrap(),
            name: SymbolHash::of("responsibilities"),
            parent: qname,
            items: vec![text_hash],
        });
        let responsibilities_hash = responsibilities.save(&repo).unwrap();

        let paragraph = Object::new_document_text(
            &repo,
            "technical/app/usage/topic",
            None,
            "用法段落。".to_owned(),
        )
        .unwrap();
        let paragraph_hash = paragraph.save(&repo).unwrap();
        let topic_qname = repo.intern("technical/app/usage/topic").unwrap();
        let body = Object::DocumentParagraphList(DocumentParagraphList {
            qname: repo.intern("technical/app/usage/topic/body").unwrap(),
            name: SymbolHash::of("body"),
            parent: topic_qname,
            items: vec![paragraph_hash],
        });
        let body_hash = body.save(&repo).unwrap();
        let topic = Object::DocumentTopic(DocumentTopic {
            qname: topic_qname,
            name: SymbolHash::of("topic"),
            parent: repo.intern("technical/app/usage").unwrap(),
            title: "用法".to_owned(),
            body: body_hash,
        });
        let topic_hash = topic.save(&repo).unwrap();
        let usage = Object::DocumentParagraphList(DocumentParagraphList {
            qname: repo.intern("technical/app/usage").unwrap(),
            name: SymbolHash::of("usage"),
            parent: qname,
            items: vec![topic_hash],
        });
        let usage_hash = usage.save(&repo).unwrap();

        let mut output = repo.create_object(1, ObjectKind::TechnicalSystem).unwrap();
        let zero = ObjectHash::ZERO;
        for value in [qname, SymbolHash::of("app"), SymbolHash::of("technical")] {
            output.symbol(value);
        }
        for value in [zero; 6] {
            output.object(value);
        }
        output.object(responsibilities_hash);
        for value in [zero; 7] {
            output.object(value);
        }
        output.object(usage_hash);
        output.object(zero);
        let hash = output.commit().unwrap();

        let loaded = Object::load(&repo, hash).unwrap();
        let Object::TechnicalSystem(system) = loaded else {
            panic!("not a technical system");
        };
        assert_eq!(system.responsibilities(), ["承担交付职责。"]);
        assert_eq!(system.usage().items().len(), 1);
        assert_eq!(system.usage().items()[0].title(), "用法");
        assert_eq!(system.usage().items()[0].body().items(), ["用法段落。"]);
    }

    /// The name a story is stored under is the name of the bytes it wrote. A story
    /// whose supporters named its protagonist used to be written with the protagonist
    /// filtered out while its name was computed over the unfiltered list, so the record
    /// did not hash to the name it was stored under: [`Repository::serves_record`]
    /// refused it, and the "protagonist in supporters" rules in `arche check`
    /// ([`crate::requirement_check`] and [`Repository::check`]) could never fire on real
    /// data. The record and the object answer the same fields, so both hold again.
    #[test]
    fn a_story_whose_supporters_name_its_protagonist_is_stored_under_its_own_name() {
        use crate::listing::relative_record;
        use crate::pack::PackKind;
        use crate::store::object_record_name;

        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let (alice, _) = repo.create_requirement_user("alice", "Alice").unwrap();
        let alice = repo.resolve(alice).unwrap();
        let (story, _) = repo.create_requirement_story("journey").unwrap();
        let story = repo.resolve(story).unwrap();

        repo.set_refs(&story, "supporters", std::slice::from_ref(&alice))
            .unwrap();
        // The same user as the protagonist: a data error, not a write error - the help
        // says `arche check` reports it, so the write has to keep it.
        repo.set_refs(&story, "protagonist", std::slice::from_ref(&alice))
            .unwrap();

        let hash = repo.find_by_qname(&story).unwrap();
        let record = repo
            .record_bytes(&relative_record("objects", hash.0))
            .unwrap()
            .expect("the story record is stored");
        assert_eq!(
            object_record_name(&record).unwrap(),
            hash,
            "the record is not stored under the name of its own bytes"
        );
        assert!(
            repo.serves_record(PackKind::Object, hash.0).unwrap(),
            "the repository does not serve the record it just wrote"
        );

        let object = repo.read(hash).unwrap();
        assert_eq!(
            object.compute_object_hash(),
            hash.0,
            "the object's own hash is not the name its record is stored under"
        );
        let Object::RequirementStory(read) = object else {
            panic!("not a requirement story");
        };
        assert!(
            read.supporters().contains(&read.protagonist().get()),
            "the read dropped the supporter entry the record holds: {:?}",
            read.supporters()
        );

        let errors = repo.check().unwrap();
        assert!(
            errors
                .iter()
                .any(|error| error.contains("protagonist must not be in supporters")),
            "arche check does not report the record it just read: {errors:?}"
        );
        let errors = crate::requirement_check::check(&repo).unwrap();
        assert!(
            errors
                .iter()
                .any(|error| error.contains("protagonist-in-supporters")),
            "the requirement check does not report the record: {errors:?}"
        );
    }
}
