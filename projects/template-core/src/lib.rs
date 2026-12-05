//! `{{ expression }}` templates over [`data_core::Value`].
//!
//! Four units, each with its own reason to change: the template text and what it
//! renders to ([`template`]), the expression syntax and the parser that builds it
//! ([`expr`]), what an expression means ([`eval`]), and the errors a caller matches on
//! ([`error`]). The one bound both evaluating and parsing count against lives here,
//! because it is the crate's contract rather than either half's:
//!
//! `MAX_DEPTH` is checked while parsing and again while evaluating, so a hand-built or
//! deeply chained expression can never recurse until the process stack overflows (an
//! overflow aborts the process; it is not catchable as [`TemplateError`]).

mod error;
mod eval;
mod expr;
mod template;

pub mod condition;
pub mod path;
pub mod scope;
pub mod value_template;

pub use condition::Condition;
pub use error::TemplateError;
pub use path::{Path, Segment};
pub use scope::Scope;
pub use template::{Template, VariableSet};
pub use value_template::{StringPart, StringTemplate, ValueExpr};

/// Maximum expression nesting. Parsing enforces it while building the AST and evaluation
/// enforces it again so a deep expression cannot reach the stack.
const MAX_DEPTH: usize = 128;
