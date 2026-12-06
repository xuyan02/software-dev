//! Constructors for the domain objects, one per object kind.
//!
//! Each function fills the fields of one record in the order `io.rs` writes and reads them,
//! so it can be read next to the `save` and `load_v*` of that module. Identity is the three
//! qname symbols (`qname`, `name`, `parent`) for most kinds; the document and part kinds
//! take a store and a parent qname instead and intern their own identity
//! ([`crate::object::construct`] has both shapes).
//!
//! Constructing an object does not store it: the caller saves it and gets its object hash
//! back ([`crate::object::Object::save`]).

// The parameter lists are long on purpose: the arguments are the record's fields in record
// order, so a constructor reads against the `save`/`load_v*` it belongs with. Grouping them
// into a builder would hide that correspondence and add a type the record does not have.
#![allow(clippy::too_many_arguments)]

use anyhow::Result;

use crate::hash::{GitCommit, ObjectHash, SymbolHash};
use crate::object::*;
use crate::source::{SourcePath, SourceSpan};
use crate::store::Store;

fn random_name_text() -> Result<String> {
    let mut bytes = [0u8; 4];
    getrandom::getrandom(&mut bytes)
        .map_err(|error| anyhow::anyhow!("generate random object name: {error}"))?;
    Ok(bytes
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>())
}

pub(crate) fn new_identity(
    store: &dyn Store,
    parent_qname: &str,
    name: Option<&str>,
) -> Result<(SymbolHash, SymbolHash, SymbolHash)> {
    let parent = store.intern_symbol(parent_qname)?;
    let name_text = match name {
        Some(name) => name.to_owned(),
        None => random_name_text()?,
    };
    let name = store.intern_symbol(&name_text)?;
    let qname = store.intern_symbol(&format!("{parent_qname}/{name_text}"))?;
    Ok((qname, name, parent))
}

impl Object {
    /// A new object of `kind` with every field empty.
    ///
    /// This is what a reader starts from ([`Object::load`]) before it fills the fields from a
    /// record; a caller that builds an object uses one of the constructors below instead.
    pub fn alloc(kind: ObjectKind) -> Self {
        match kind {
            ObjectKind::TechnicalRoot => Self::TechnicalRoot(TechnicalRoot::default()),
            ObjectKind::RequirementRoot => Self::RequirementRoot(RequirementRoot::default()),
            ObjectKind::ConceptDirectory => Self::ConceptDirectory(ConceptDirectory::default()),
            ObjectKind::TechnicalSystem => Self::TechnicalSystem(TechnicalSystem::default()),
            ObjectKind::TechnicalModule => Self::TechnicalModule(TechnicalModule::default()),
            ObjectKind::Root => Self::Root(Root::default()),
            ObjectKind::ObjectList => Self::ObjectList(ObjectList::default()),
            ObjectKind::DocumentText => Self::DocumentText(DocumentText::default()),
            ObjectKind::DocumentList => Self::DocumentList(DocumentList::default()),
            ObjectKind::DocumentParagraphList => {
                Self::DocumentParagraphList(DocumentParagraphList::default())
            }
            ObjectKind::DocumentTopic => Self::DocumentTopic(DocumentTopic::default()),
            ObjectKind::DocumentCode => Self::DocumentCode(DocumentCode::default()),
            ObjectKind::DocumentMermaid => Self::DocumentMermaid(DocumentMermaid::default()),
            ObjectKind::DocumentHtml => Self::DocumentHtml(DocumentHtml::default()),
            ObjectKind::DocumentImage => Self::DocumentImage(DocumentImage::default()),
            ObjectKind::Concept => Self::Concept(Concept::default()),
            ObjectKind::RequirementUser => Self::RequirementUser(RequirementUser::default()),
            ObjectKind::RequirementStory => Self::RequirementStory(RequirementStory::default()),
            ObjectKind::RequirementSystem => Self::RequirementSystem(RequirementSystem::default()),
            ObjectKind::RequirementModule => Self::RequirementModule(RequirementModule::default()),
            ObjectKind::RequirementFunction => {
                Self::RequirementFunction(RequirementFunction::default())
            }
            ObjectKind::TechnicalDirectory => {
                Self::TechnicalDirectory(TechnicalDirectory::default())
            }
            ObjectKind::TechnicalFile => Self::TechnicalFile(TechnicalFile::default()),
            ObjectKind::TechnicalLayer => Self::TechnicalLayer(TechnicalLayer::default()),
            ObjectKind::TechnicalNamespace => {
                Self::TechnicalNamespace(TechnicalNamespace::default())
            }
            ObjectKind::TechnicalClass => Self::TechnicalClass(TechnicalClass::default()),
            ObjectKind::TechnicalStruct => Self::TechnicalStruct(TechnicalStruct::default()),
            ObjectKind::TechnicalEnum => Self::TechnicalEnum(TechnicalEnum::default()),
            ObjectKind::TechnicalInterface => {
                Self::TechnicalInterface(TechnicalInterface::default())
            }
            ObjectKind::TechnicalMethod => Self::TechnicalMethod(TechnicalMethod::default()),
            ObjectKind::TechnicalFunction => Self::TechnicalFunction(TechnicalFunction::default()),
            ObjectKind::TechnicalMixin => Self::TechnicalMixin(TechnicalMixin::default()),
            ObjectKind::TechnicalPart => Self::TechnicalPart(TechnicalPart::default()),
            ObjectKind::TechnicalVariable => Self::TechnicalVariable(TechnicalVariable::default()),
            ObjectKind::TechnicalConstant => Self::TechnicalConstant(TechnicalConstant::default()),
            ObjectKind::TechnicalMember => Self::TechnicalMember(TechnicalMember::default()),
            ObjectKind::TechnicalProperty => Self::TechnicalProperty(TechnicalProperty::default()),
            ObjectKind::TechnicalEnumValue => {
                Self::TechnicalEnumValue(TechnicalEnumValue::default())
            }
            ObjectKind::TechnicalArgument => Self::TechnicalArgument(TechnicalArgument::default()),
            ObjectKind::TechnicalReturnValue => {
                Self::TechnicalReturnValue(TechnicalReturnValue::default())
            }
            ObjectKind::ProjectRoot => Self::ProjectRoot(ProjectRoot::default()),
            ObjectKind::ProjectDocument => Self::ProjectDocument(ProjectDocument::default()),
            ObjectKind::InteractionRoot => Self::InteractionRoot(InteractionRoot::default()),
            ObjectKind::InteractionSystemRoot => {
                Self::InteractionSystemRoot(InteractionSystemRoot::default())
            }
            ObjectKind::InteractionFlowRoot => {
                Self::InteractionFlowRoot(InteractionFlowRoot::default())
            }
            ObjectKind::InteractionSystem => Self::InteractionSystem(InteractionSystem::default()),
            ObjectKind::InteractionElement => {
                Self::InteractionElement(InteractionElement::default())
            }
            ObjectKind::InteractionFlow => Self::InteractionFlow(InteractionFlow::default()),
            ObjectKind::InteractionFlowDirectory => {
                Self::InteractionFlowDirectory(InteractionFlowDirectory::default())
            }
        }
    }

    /// A project root: its identity, and the `document` object that carries its text.
    pub fn new_project_root(
        qname: SymbolHash,
        name: SymbolHash,
        parent: SymbolHash,
        document: ObjectHash,
    ) -> Self {
        Self::ProjectRoot(ProjectRoot {
            qname,
            name,
            parent,
            document,
        })
    }

    /// A project document: its identity, and the `document` object holding its content.
    pub fn new_project_document(
        qname: SymbolHash,
        name: SymbolHash,
        parent: SymbolHash,
        document: ObjectHash,
    ) -> Self {
        Self::ProjectDocument(ProjectDocument {
            qname,
            name,
            parent,
            document,
        })
    }

    /// A technical root: its identity, and the object lists of its `files`, `directories`,
    /// `namespaces` and `systems`.
    pub fn new_technical_root(
        qname: SymbolHash,
        name: SymbolHash,
        parent: SymbolHash,
        file: ObjectHash,
        directory: ObjectHash,
        namespace: ObjectHash,
        system: ObjectHash,
    ) -> Self {
        Self::TechnicalRoot(TechnicalRoot {
            qname,
            name,
            parent,
            file,
            directory,
            namespace,
            system,
        })
    }

    /// A requirement root: its identity, and the object lists of its `users`, `stories` and
    /// `systems`.
    pub fn new_requirement_root(
        qname: SymbolHash,
        name: SymbolHash,
        parent: SymbolHash,
        user: ObjectHash,
        story: ObjectHash,
        system: ObjectHash,
    ) -> Self {
        Self::RequirementRoot(RequirementRoot {
            qname,
            name,
            parent,
            user,
            story,
            system,
        })
    }

    /// A concept directory: its identity, and the object lists of its child `directories`
    /// and `concepts`.
    pub fn new_concept_directory(
        qname: SymbolHash,
        name: SymbolHash,
        parent: SymbolHash,
        directories: ObjectHash,
        concepts: ObjectHash,
    ) -> Self {
        Self::ConceptDirectory(ConceptDirectory {
            qname,
            name,
            parent,
            directories,
            concepts,
        })
    }

    /// A technical system: its identity (`qname`, `name`, `parent`), the object lists of its
    /// `members`, `modules`, `layers`, `constants` and `variables`, its `position` in the
    /// tree, the free-text fields (`responsibilities`, `non_responsibilities`, `features`,
    /// `non_features`, `invariants`, `constraints`, `design_principles`,
    /// `external_dependencies`) and the two topic lists (`usage`, `design_points`).
    ///
    /// The order is the field order of the record, so this reads next to the `save` and
    /// `load_v*` of `io.rs`.
    pub fn new_technical_system(
        qname: SymbolHash,
        name: SymbolHash,
        parent: SymbolHash,
        members: ObjectHash,
        modules: ObjectHash,
        layers: ObjectHash,
        constants: ObjectHash,
        variables: ObjectHash,
        position: ObjectHash,
        responsibilities: Vec<String>,
        non_responsibilities: Vec<String>,
        features: Vec<String>,
        non_features: Vec<String>,
        invariants: Vec<String>,
        constraints: Vec<String>,
        design_principles: Vec<String>,
        external_dependencies: Vec<String>,
        usage: TopicList,
        design_points: TopicList,
    ) -> Self {
        Self::TechnicalSystem(TechnicalSystem {
            qname,
            name,
            parent,
            members,
            modules,
            layers,
            constants,
            variables,
            position,
            responsibilities,
            non_responsibilities,
            features,
            non_features,
            invariants,
            constraints,
            design_principles,
            external_dependencies,
            usage,
            design_points,
        })
    }

    /// A technical module: its identity, the object lists of its `members`, `constants` and
    /// `variables`, the symbol list of the `dependencies` it names, its `position`, the
    /// free-text fields (`responsibilities`, `non_responsibilities`, `features`,
    /// `non_features`, `invariants`, `constraints`, `design_principles`) and the two topic
    /// lists (`usage`, `design_points`).
    pub fn new_technical_module(
        qname: SymbolHash,
        name: SymbolHash,
        parent: SymbolHash,
        members: ObjectHash,
        dependencies: Vec<SymbolHash>,
        constants: ObjectHash,
        variables: ObjectHash,
        position: ObjectHash,
        responsibilities: Vec<String>,
        non_responsibilities: Vec<String>,
        features: Vec<String>,
        non_features: Vec<String>,
        invariants: Vec<String>,
        constraints: Vec<String>,
        design_principles: Vec<String>,
        usage: TopicList,
        design_points: TopicList,
    ) -> Self {
        Self::TechnicalModule(TechnicalModule {
            qname,
            name,
            parent,
            members,
            dependencies,
            constants,
            variables,
            position,
            responsibilities,
            non_responsibilities,
            features,
            non_features,
            invariants,
            constraints,
            design_principles,
            usage,
            design_points,
        })
    }

    /// The repository's root object: its identity (without a parent), the git commit of the
    /// source tree it was built from (`source_commit`), and the object lists of the
    /// `technical`, `requirement`, `concept` and `interaction` trees.
    pub fn new_root(
        qname: SymbolHash,
        name: SymbolHash,
        source_commit: GitCommit,
        technical: ObjectHash,
        requirement: ObjectHash,
        concept: ObjectHash,
        interaction: ObjectHash,
    ) -> Self {
        Self::Root(Root {
            qname,
            name,
            source_commit,
            technical,
            requirement,
            concept,
            interaction,
        })
    }

    /// An object list: its identity and the `items` it holds, in order.
    pub fn new_object_list(
        qname: SymbolHash,
        name: SymbolHash,
        parent: SymbolHash,
        items: Vec<ObjectHash>,
    ) -> Self {
        Self::ObjectList(ObjectList {
            qname,
            name,
            parent,
            items,
        })
    }

    /// A text document with `content` as its text.
    ///
    /// `qname`, `name` and `parent` are interned from `parent_qname` and `name` (a random
    /// name when `name` is `None`), so the caller gives the parent's qname rather than
    /// three symbols.
    pub fn new_document_text(
        store: &dyn Store,
        parent_qname: &str,
        name: Option<&str>,
        content: String,
    ) -> Result<Self> {
        let (qname, name, parent) = new_identity(store, parent_qname, name)?;
        Ok(Self::DocumentText(DocumentText {
            qname,
            name,
            parent,
            content,
        }))
    }

    /// A document list: its identity and the `items` (document objects) it holds, in order.
    pub fn new_document_list(
        qname: SymbolHash,
        name: SymbolHash,
        parent: SymbolHash,
        items: Vec<ObjectHash>,
    ) -> Self {
        Self::DocumentList(DocumentList {
            qname,
            name,
            parent,
            items,
        })
    }

    /// A paragraph list: its identity and the `items` (text documents, one per paragraph) it
    /// holds, in order.
    pub fn new_document_paragraph_list(
        qname: SymbolHash,
        name: SymbolHash,
        parent: SymbolHash,
        items: Vec<ObjectHash>,
    ) -> Self {
        Self::DocumentParagraphList(DocumentParagraphList {
            qname,
            name,
            parent,
            items,
        })
    }

    /// A topic in a document: its identity, its `title`, and the `body` object holding the
    /// topic's text.
    ///
    /// `qname`, `name` and `parent` are interned from `parent_qname` and `name` (a random
    /// name when `name` is `None`).
    pub fn new_document_topic(
        store: &dyn Store,
        parent_qname: &str,
        name: Option<&str>,
        title: String,
        body: ObjectHash,
    ) -> Result<Self> {
        let (qname, name, parent) = new_identity(store, parent_qname, name)?;
        Ok(Self::DocumentTopic(DocumentTopic {
            qname,
            name,
            parent,
            title,
            body,
        }))
    }

    /// A code block: its identity, the `language` it is written in and its `source`.
    ///
    /// `qname`, `name` and `parent` are interned from `parent_qname` and `name` (a random
    /// name when `name` is `None`).
    pub fn new_document_code(
        store: &dyn Store,
        parent_qname: &str,
        name: Option<&str>,
        language: String,
        source: String,
    ) -> Result<Self> {
        let (qname, name, parent) = new_identity(store, parent_qname, name)?;
        Ok(Self::DocumentCode(DocumentCode {
            qname,
            name,
            parent,
            language,
            source,
        }))
    }

    /// A Mermaid diagram: its identity and its `source`.
    pub fn new_document_mermaid(
        qname: SymbolHash,
        name: SymbolHash,
        parent: SymbolHash,
        source: String,
    ) -> Self {
        Self::DocumentMermaid(DocumentMermaid {
            qname,
            name,
            parent,
            source,
        })
    }

    /// An HTML block: its identity and its `source`.
    ///
    /// `qname`, `name` and `parent` are interned from `parent_qname` and `name` (a random
    /// name when `name` is `None`).
    pub fn new_document_html(
        store: &dyn Store,
        parent_qname: &str,
        name: Option<&str>,
        source: String,
    ) -> Result<Self> {
        let (qname, name, parent) = new_identity(store, parent_qname, name)?;
        Ok(Self::DocumentHtml(DocumentHtml {
            qname,
            name,
            parent,
            source,
        }))
    }

    /// An image: its identity, its `media_type` and the encoded `data`.
    ///
    /// `qname`, `name` and `parent` are interned from `parent_qname` and `name` (a random
    /// name when `name` is `None`).
    pub fn new_document_image(
        store: &dyn Store,
        parent_qname: &str,
        name: Option<&str>,
        media_type: String,
        data: Vec<u8>,
    ) -> Result<Self> {
        let (qname, name, parent) = new_identity(store, parent_qname, name)?;
        Ok(Self::DocumentImage(DocumentImage {
            qname,
            name,
            parent,
            media_type,
            data,
        }))
    }

    /// A concept: its identity, the `display_name` shown for it, and the `explanation`
    /// paragraphs that describe it.
    pub fn new_concept(
        qname: SymbolHash,
        name: SymbolHash,
        parent: SymbolHash,
        display_name: String,
        explanation: ParagraphList,
    ) -> Self {
        Self::Concept(Concept {
            qname,
            name,
            parent,
            display_name,
            explanation,
        })
    }

    /// A requirement user: its identity, its `display_name`, the profile fields (`age`,
    /// `occupation`, `situations`, `hobbies`, `needs`), its `priority` level and the
    /// `stories` it appears in.
    pub fn new_requirement_user(
        qname: SymbolHash,
        name: SymbolHash,
        parent: SymbolHash,
        display_name: String,
        age: String,
        occupation: String,
        situations: Vec<String>,
        hobbies: Vec<String>,
        needs: Vec<String>,
        priority: u8,
        stories: Vec<SymbolHash>,
    ) -> Self {
        Self::RequirementUser(RequirementUser {
            qname,
            name,
            parent,
            display_name,
            age,
            occupation,
            situations,
            hobbies,
            needs,
            priority,
            stories,
        })
    }

    /// A requirement story: its identity, its `display_name`, what has to hold before it
    /// (`preconditions`), its `frequency` level, the `narrative` object, the `requirement`
    /// lines it asks for, the requirement symbols it `supporters` and `functions`, and its
    /// `protagonist`.
    pub fn new_requirement_story(
        qname: SymbolHash,
        name: SymbolHash,
        parent: SymbolHash,
        display_name: String,
        preconditions: Vec<String>,
        frequency: u8,
        narrative: ObjectHash,
        requirement: Vec<String>,
        supporters: Vec<SymbolHash>,
        functions: Vec<SymbolHash>,
        protagonist: SymbolHash,
    ) -> Self {
        Self::RequirementStory(RequirementStory {
            qname,
            name,
            parent,
            display_name,
            preconditions,
            frequency,
            narrative,
            requirement,
            supporters,
            functions,
            protagonist,
        })
    }

    /// A requirement system: its identity, its `display_name`, its `position`, its
    /// `app_form`, the `users` it serves and the object list of its `modules`.
    pub fn new_requirement_system(
        qname: SymbolHash,
        name: SymbolHash,
        parent: SymbolHash,
        display_name: String,
        position: ObjectHash,
        app_form: ObjectHash,
        users: Vec<SymbolHash>,
        modules: ObjectHash,
    ) -> Self {
        Self::RequirementSystem(RequirementSystem {
            qname,
            name,
            parent,
            display_name,
            position,
            app_form,
            users,
            modules,
        })
    }

    /// A requirement module: its identity, its `display_name`, its `position`, and the object
    /// list of its `functions`.
    pub fn new_requirement_module(
        qname: SymbolHash,
        name: SymbolHash,
        parent: SymbolHash,
        display_name: String,
        position: ObjectHash,
        functions: ObjectHash,
    ) -> Self {
        Self::RequirementModule(RequirementModule {
            qname,
            name,
            parent,
            display_name,
            position,
            functions,
        })
    }

    /// A requirement function: its identity, its `display_name`, its `function_type` level,
    /// its `position`, and the free-text fields (`preconditions`, `inputs`, `outputs`,
    /// `effects`).
    pub fn new_requirement_function(
        qname: SymbolHash,
        name: SymbolHash,
        parent: SymbolHash,
        display_name: String,
        function_type: u8,
        position: ObjectHash,
        preconditions: Vec<String>,
        inputs: Vec<String>,
        outputs: Vec<String>,
        effects: Vec<String>,
    ) -> Self {
        Self::RequirementFunction(RequirementFunction {
            qname,
            name,
            parent,
            display_name,
            function_type,
            position,
            preconditions,
            inputs,
            outputs,
            effects,
        })
    }

    /// A technical directory: its identity, the source `path` it stands for, the object list
    /// of its `children` and its `position`.
    pub fn new_technical_directory(
        qname: SymbolHash,
        name: SymbolHash,
        parent: SymbolHash,
        source: SourcePath,
        children: ObjectHash,
        position: ObjectHash,
    ) -> Self {
        Self::TechnicalDirectory(TechnicalDirectory {
            qname,
            name,
            parent,
            source,
            children,
            position,
        })
    }

    /// A technical file: its identity, the source `path` it stands for, the object list of
    /// the `entities` in it and its `position`.
    pub fn new_technical_file(
        qname: SymbolHash,
        name: SymbolHash,
        parent: SymbolHash,
        source: SourcePath,
        entities: ObjectHash,
        position: ObjectHash,
    ) -> Self {
        Self::TechnicalFile(TechnicalFile {
            qname,
            name,
            parent,
            source,
            entities,
            position,
        })
    }

    /// A technical layer: its identity, the object list of its `members`, the `dependencies`
    /// it names and its `position`.
    pub fn new_technical_layer(
        qname: SymbolHash,
        name: SymbolHash,
        parent: SymbolHash,
        members: ObjectHash,
        dependencies: Vec<SymbolHash>,
        position: ObjectHash,
    ) -> Self {
        Self::TechnicalLayer(TechnicalLayer {
            qname,
            name,
            parent,
            members,
            dependencies,
            position,
        })
    }

    /// A technical namespace: its identity, the object lists of its `children`, `entities`,
    /// `constants` and `variables`, and its `position`.
    pub fn new_technical_namespace(
        qname: SymbolHash,
        name: SymbolHash,
        parent: SymbolHash,
        children: ObjectHash,
        entities: ObjectHash,
        constants: ObjectHash,
        variables: ObjectHash,
        position: ObjectHash,
    ) -> Self {
        Self::TechnicalNamespace(TechnicalNamespace {
            qname,
            name,
            parent,
            children,
            entities,
            constants,
            variables,
            position,
        })
    }

    /// A technical class: its identity (`qname`, `name`, `parent`), the `namespace`, `file`
    /// and `module` it belongs to, its source `span`, its `superclass`, `interfaces` and
    /// `mixins`, its explicit and implicit `dependencies`, the object lists of its
    /// `methods`, `types`, `parts`, `constants`, `members` and `properties`, its `position`,
    /// the free-text fields (`responsibilities`, `non_responsibilities`, `features`,
    /// `non_features`, `invariants`, `constraints`, `design_principles`) and the two topic
    /// lists (`usage`, `design_points`).
    pub fn new_technical_class(
        qname: SymbolHash,
        name: SymbolHash,
        parent: SymbolHash,
        namespace: SymbolHash,
        file: SymbolHash,
        module: SymbolHash,
        source: SourceSpan,
        superclass: SymbolHash,
        interfaces: Vec<SymbolHash>,
        mixins: Vec<SymbolHash>,
        explicit_dependencies: Vec<SymbolHash>,
        implicit_dependencies: Vec<SymbolHash>,
        method: ObjectHash,
        types: ObjectHash,
        parts: ObjectHash,
        constants: ObjectHash,
        members: ObjectHash,
        properties: ObjectHash,
        position: ObjectHash,
        responsibilities: Vec<String>,
        non_responsibilities: Vec<String>,
        features: Vec<String>,
        non_features: Vec<String>,
        invariants: Vec<String>,
        constraints: Vec<String>,
        design_principles: Vec<String>,
        usage: TopicList,
        design_points: TopicList,
    ) -> Self {
        Self::TechnicalClass(TechnicalClass {
            qname,
            name,
            parent,
            namespace,
            file,
            module,
            source,
            superclass,
            interfaces,
            mixins,
            explicit_dependencies,
            implicit_dependencies,
            method,
            types,
            parts,
            constants,
            members,
            properties,
            position,
            responsibilities,
            non_responsibilities,
            features,
            non_features,
            invariants,
            constraints,
            design_principles,
            usage,
            design_points,
        })
    }

    /// A technical struct: its identity, its `namespace`, `file` and `module`, its source
    /// `span`, the `dependencies` it names, the object lists of its `methods`, `types`,
    /// `constants` and `members`, its `position` and its `invariants`.
    pub fn new_technical_struct(
        qname: SymbolHash,
        name: SymbolHash,
        parent: SymbolHash,
        namespace: SymbolHash,
        file: SymbolHash,
        module: SymbolHash,
        source: SourceSpan,
        dependencies: Vec<SymbolHash>,
        method: ObjectHash,
        types: ObjectHash,
        constants: ObjectHash,
        members: ObjectHash,
        position: ObjectHash,
        invariants: Vec<String>,
    ) -> Self {
        Self::TechnicalStruct(TechnicalStruct {
            qname,
            name,
            parent,
            namespace,
            file,
            module,
            source,
            dependencies,
            method,
            types,
            constants,
            members,
            position,
            invariants,
        })
    }

    /// A technical enum: its identity, its `namespace`, `file` and `module`, its source
    /// `span`, the `dependencies` it names, the object list of its `values` and its
    /// `position`.
    pub fn new_technical_enum(
        qname: SymbolHash,
        name: SymbolHash,
        parent: SymbolHash,
        namespace: SymbolHash,
        file: SymbolHash,
        module: SymbolHash,
        source: SourceSpan,
        dependencies: Vec<SymbolHash>,
        values: ObjectHash,
        position: ObjectHash,
    ) -> Self {
        Self::TechnicalEnum(TechnicalEnum {
            qname,
            name,
            parent,
            namespace,
            file,
            module,
            source,
            dependencies,
            values,
            position,
        })
    }

    /// A technical interface: its identity, its `namespace`, `file` and `module`, its source
    /// `span`, the interface it `extends`, the `dependencies` it names, the object list of
    /// its `methods`, its `position`, the free-text fields (`responsibilities`,
    /// `non_responsibilities`, `features`, `non_features`, `invariants`) and the two topic
    /// lists (`usage`, `design_points`).
    pub fn new_technical_interface(
        qname: SymbolHash,
        name: SymbolHash,
        parent: SymbolHash,
        namespace: SymbolHash,
        file: SymbolHash,
        module: SymbolHash,
        source: SourceSpan,
        extends: SymbolHash,
        dependencies: Vec<SymbolHash>,
        methods: ObjectHash,
        position: ObjectHash,
        responsibilities: Vec<String>,
        non_responsibilities: Vec<String>,
        features: Vec<String>,
        non_features: Vec<String>,
        invariants: Vec<String>,
        usage: TopicList,
        design_points: TopicList,
    ) -> Self {
        Self::TechnicalInterface(TechnicalInterface {
            qname,
            name,
            parent,
            namespace,
            file,
            module,
            source,
            extends,
            dependencies,
            methods,
            position,
            responsibilities,
            non_responsibilities,
            features,
            non_features,
            invariants,
            usage,
            design_points,
        })
    }

    /// A technical method: its identity, its source `span`, its modifiers (`is_static`,
    /// `is_async`, `is_abstract`, `is_const`), the method it `overrides`, its explicit and
    /// implicit `dependencies`, its `position`, the object lists of its `arguments` and
    /// `return_value`, and the two topic lists (`usage`, `design_points`).
    pub fn new_technical_method(
        qname: SymbolHash,
        name: SymbolHash,
        parent: SymbolHash,
        source: SourceSpan,
        is_static: bool,
        is_async: bool,
        is_abstract: bool,
        is_const: bool,
        overrides: SymbolHash,
        explicit_dependencies: Vec<SymbolHash>,
        implicit_dependencies: Vec<SymbolHash>,
        position: ObjectHash,
        arguments: ObjectHash,
        return_value: ObjectHash,
        usage: TopicList,
        design_points: TopicList,
    ) -> Self {
        Self::TechnicalMethod(TechnicalMethod {
            qname,
            name,
            parent,
            source,
            is_static,
            is_async,
            is_abstract,
            is_const,
            overrides,
            explicit_dependencies,
            implicit_dependencies,
            position,
            arguments,
            return_value,
            usage,
            design_points,
        })
    }

    /// A technical function: its identity, its `namespace`, `file` and `module`, its source
    /// `span`, its `is_async` modifier, its explicit and implicit `dependencies`, its
    /// `position`, the object lists of its `arguments` and `return_value`, and the two topic
    /// lists (`usage`, `design_points`).
    pub fn new_technical_function(
        qname: SymbolHash,
        name: SymbolHash,
        parent: SymbolHash,
        namespace: SymbolHash,
        file: SymbolHash,
        module: SymbolHash,
        source: SourceSpan,
        is_async: bool,
        explicit_dependencies: Vec<SymbolHash>,
        implicit_dependencies: Vec<SymbolHash>,
        position: ObjectHash,
        arguments: ObjectHash,
        return_value: ObjectHash,
        usage: TopicList,
        design_points: TopicList,
    ) -> Self {
        Self::TechnicalFunction(TechnicalFunction {
            qname,
            name,
            parent,
            namespace,
            file,
            module,
            source,
            is_async,
            explicit_dependencies,
            implicit_dependencies,
            position,
            arguments,
            return_value,
            usage,
            design_points,
        })
    }

    /// A technical mixin: its identity, its `namespace`, `file` and `module`, its source
    /// `span`, the classes it can be applied `on`, its `superclass`, `interfaces` and
    /// `mixins`, its explicit and implicit `dependencies`, the object lists of its `methods`
    /// and `types`, its `position`, the free-text fields (`responsibilities`,
    /// `non_responsibilities`, `features`, `non_features`, `invariants`) and the two topic
    /// lists (`usage`, `design_points`).
    pub fn new_technical_mixin(
        qname: SymbolHash,
        name: SymbolHash,
        parent: SymbolHash,
        namespace: SymbolHash,
        file: SymbolHash,
        module: SymbolHash,
        source: SourceSpan,
        on: Vec<SymbolHash>,
        superclass: SymbolHash,
        interfaces: Vec<SymbolHash>,
        mixins: Vec<SymbolHash>,
        explicit_dependencies: Vec<SymbolHash>,
        implicit_dependencies: Vec<SymbolHash>,
        methods: ObjectHash,
        types: ObjectHash,
        position: ObjectHash,
        responsibilities: Vec<String>,
        non_responsibilities: Vec<String>,
        features: Vec<String>,
        non_features: Vec<String>,
        invariants: Vec<String>,
        usage: TopicList,
        design_points: TopicList,
    ) -> Self {
        Self::TechnicalMixin(TechnicalMixin {
            qname,
            name,
            parent,
            namespace,
            file,
            module,
            source,
            on,
            superclass,
            interfaces,
            mixins,
            explicit_dependencies,
            implicit_dependencies,
            methods,
            types,
            position,
            responsibilities,
            non_responsibilities,
            features,
            non_features,
            invariants,
            usage,
            design_points,
        })
    }

    /// A technical part of a class: its identity, its source `span`, its explicit and implicit
    /// `dependencies`, and the object lists of its `members`, `methods` and `types`.
    ///
    /// `qname`, `name` and `parent` are interned from `parent_qname` and `name` (a random
    /// name when `name` is `None`).
    pub fn new_technical_part(
        store: &dyn Store,
        parent_qname: &str,
        name: Option<&str>,
        source: SourceSpan,
        explicit_dependencies: Vec<SymbolHash>,
        implicit_dependencies: Vec<SymbolHash>,
        members: ObjectHash,
        methods: ObjectHash,
        types: ObjectHash,
    ) -> Result<Self> {
        let (qname, name, parent) = new_identity(store, parent_qname, name)?;
        Ok(Self::TechnicalPart(TechnicalPart {
            qname,
            name,
            parent,
            source,
            explicit_dependencies,
            implicit_dependencies,
            members,
            methods,
            types,
        }))
    }

    /// A technical variable: its identity, its source `span`, its type (`ty`) and its
    /// `position`.
    pub fn new_technical_variable(
        qname: SymbolHash,
        name: SymbolHash,
        parent: SymbolHash,
        source: SourceSpan,
        ty: SymbolHash,
        position: ObjectHash,
    ) -> Self {
        Self::TechnicalVariable(TechnicalVariable {
            qname,
            name,
            parent,
            source,
            ty,
            position,
        })
    }

    /// A technical constant: its identity, its source `span`, its type (`ty`) and its
    /// `position`.
    pub fn new_technical_constant(
        qname: SymbolHash,
        name: SymbolHash,
        parent: SymbolHash,
        source: SourceSpan,
        ty: SymbolHash,
        position: ObjectHash,
    ) -> Self {
        Self::TechnicalConstant(TechnicalConstant {
            qname,
            name,
            parent,
            source,
            ty,
            position,
        })
    }

    /// A technical member (a field): its identity, its source `span`, its type (`ty`), its
    /// modifiers (`is_static`, `is_const`) and its `position`.
    pub fn new_technical_member(
        qname: SymbolHash,
        name: SymbolHash,
        parent: SymbolHash,
        source: SourceSpan,
        ty: SymbolHash,
        is_static: bool,
        is_const: bool,
        position: ObjectHash,
    ) -> Self {
        Self::TechnicalMember(TechnicalMember {
            qname,
            name,
            parent,
            source,
            ty,
            is_static,
            is_const,
            position,
        })
    }

    /// A technical property: its identity, its type (`ty`), the spans of its `getter` and
    /// `setter`, and its `position`.
    pub fn new_technical_property(
        qname: SymbolHash,
        name: SymbolHash,
        parent: SymbolHash,
        ty: SymbolHash,
        getter: SourceSpan,
        setter: SourceSpan,
        position: ObjectHash,
    ) -> Self {
        Self::TechnicalProperty(TechnicalProperty {
            qname,
            name,
            parent,
            ty,
            getter,
            setter,
            position,
        })
    }

    /// A technical enum value: its identity, its source `span` and its `position`.
    pub fn new_technical_enum_value(
        qname: SymbolHash,
        name: SymbolHash,
        parent: SymbolHash,
        source: SourceSpan,
        position: ObjectHash,
    ) -> Self {
        Self::TechnicalEnumValue(TechnicalEnumValue {
            qname,
            name,
            parent,
            source,
            position,
        })
    }

    /// A technical argument of a method or function: its identity, its source `span`, its
    /// type (`ty`) and its `position`.
    pub fn new_technical_argument(
        qname: SymbolHash,
        name: SymbolHash,
        parent: SymbolHash,
        source: SourceSpan,
        ty: SymbolHash,
        position: ObjectHash,
    ) -> Self {
        Self::TechnicalArgument(TechnicalArgument {
            qname,
            name,
            parent,
            source,
            ty,
            position,
        })
    }

    /// A return value of a method or function: its identity, its source `span`, its type
    /// (`ty`) and its `position`.
    pub fn new_technical_return_value(
        qname: SymbolHash,
        name: SymbolHash,
        parent: SymbolHash,
        source: SourceSpan,
        ty: SymbolHash,
        position: ObjectHash,
    ) -> Self {
        Self::TechnicalReturnValue(TechnicalReturnValue {
            qname,
            name,
            parent,
            source,
            ty,
            position,
        })
    }
}
