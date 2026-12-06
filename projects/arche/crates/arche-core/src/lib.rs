//! Arche's storage and engine library: the record format, the stores that hold it, the
//! domain objects it stores, and the directory lifecycle that fills a repository.
//!
//! A repository is a directory of records - objects, symbols and commits - plus the tables
//! and refs that name them. Every read and write of those records lives in this crate; the
//! CLI and the server are the composition roots around it and add no format of their own.
//!
//! The public modules are laid out by what they own:
//!
//! - `codec`, `data` and `object::io`: the record format - the byte-level reader and writer
//!   (`codec`), the typed traits a store hands to a codec (`data`), and the object records
//!   themselves (`object::io`, with its version and legacy read paths);
//! - `hash` and `commit`: the newtypes that name records, and the commit record that ties a
//!   snapshot of the object tables to its parent;
//! - `store` and `pack`: the two places records are kept - loose files and packs - and what
//!   moves a record set between them;
//! - `snapshot`, `listing`, `refs`, `protocol`, `ancestry` and `records`: the tables, refs
//!   and walks that name and account for records;
//! - `object`, `object::property` and `requirement_check`: the domain objects, their
//!   properties, and the checks their ids and references pass;
//! - `symbol` and `source`: the symbol records (`SymbolStore`), and the source paths and
//!   spans the objects carry;
//! - `comment`: the review comment records and the stores that write and reconcile them;
//! - `util`: the locks, leases and atomic writes everything else is built on;
//! - `frequency`, `function_type` and `priority`: the level tables shared by the objects
//!   that carry them.
//!
//! `lifecycle` is an internal module too: the crate root re-exports the little of it that is
//! public ([`CloneLease`], [`is_unfinished_initialisation`],
//! [`take_back_a_build_nobody_is_using`]), and `arche_core::lifecycle` itself is not part of
//! the public surface. `levels`, `maintenance`, `race` and the `*_tests` modules are
//! internals of this crate as well. `object::repo` keeps a private `source_git` submodule -
//! the read-only Git checkout a repository can follow, kept there because it writes objects
//! through the store - which is internal for the same reason.

pub mod ancestry;
pub mod codec;
pub mod comment;
pub mod commit;
pub mod data;
pub mod frequency;
pub mod function_type;
pub mod hash;
mod levels;
pub(crate) mod lifecycle;
#[cfg(test)]
pub(crate) mod lifecycle_tests;
pub mod listing;
pub(crate) mod maintenance;
pub mod object;
pub mod pack;
pub mod priority;
pub mod protocol;
#[cfg(test)]
pub(crate) mod race;
pub mod records;
pub mod refs;
pub mod requirement_check;
pub mod snapshot;
pub mod source;
pub mod store;
pub mod symbol;
pub mod util;

pub use comment::{Comment, CommentFilter, CommentStore};
pub use commit::Commit;
pub use data::{InputObject, OutputObject};
pub use frequency::{
    FREQUENCY_LEVELS, frequency_display, frequency_label, frequency_slug, parse_frequency,
};
pub use function_type::{
    FUNCTION_TYPES, function_type_display, function_type_label, function_type_slug,
    parse_function_type,
};
pub use hash::{CommitHash, GitCommit, Hash32, ObjectHash, SymbolHash};
pub use io::ObjectCodec;
pub use lifecycle::{CloneLease, is_unfinished_initialisation, take_back_a_build_nobody_is_using};
pub use object::{
    Concept, ConceptDirectory, DocumentCode, DocumentHtml, DocumentImage, DocumentList,
    DocumentMermaid, DocumentParagraphList, DocumentText, DocumentTopic, Object, ObjectKind,
    ObjectList, RequirementFunction, RequirementModule, RequirementRoot, RequirementStory,
    RequirementSystem, RequirementUser, Root, TechnicalDirectory, TechnicalFile, TechnicalModule,
    TechnicalRoot, TechnicalSystem,
};
pub use object::{construct, io, property, repo};
pub use priority::{
    PRIORITY_LEVELS, parse_priority, priority_display, priority_label, priority_slug,
};
pub use property::{PropertyAccess, PropertyError, PropertySpec, PropertyValue, ValueKind};
pub use protocol::{
    decode_query_value, encode_query_value, read_ref_file, read_ref_file_if_present, record_files,
    valid_record_path, valid_ref_name, validate_branch_name, write_ref_file,
};
pub use refs::{ObjectRef, ObjectRefList, StringRef, StringRefList};
pub use repo::{AlreadyExists, Collected, DocFieldKind, NoSuchRepository, Repository};
pub use source::{SourcePath, SourceSpan};
pub use store::{LooseObjectStore, Store};
