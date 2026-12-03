use crate::hash::GitCommit;
use crate::refs::{ObjectRef, ObjectRefList, StringRef, StringRefList};
use crate::source::{SourcePath, SourceSpan};

use super::*;

impl TechnicalRoot {
    pub fn qname(&self) -> StringRef {
        StringRef(self.qname)
    }
    pub fn name(&self) -> StringRef {
        StringRef(self.name)
    }
    pub fn parent(&self) -> StringRef {
        StringRef(self.parent)
    }
    pub fn file(&self) -> ObjectRef {
        ObjectRef(self.file)
    }
    pub fn directory(&self) -> ObjectRef {
        ObjectRef(self.directory)
    }
    pub fn namespace(&self) -> ObjectRef {
        ObjectRef(self.namespace)
    }
    pub fn system(&self) -> ObjectRef {
        ObjectRef(self.system)
    }
}

impl RequirementRoot {
    pub fn qname(&self) -> StringRef {
        StringRef(self.qname)
    }
    pub fn name(&self) -> StringRef {
        StringRef(self.name)
    }
    pub fn parent(&self) -> StringRef {
        StringRef(self.parent)
    }
    pub fn user(&self) -> ObjectRef {
        ObjectRef(self.user)
    }
    pub fn story(&self) -> ObjectRef {
        ObjectRef(self.story)
    }
    pub fn system(&self) -> ObjectRef {
        ObjectRef(self.system)
    }
}

impl ConceptDirectory {
    pub fn qname(&self) -> StringRef {
        StringRef(self.qname)
    }
    pub fn name(&self) -> StringRef {
        StringRef(self.name)
    }
    pub fn parent(&self) -> StringRef {
        StringRef(self.parent)
    }
    pub fn directories(&self) -> ObjectRef {
        ObjectRef(self.directories)
    }
    pub fn concepts(&self) -> ObjectRef {
        ObjectRef(self.concepts)
    }
}

impl TechnicalSystem {
    pub fn qname(&self) -> StringRef {
        StringRef(self.qname)
    }
    pub fn name(&self) -> StringRef {
        StringRef(self.name)
    }
    pub fn parent(&self) -> StringRef {
        StringRef(self.parent)
    }
    pub fn members(&self) -> ObjectRef {
        ObjectRef(self.members)
    }
    pub fn modules(&self) -> ObjectRef {
        ObjectRef(self.modules)
    }
    pub fn layers(&self) -> ObjectRef {
        ObjectRef(self.layers)
    }
    pub fn constants(&self) -> ObjectRef {
        ObjectRef(self.constants)
    }
    pub fn variables(&self) -> ObjectRef {
        ObjectRef(self.variables)
    }
    pub fn position(&self) -> ObjectRef {
        ObjectRef(self.position)
    }
    pub fn responsibilities(&self) -> &[String] {
        &self.responsibilities
    }
    pub fn non_responsibilities(&self) -> &[String] {
        &self.non_responsibilities
    }
    pub fn features(&self) -> &[String] {
        &self.features
    }
    pub fn non_features(&self) -> &[String] {
        &self.non_features
    }
    pub fn invariants(&self) -> &[String] {
        &self.invariants
    }
    pub fn constraints(&self) -> &[String] {
        &self.constraints
    }
    pub fn design_principles(&self) -> &[String] {
        &self.design_principles
    }
    pub fn external_dependencies(&self) -> &[String] {
        &self.external_dependencies
    }
    pub fn usage(&self) -> &TopicList {
        &self.usage
    }
    pub fn design_points(&self) -> &TopicList {
        &self.design_points
    }
}

impl TechnicalModule {
    pub fn qname(&self) -> StringRef {
        StringRef(self.qname)
    }
    pub fn name(&self) -> StringRef {
        StringRef(self.name)
    }
    pub fn parent(&self) -> StringRef {
        StringRef(self.parent)
    }
    pub fn members(&self) -> ObjectRef {
        ObjectRef(self.members)
    }
    pub fn dependencies(&self) -> StringRefList {
        StringRefList(self.dependencies.clone())
    }
    pub fn constants(&self) -> ObjectRef {
        ObjectRef(self.constants)
    }
    pub fn variables(&self) -> ObjectRef {
        ObjectRef(self.variables)
    }
    pub fn position(&self) -> ObjectRef {
        ObjectRef(self.position)
    }
    pub fn responsibilities(&self) -> &[String] {
        &self.responsibilities
    }
    pub fn non_responsibilities(&self) -> &[String] {
        &self.non_responsibilities
    }
    pub fn features(&self) -> &[String] {
        &self.features
    }
    pub fn non_features(&self) -> &[String] {
        &self.non_features
    }
    pub fn invariants(&self) -> &[String] {
        &self.invariants
    }
    pub fn constraints(&self) -> &[String] {
        &self.constraints
    }
    pub fn design_principles(&self) -> &[String] {
        &self.design_principles
    }
    pub fn usage(&self) -> &TopicList {
        &self.usage
    }
    pub fn design_points(&self) -> &TopicList {
        &self.design_points
    }
}

impl TechnicalLayer {
    pub fn qname(&self) -> StringRef {
        StringRef(self.qname)
    }
    pub fn name(&self) -> StringRef {
        StringRef(self.name)
    }
    pub fn parent(&self) -> StringRef {
        StringRef(self.parent)
    }
    pub fn members(&self) -> ObjectRef {
        ObjectRef(self.members)
    }
    pub fn dependencies(&self) -> StringRefList {
        StringRefList(self.dependencies.clone())
    }
    pub fn position(&self) -> ObjectRef {
        ObjectRef(self.position)
    }
}

impl TechnicalDirectory {
    pub fn qname(&self) -> StringRef {
        StringRef(self.qname)
    }
    pub fn name(&self) -> StringRef {
        StringRef(self.name)
    }
    pub fn parent(&self) -> StringRef {
        StringRef(self.parent)
    }
    pub fn source(&self) -> SourcePath {
        self.source
    }
    pub fn children(&self) -> ObjectRef {
        ObjectRef(self.children)
    }
    pub fn position(&self) -> ObjectRef {
        ObjectRef(self.position)
    }
}

impl TechnicalFile {
    pub fn qname(&self) -> StringRef {
        StringRef(self.qname)
    }
    pub fn name(&self) -> StringRef {
        StringRef(self.name)
    }
    pub fn parent(&self) -> StringRef {
        StringRef(self.parent)
    }
    pub fn source(&self) -> SourcePath {
        self.source
    }
    pub fn entities(&self) -> ObjectRef {
        ObjectRef(self.entities)
    }
    pub fn position(&self) -> ObjectRef {
        ObjectRef(self.position)
    }
}

impl TechnicalNamespace {
    pub fn qname(&self) -> StringRef {
        StringRef(self.qname)
    }
    pub fn name(&self) -> StringRef {
        StringRef(self.name)
    }
    pub fn parent(&self) -> StringRef {
        StringRef(self.parent)
    }
    pub fn children(&self) -> ObjectRef {
        ObjectRef(self.children)
    }
    pub fn entities(&self) -> ObjectRef {
        ObjectRef(self.entities)
    }
    pub fn constants(&self) -> ObjectRef {
        ObjectRef(self.constants)
    }
    pub fn variables(&self) -> ObjectRef {
        ObjectRef(self.variables)
    }
    pub fn position(&self) -> ObjectRef {
        ObjectRef(self.position)
    }
}

impl TechnicalClass {
    pub fn qname(&self) -> StringRef {
        StringRef(self.qname)
    }
    pub fn name(&self) -> StringRef {
        StringRef(self.name)
    }
    pub fn parent(&self) -> StringRef {
        StringRef(self.parent)
    }
    pub fn namespace(&self) -> StringRef {
        StringRef(self.namespace)
    }
    pub fn file(&self) -> StringRef {
        StringRef(self.file)
    }
    pub fn module(&self) -> StringRef {
        StringRef(self.module)
    }
    pub fn source(&self) -> SourceSpan {
        self.source
    }
    pub fn superclass(&self) -> StringRef {
        StringRef(self.superclass)
    }
    pub fn interfaces(&self) -> StringRefList {
        StringRefList(self.interfaces.clone())
    }
    pub fn mixins(&self) -> StringRefList {
        StringRefList(self.mixins.clone())
    }
    pub fn explicit_dependencies(&self) -> StringRefList {
        StringRefList(self.explicit_dependencies.clone())
    }
    pub fn implicit_dependencies(&self) -> StringRefList {
        StringRefList(self.implicit_dependencies.clone())
    }
    pub fn method(&self) -> ObjectRef {
        ObjectRef(self.method)
    }
    pub fn types(&self) -> ObjectRef {
        ObjectRef(self.types)
    }
    pub fn parts(&self) -> ObjectRef {
        ObjectRef(self.parts)
    }
    pub fn constants(&self) -> ObjectRef {
        ObjectRef(self.constants)
    }
    pub fn members(&self) -> ObjectRef {
        ObjectRef(self.members)
    }
    pub fn properties(&self) -> ObjectRef {
        ObjectRef(self.properties)
    }
    pub fn position(&self) -> ObjectRef {
        ObjectRef(self.position)
    }
    pub fn responsibilities(&self) -> &[String] {
        &self.responsibilities
    }
    pub fn non_responsibilities(&self) -> &[String] {
        &self.non_responsibilities
    }
    pub fn features(&self) -> &[String] {
        &self.features
    }
    pub fn non_features(&self) -> &[String] {
        &self.non_features
    }
    pub fn invariants(&self) -> &[String] {
        &self.invariants
    }
    pub fn constraints(&self) -> &[String] {
        &self.constraints
    }
    pub fn design_principles(&self) -> &[String] {
        &self.design_principles
    }
    pub fn usage(&self) -> &TopicList {
        &self.usage
    }
    pub fn design_points(&self) -> &TopicList {
        &self.design_points
    }
}

impl TechnicalStruct {
    pub fn qname(&self) -> StringRef {
        StringRef(self.qname)
    }
    pub fn name(&self) -> StringRef {
        StringRef(self.name)
    }
    pub fn parent(&self) -> StringRef {
        StringRef(self.parent)
    }
    pub fn namespace(&self) -> StringRef {
        StringRef(self.namespace)
    }
    pub fn file(&self) -> StringRef {
        StringRef(self.file)
    }
    pub fn module(&self) -> StringRef {
        StringRef(self.module)
    }
    pub fn source(&self) -> SourceSpan {
        self.source
    }
    pub fn dependencies(&self) -> StringRefList {
        StringRefList(self.dependencies.clone())
    }
    pub fn method(&self) -> ObjectRef {
        ObjectRef(self.method)
    }
    pub fn types(&self) -> ObjectRef {
        ObjectRef(self.types)
    }
    pub fn constants(&self) -> ObjectRef {
        ObjectRef(self.constants)
    }
    pub fn members(&self) -> ObjectRef {
        ObjectRef(self.members)
    }
    pub fn position(&self) -> ObjectRef {
        ObjectRef(self.position)
    }
    pub fn invariants(&self) -> &[String] {
        &self.invariants
    }
}

impl TechnicalEnum {
    pub fn qname(&self) -> StringRef {
        StringRef(self.qname)
    }
    pub fn name(&self) -> StringRef {
        StringRef(self.name)
    }
    pub fn parent(&self) -> StringRef {
        StringRef(self.parent)
    }
    pub fn namespace(&self) -> StringRef {
        StringRef(self.namespace)
    }
    pub fn file(&self) -> StringRef {
        StringRef(self.file)
    }
    pub fn module(&self) -> StringRef {
        StringRef(self.module)
    }
    pub fn source(&self) -> SourceSpan {
        self.source
    }
    pub fn dependencies(&self) -> StringRefList {
        StringRefList(self.dependencies.clone())
    }
    pub fn values(&self) -> ObjectRef {
        ObjectRef(self.values)
    }
    pub fn position(&self) -> ObjectRef {
        ObjectRef(self.position)
    }
}

impl TechnicalInterface {
    pub fn qname(&self) -> StringRef {
        StringRef(self.qname)
    }
    pub fn name(&self) -> StringRef {
        StringRef(self.name)
    }
    pub fn parent(&self) -> StringRef {
        StringRef(self.parent)
    }
    pub fn namespace(&self) -> StringRef {
        StringRef(self.namespace)
    }
    pub fn file(&self) -> StringRef {
        StringRef(self.file)
    }
    pub fn module(&self) -> StringRef {
        StringRef(self.module)
    }
    pub fn source(&self) -> SourceSpan {
        self.source
    }
    pub fn extends(&self) -> StringRef {
        StringRef(self.extends)
    }
    pub fn dependencies(&self) -> StringRefList {
        StringRefList(self.dependencies.clone())
    }
    pub fn methods(&self) -> ObjectRef {
        ObjectRef(self.methods)
    }
    pub fn position(&self) -> ObjectRef {
        ObjectRef(self.position)
    }
    pub fn responsibilities(&self) -> &[String] {
        &self.responsibilities
    }
    pub fn non_responsibilities(&self) -> &[String] {
        &self.non_responsibilities
    }
    pub fn features(&self) -> &[String] {
        &self.features
    }
    pub fn non_features(&self) -> &[String] {
        &self.non_features
    }
    pub fn invariants(&self) -> &[String] {
        &self.invariants
    }
    pub fn usage(&self) -> &TopicList {
        &self.usage
    }
    pub fn design_points(&self) -> &TopicList {
        &self.design_points
    }
}

impl TechnicalMethod {
    pub fn qname(&self) -> StringRef {
        StringRef(self.qname)
    }
    pub fn name(&self) -> StringRef {
        StringRef(self.name)
    }
    pub fn parent(&self) -> StringRef {
        StringRef(self.parent)
    }
    pub fn source(&self) -> SourceSpan {
        self.source
    }
    pub fn is_static(&self) -> bool {
        self.is_static
    }
    pub fn is_async(&self) -> bool {
        self.is_async
    }
    pub fn is_abstract(&self) -> bool {
        self.is_abstract
    }
    pub fn is_const(&self) -> bool {
        self.is_const
    }
    pub fn overrides(&self) -> StringRef {
        StringRef(self.overrides)
    }
    pub fn explicit_dependencies(&self) -> StringRefList {
        StringRefList(self.explicit_dependencies.clone())
    }
    pub fn implicit_dependencies(&self) -> StringRefList {
        StringRefList(self.implicit_dependencies.clone())
    }
    pub fn position(&self) -> ObjectRef {
        ObjectRef(self.position)
    }
    pub fn arguments(&self) -> ObjectRef {
        ObjectRef(self.arguments)
    }
    pub fn return_value(&self) -> ObjectRef {
        ObjectRef(self.return_value)
    }
    pub fn usage(&self) -> &TopicList {
        &self.usage
    }
    pub fn design_points(&self) -> &TopicList {
        &self.design_points
    }
}

impl TechnicalFunction {
    pub fn qname(&self) -> StringRef {
        StringRef(self.qname)
    }
    pub fn name(&self) -> StringRef {
        StringRef(self.name)
    }
    pub fn parent(&self) -> StringRef {
        StringRef(self.parent)
    }
    pub fn namespace(&self) -> StringRef {
        StringRef(self.namespace)
    }
    pub fn file(&self) -> StringRef {
        StringRef(self.file)
    }
    pub fn module(&self) -> StringRef {
        StringRef(self.module)
    }
    pub fn source(&self) -> SourceSpan {
        self.source
    }
    pub fn is_async(&self) -> bool {
        self.is_async
    }
    pub fn explicit_dependencies(&self) -> StringRefList {
        StringRefList(self.explicit_dependencies.clone())
    }
    pub fn implicit_dependencies(&self) -> StringRefList {
        StringRefList(self.implicit_dependencies.clone())
    }
    pub fn position(&self) -> ObjectRef {
        ObjectRef(self.position)
    }
    pub fn arguments(&self) -> ObjectRef {
        ObjectRef(self.arguments)
    }
    pub fn return_value(&self) -> ObjectRef {
        ObjectRef(self.return_value)
    }
    pub fn usage(&self) -> &TopicList {
        &self.usage
    }
    pub fn design_points(&self) -> &TopicList {
        &self.design_points
    }
}

impl TechnicalMixin {
    pub fn qname(&self) -> StringRef {
        StringRef(self.qname)
    }
    pub fn name(&self) -> StringRef {
        StringRef(self.name)
    }
    pub fn parent(&self) -> StringRef {
        StringRef(self.parent)
    }
    pub fn namespace(&self) -> StringRef {
        StringRef(self.namespace)
    }
    pub fn file(&self) -> StringRef {
        StringRef(self.file)
    }
    pub fn module(&self) -> StringRef {
        StringRef(self.module)
    }
    pub fn source(&self) -> SourceSpan {
        self.source
    }
    pub fn on(&self) -> StringRefList {
        StringRefList(self.on.clone())
    }
    pub fn superclass(&self) -> StringRef {
        StringRef(self.superclass)
    }
    pub fn interfaces(&self) -> StringRefList {
        StringRefList(self.interfaces.clone())
    }
    pub fn mixins(&self) -> StringRefList {
        StringRefList(self.mixins.clone())
    }
    pub fn explicit_dependencies(&self) -> StringRefList {
        StringRefList(self.explicit_dependencies.clone())
    }
    pub fn implicit_dependencies(&self) -> StringRefList {
        StringRefList(self.implicit_dependencies.clone())
    }
    pub fn methods(&self) -> ObjectRef {
        ObjectRef(self.methods)
    }
    pub fn types(&self) -> ObjectRef {
        ObjectRef(self.types)
    }
    pub fn position(&self) -> ObjectRef {
        ObjectRef(self.position)
    }
    pub fn responsibilities(&self) -> &[String] {
        &self.responsibilities
    }
    pub fn non_responsibilities(&self) -> &[String] {
        &self.non_responsibilities
    }
    pub fn features(&self) -> &[String] {
        &self.features
    }
    pub fn non_features(&self) -> &[String] {
        &self.non_features
    }
    pub fn invariants(&self) -> &[String] {
        &self.invariants
    }
    pub fn usage(&self) -> &TopicList {
        &self.usage
    }
    pub fn design_points(&self) -> &TopicList {
        &self.design_points
    }
}

impl TechnicalPart {
    pub fn qname(&self) -> StringRef {
        StringRef(self.qname)
    }
    pub fn name(&self) -> StringRef {
        StringRef(self.name)
    }
    pub fn parent(&self) -> StringRef {
        StringRef(self.parent)
    }
    pub fn source(&self) -> SourceSpan {
        self.source
    }
    pub fn explicit_dependencies(&self) -> StringRefList {
        StringRefList(self.explicit_dependencies.clone())
    }
    pub fn implicit_dependencies(&self) -> StringRefList {
        StringRefList(self.implicit_dependencies.clone())
    }
    pub fn members(&self) -> ObjectRef {
        ObjectRef(self.members)
    }
    pub fn methods(&self) -> ObjectRef {
        ObjectRef(self.methods)
    }
    pub fn types(&self) -> ObjectRef {
        ObjectRef(self.types)
    }
}

impl TechnicalVariable {
    pub fn qname(&self) -> StringRef {
        StringRef(self.qname)
    }
    pub fn name(&self) -> StringRef {
        StringRef(self.name)
    }
    pub fn parent(&self) -> StringRef {
        StringRef(self.parent)
    }
    pub fn source(&self) -> SourceSpan {
        self.source
    }
    pub fn ty(&self) -> StringRef {
        StringRef(self.ty)
    }
    pub fn position(&self) -> ObjectRef {
        ObjectRef(self.position)
    }
}

impl TechnicalConstant {
    pub fn qname(&self) -> StringRef {
        StringRef(self.qname)
    }
    pub fn name(&self) -> StringRef {
        StringRef(self.name)
    }
    pub fn parent(&self) -> StringRef {
        StringRef(self.parent)
    }
    pub fn source(&self) -> SourceSpan {
        self.source
    }
    pub fn ty(&self) -> StringRef {
        StringRef(self.ty)
    }
    pub fn position(&self) -> ObjectRef {
        ObjectRef(self.position)
    }
}

impl TechnicalMember {
    pub fn qname(&self) -> StringRef {
        StringRef(self.qname)
    }
    pub fn name(&self) -> StringRef {
        StringRef(self.name)
    }
    pub fn parent(&self) -> StringRef {
        StringRef(self.parent)
    }
    pub fn source(&self) -> SourceSpan {
        self.source
    }
    pub fn ty(&self) -> StringRef {
        StringRef(self.ty)
    }
    pub fn is_static(&self) -> bool {
        self.is_static
    }
    pub fn is_const(&self) -> bool {
        self.is_const
    }
    pub fn position(&self) -> ObjectRef {
        ObjectRef(self.position)
    }
}

impl TechnicalProperty {
    pub fn qname(&self) -> StringRef {
        StringRef(self.qname)
    }
    pub fn name(&self) -> StringRef {
        StringRef(self.name)
    }
    pub fn parent(&self) -> StringRef {
        StringRef(self.parent)
    }
    pub fn ty(&self) -> StringRef {
        StringRef(self.ty)
    }
    pub fn getter(&self) -> SourceSpan {
        self.getter
    }
    pub fn setter(&self) -> SourceSpan {
        self.setter
    }
    pub fn position(&self) -> ObjectRef {
        ObjectRef(self.position)
    }
}

impl TechnicalEnumValue {
    pub fn qname(&self) -> StringRef {
        StringRef(self.qname)
    }
    pub fn name(&self) -> StringRef {
        StringRef(self.name)
    }
    pub fn parent(&self) -> StringRef {
        StringRef(self.parent)
    }
    pub fn source(&self) -> SourceSpan {
        self.source
    }
    pub fn position(&self) -> ObjectRef {
        ObjectRef(self.position)
    }
}

impl TechnicalArgument {
    pub fn qname(&self) -> StringRef {
        StringRef(self.qname)
    }
    pub fn name(&self) -> StringRef {
        StringRef(self.name)
    }
    pub fn parent(&self) -> StringRef {
        StringRef(self.parent)
    }
    pub fn source(&self) -> SourceSpan {
        self.source
    }
    pub fn ty(&self) -> StringRef {
        StringRef(self.ty)
    }
    pub fn position(&self) -> ObjectRef {
        ObjectRef(self.position)
    }
}

impl TechnicalReturnValue {
    pub fn qname(&self) -> StringRef {
        StringRef(self.qname)
    }
    pub fn name(&self) -> StringRef {
        StringRef(self.name)
    }
    pub fn parent(&self) -> StringRef {
        StringRef(self.parent)
    }
    pub fn source(&self) -> SourceSpan {
        self.source
    }
    pub fn ty(&self) -> StringRef {
        StringRef(self.ty)
    }
    pub fn position(&self) -> ObjectRef {
        ObjectRef(self.position)
    }
}

impl Root {
    pub fn qname(&self) -> StringRef {
        StringRef(self.qname)
    }
    pub fn name(&self) -> StringRef {
        StringRef(self.name)
    }
    pub fn source_commit(&self) -> GitCommit {
        self.source_commit
    }
    pub fn technical(&self) -> ObjectRef {
        ObjectRef(self.technical)
    }
    pub fn requirement(&self) -> ObjectRef {
        ObjectRef(self.requirement)
    }
    pub fn concept(&self) -> ObjectRef {
        ObjectRef(self.concept)
    }
    pub fn interaction(&self) -> ObjectRef {
        ObjectRef(self.interaction)
    }
}

impl ProjectRoot {
    pub fn qname(&self) -> StringRef {
        StringRef(self.qname)
    }
    pub fn name(&self) -> StringRef {
        StringRef(self.name)
    }
    pub fn parent(&self) -> StringRef {
        StringRef(self.parent)
    }
    pub fn document(&self) -> ObjectRef {
        ObjectRef(self.document)
    }
}

impl ProjectDocument {
    pub fn qname(&self) -> StringRef {
        StringRef(self.qname)
    }
    pub fn name(&self) -> StringRef {
        StringRef(self.name)
    }
    pub fn parent(&self) -> StringRef {
        StringRef(self.parent)
    }
    pub fn document(&self) -> ObjectRef {
        ObjectRef(self.document)
    }
}

impl ObjectList {
    pub fn qname(&self) -> StringRef {
        StringRef(self.qname)
    }
    pub fn name(&self) -> StringRef {
        StringRef(self.name)
    }
    pub fn parent(&self) -> StringRef {
        StringRef(self.parent)
    }
    pub fn items(&self) -> ObjectRefList {
        ObjectRefList(self.items.clone())
    }
}

impl DocumentText {
    pub fn qname(&self) -> StringRef {
        StringRef(self.qname)
    }
    pub fn name(&self) -> StringRef {
        StringRef(self.name)
    }
    pub fn parent(&self) -> StringRef {
        StringRef(self.parent)
    }
    pub fn content(&self) -> &str {
        &self.content
    }
}

impl DocumentList {
    pub fn qname(&self) -> StringRef {
        StringRef(self.qname)
    }
    pub fn name(&self) -> StringRef {
        StringRef(self.name)
    }
    pub fn parent(&self) -> StringRef {
        StringRef(self.parent)
    }
    pub fn items(&self) -> ObjectRefList {
        ObjectRefList(self.items.clone())
    }
}

impl DocumentParagraphList {
    pub fn qname(&self) -> StringRef {
        StringRef(self.qname)
    }
    pub fn name(&self) -> StringRef {
        StringRef(self.name)
    }
    pub fn parent(&self) -> StringRef {
        StringRef(self.parent)
    }
    pub fn items(&self) -> ObjectRefList {
        ObjectRefList(self.items.clone())
    }
}

impl DocumentTopic {
    pub fn qname(&self) -> StringRef {
        StringRef(self.qname)
    }
    pub fn name(&self) -> StringRef {
        StringRef(self.name)
    }
    pub fn parent(&self) -> StringRef {
        StringRef(self.parent)
    }
    pub fn title(&self) -> &str {
        &self.title
    }
    pub fn body(&self) -> ObjectRef {
        ObjectRef(self.body)
    }
}

impl DocumentCode {
    pub fn qname(&self) -> StringRef {
        StringRef(self.qname)
    }
    pub fn name(&self) -> StringRef {
        StringRef(self.name)
    }
    pub fn parent(&self) -> StringRef {
        StringRef(self.parent)
    }
    pub fn language(&self) -> &str {
        &self.language
    }
    pub fn source(&self) -> &str {
        &self.source
    }
}

impl DocumentMermaid {
    pub fn qname(&self) -> StringRef {
        StringRef(self.qname)
    }
    pub fn name(&self) -> StringRef {
        StringRef(self.name)
    }
    pub fn parent(&self) -> StringRef {
        StringRef(self.parent)
    }
    pub fn source(&self) -> &str {
        &self.source
    }
}

impl DocumentHtml {
    pub fn qname(&self) -> StringRef {
        StringRef(self.qname)
    }
    pub fn name(&self) -> StringRef {
        StringRef(self.name)
    }
    pub fn parent(&self) -> StringRef {
        StringRef(self.parent)
    }
    pub fn source(&self) -> &str {
        &self.source
    }
}

impl DocumentImage {
    pub fn qname(&self) -> StringRef {
        StringRef(self.qname)
    }
    pub fn name(&self) -> StringRef {
        StringRef(self.name)
    }
    pub fn parent(&self) -> StringRef {
        StringRef(self.parent)
    }
    pub fn media_type(&self) -> &str {
        &self.media_type
    }
    pub fn data(&self) -> &[u8] {
        &self.data
    }
}

impl Concept {
    pub fn qname(&self) -> StringRef {
        StringRef(self.qname)
    }
    pub fn name(&self) -> StringRef {
        StringRef(self.name)
    }
    pub fn parent(&self) -> StringRef {
        StringRef(self.parent)
    }
    pub fn display_name(&self) -> &str {
        &self.display_name
    }
    pub fn explanation(&self) -> &ParagraphList {
        &self.explanation
    }
}

impl RequirementUser {
    pub fn qname(&self) -> StringRef {
        StringRef(self.qname)
    }
    pub fn name(&self) -> StringRef {
        StringRef(self.name)
    }
    pub fn parent(&self) -> StringRef {
        StringRef(self.parent)
    }
    pub fn display_name(&self) -> &str {
        &self.display_name
    }
    pub fn age(&self) -> &str {
        &self.age
    }
    pub fn occupation(&self) -> &str {
        &self.occupation
    }
    pub fn situations(&self) -> &[String] {
        &self.situations
    }
    pub fn hobbies(&self) -> &[String] {
        &self.hobbies
    }
    pub fn needs(&self) -> &[String] {
        &self.needs
    }
    pub fn priority(&self) -> u8 {
        self.priority
    }
    pub fn stories(&self) -> StringRefList {
        StringRefList(self.stories.clone())
    }
}

impl RequirementStory {
    pub fn qname(&self) -> StringRef {
        StringRef(self.qname)
    }
    pub fn name(&self) -> StringRef {
        StringRef(self.name)
    }
    pub fn parent(&self) -> StringRef {
        StringRef(self.parent)
    }
    pub fn display_name(&self) -> &str {
        &self.display_name
    }
    pub fn protagonist(&self) -> StringRef {
        StringRef(self.protagonist)
    }
    pub fn supporters(&self) -> StringRefList {
        StringRefList(self.supporters.clone())
    }
    pub fn preconditions(&self) -> &[String] {
        &self.preconditions
    }
    pub fn frequency(&self) -> u8 {
        self.frequency
    }
    pub fn narrative(&self) -> ObjectRef {
        ObjectRef(self.narrative)
    }
    pub fn functions(&self) -> StringRefList {
        StringRefList(self.functions.clone())
    }
    pub fn requirement(&self) -> &[String] {
        &self.requirement
    }
}

impl RequirementSystem {
    pub fn qname(&self) -> StringRef {
        StringRef(self.qname)
    }
    pub fn name(&self) -> StringRef {
        StringRef(self.name)
    }
    pub fn parent(&self) -> StringRef {
        StringRef(self.parent)
    }
    pub fn display_name(&self) -> &str {
        &self.display_name
    }
    pub fn position(&self) -> ObjectRef {
        ObjectRef(self.position)
    }
    pub fn modules(&self) -> ObjectRef {
        ObjectRef(self.modules)
    }
    pub fn app_form(&self) -> ObjectRef {
        ObjectRef(self.app_form)
    }
    pub fn users(&self) -> StringRefList {
        StringRefList(self.users.clone())
    }
}

impl RequirementModule {
    pub fn qname(&self) -> StringRef {
        StringRef(self.qname)
    }
    pub fn name(&self) -> StringRef {
        StringRef(self.name)
    }
    pub fn parent(&self) -> StringRef {
        StringRef(self.parent)
    }
    pub fn display_name(&self) -> &str {
        &self.display_name
    }
    pub fn position(&self) -> ObjectRef {
        ObjectRef(self.position)
    }
    pub fn functions(&self) -> ObjectRef {
        ObjectRef(self.functions)
    }
}

impl RequirementFunction {
    pub fn qname(&self) -> StringRef {
        StringRef(self.qname)
    }
    pub fn name(&self) -> StringRef {
        StringRef(self.name)
    }
    pub fn parent(&self) -> StringRef {
        StringRef(self.parent)
    }
    pub fn display_name(&self) -> &str {
        &self.display_name
    }
    pub fn function_type(&self) -> u8 {
        self.function_type
    }
    pub fn position(&self) -> ObjectRef {
        ObjectRef(self.position)
    }
    pub fn preconditions(&self) -> &[String] {
        &self.preconditions
    }
    pub fn inputs(&self) -> &[String] {
        &self.inputs
    }
    pub fn outputs(&self) -> &[String] {
        &self.outputs
    }
    pub fn effects(&self) -> &[String] {
        &self.effects
    }
}

impl InteractionRoot {
    pub fn qname(&self) -> StringRef {
        StringRef(self.qname)
    }
    pub fn name(&self) -> StringRef {
        StringRef(self.name)
    }
    pub fn parent(&self) -> StringRef {
        StringRef(self.parent)
    }
    pub fn system(&self) -> ObjectRef {
        ObjectRef(self.system)
    }
    pub fn flow(&self) -> ObjectRef {
        ObjectRef(self.flow)
    }
}

impl InteractionSystemRoot {
    pub fn qname(&self) -> StringRef {
        StringRef(self.qname)
    }
    pub fn name(&self) -> StringRef {
        StringRef(self.name)
    }
    pub fn parent(&self) -> StringRef {
        StringRef(self.parent)
    }
    pub fn systems(&self) -> ObjectRefList {
        ObjectRefList(self.systems.clone())
    }
}

impl InteractionFlowRoot {
    pub fn qname(&self) -> StringRef {
        StringRef(self.qname)
    }
    pub fn name(&self) -> StringRef {
        StringRef(self.name)
    }
    pub fn parent(&self) -> StringRef {
        StringRef(self.parent)
    }
    pub fn directories(&self) -> ObjectRefList {
        ObjectRefList(self.directories.clone())
    }
    pub fn flows(&self) -> ObjectRefList {
        ObjectRefList(self.flows.clone())
    }
}

impl InteractionFlowDirectory {
    pub fn qname(&self) -> StringRef {
        StringRef(self.qname)
    }
    pub fn name(&self) -> StringRef {
        StringRef(self.name)
    }
    pub fn parent(&self) -> StringRef {
        StringRef(self.parent)
    }
    pub fn directories(&self) -> ObjectRefList {
        ObjectRefList(self.directories.clone())
    }
    pub fn flows(&self) -> ObjectRefList {
        ObjectRefList(self.flows.clone())
    }
}

impl InteractionSystem {
    pub fn qname(&self) -> StringRef {
        StringRef(self.qname)
    }
    pub fn name(&self) -> StringRef {
        StringRef(self.name)
    }
    pub fn parent(&self) -> StringRef {
        StringRef(self.parent)
    }
    pub fn requirement_system(&self) -> StringRef {
        StringRef(self.requirement_system)
    }
    pub fn medium(&self) -> u8 {
        self.medium
    }
    pub fn top_level(&self) -> ObjectRefList {
        ObjectRefList(self.top_level.clone())
    }
    pub fn entry(&self) -> StringRef {
        StringRef(self.entry)
    }
}

impl InteractionElement {
    pub fn qname(&self) -> StringRef {
        StringRef(self.common.qname)
    }
    pub fn name(&self) -> StringRef {
        StringRef(self.common.name)
    }
    pub fn parent(&self) -> StringRef {
        StringRef(self.common.parent)
    }
    pub fn kind(&self) -> InteractionElementKind {
        self.data.kind()
    }
    pub fn kind_str(&self) -> &'static str {
        self.kind().as_str()
    }
    pub fn display_name(&self) -> &str {
        &self.common.display_name
    }
    pub fn position(&self) -> &str {
        &self.common.position
    }
    pub fn notes(&self) -> &[String] {
        &self.common.notes
    }
    pub fn children(&self) -> ObjectRefList {
        ObjectRefList(self.common.children.clone())
    }
    pub fn ui_mockups(&self) -> &TopicList {
        &self.common.ui_mockups
    }
    pub fn element_data(&self) -> &InteractionElementData {
        &self.data
    }
    pub fn properties_json(&self) -> String {
        self.data.to_json()
    }
}

impl InteractionFlow {
    pub fn qname(&self) -> StringRef {
        StringRef(self.qname)
    }
    pub fn name(&self) -> StringRef {
        StringRef(self.name)
    }
    pub fn parent(&self) -> StringRef {
        StringRef(self.parent)
    }
    pub fn function(&self) -> StringRef {
        StringRef(self.function)
    }
    pub fn elements(&self) -> ObjectRefList {
        ObjectRefList(self.elements.clone())
    }
    pub fn description(&self) -> &str {
        &self.description
    }
}
