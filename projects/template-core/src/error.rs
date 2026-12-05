//! The errors a caller of this crate matches on.
//!
//! Parsing and evaluation both answer [`TemplateError`]: a caller that renders a prompt
//! file decides from the variant whether the file is malformed (`UnclosedVariable`,
//! `EmptyVariable`, `Parse`), addresses something that is not there (`UnknownVariable`,
//! `MissingField`, ...), or asks for a value the template language cannot produce
//! (`TypeMismatch`, `Precision`, `TooDeep`).

use data_core::ValueError;

#[derive(Debug, thiserror::Error)]
pub enum TemplateError {
    #[error("unclosed variable starting at byte {0}")]
    UnclosedVariable(usize),

    #[error("empty variable")]
    EmptyVariable,

    /// `position` is a byte offset into the template text, the same coordinate
    /// `UnclosedVariable` uses, so a caller can map it straight onto the file it read.
    #[error("parse error at byte {position}: {message}")]
    Parse { position: usize, message: String },

    #[error("missing variable: {0}")]
    MissingVariable(String),

    #[error("missing field: {0}")]
    MissingField(String),

    #[error("array index out of bounds: {0}")]
    IndexOutOfBounds(usize),

    #[error("type error: {0}")]
    Type(String),

    #[error("evaluation error: {0}")]
    Evaluation(String),

    #[error("number cannot be represented exactly: {0}")]
    Precision(String),

    #[error("expression nesting deeper than {0}")]
    TooDeep(usize),

    #[error(transparent)]
    Data(#[from] ValueError),
}
