//! Where an object comes from in the source tree: the file, and the span inside it.
//!
//! Both types are plain records: they hold symbols, not strings, so a record can name a
//! source file without repeating its path ([`SourcePath::path`] is the interned symbol of
//! the repository-relative git path) and nothing here resolves anything. The repository's
//! symbol table turns a symbol back into the path text.

use crate::hash::SymbolHash;

/// The source file an object was read from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SourcePath {
    /// The interned symbol of the file's repository-relative path (the git path, such as
    /// `src/main.rs`). Zero means the object names no file.
    pub path: SymbolHash,
}

/// A position range inside a [`SourcePath`].
///
/// The CLI prints it as `path:start-end`. Both positions are zero when the record carries
/// no position - which is what a source sync writes today - and nothing in the record
/// format gives them a unit beyond "a position in that file".
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SourceSpan {
    /// The file the span is in; zero means no file and no span.
    pub path: SymbolHash,
    /// The first position of the range, as the record carries it (0 when unset).
    pub start: u32,
    /// The position the range ends at, as the record carries it (0 when unset).
    pub end: u32,
}
