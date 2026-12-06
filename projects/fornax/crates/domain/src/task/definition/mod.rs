//! Declarative workflow definitions.
//!
//! The AST is the single source of truth; stages, transitions and actions are
//! data interpreted by [`DefinitionWorkflow`]. [`validate`] runs before publish
//! and is the only place that resolves workflow references (it receives the
//! live catalog). The runtime keeps the defensive checks it can answer from the
//! task itself; it compiles scripts without a catalog, so a reference to a
//! workflow id that was removed after publish counts as 0 children and fails
//! when the child is created rather than failing to compile
//! (`interpreter::references_are_not_checked`).

mod ast;
mod builtin;
pub mod dsl;
pub mod files;
mod interpreter;
mod lua;
mod reviews;
mod title;
pub mod validate;

pub use ast::*;
pub use builtin::*;
pub use interpreter::*;
pub use title::*;
pub use validate::{
    MAX_AST_BYTES, MAX_DESCRIPTION_LEN, MAX_DISPLAY_NAME_LEN, MAX_ROLES, MAX_STAGES,
    MAX_TRANSITIONS, Validation, ValidationIssue, validate,
};
