//! The workflow script language, split by the stage of the pipeline a rule belongs to.
//!
//! One lexer and expression grammar serve two modes: statement programs for
//! `action`, and boolean expressions for transition `on`.
//!
//! The stages are separate modules because they change for different reasons and are consumed by
//! different callers, even though they share the tree in `ast`:
//!
//! - `syntax`: what a stage variable holds, what a script may read from its trigger, what
//!   compiling one returns. This is the surface callers outside `script` name.
//! - `lexer`: source text to tokens.
//! - `ast`: the syntax tree.
//! - `parser`: tokens to `ast`, with the recursion budget that keeps building it stack-safe.
//! - `limits`: the resource bounds and the one check that turns "it parses" into "walking it is
//!   bounded".
//! - `compile`: tree + scope to a compiled program (variables, types, roles, workflows).
//! - `eval`: compiled program + task snapshot to values, issues, and child counts.
//! - `count`: which children a `count_*` call counts.
//!
//! Every stage is a private module: only the language surface and the compile/run entries are
//! re-exported here, so a stage can be reshaped without widening the crate's public API.

mod ast;
mod compile;
mod count;
mod eval;
mod lexer;
mod limits;
mod parser;
mod syntax;

pub use compile::{compile_action, compile_condition};
pub use eval::{
    EventData, RuntimeContext, RuntimeError, default_variables, eval_condition, run_action,
};
pub use limits::{MAX_DEPTH, MAX_SOURCE_BYTES, MAX_STATEMENTS};
pub use syntax::{
    CompiledAction, CompiledExpression, EventAccess, EventFieldSet, RESERVED, ScriptIssue,
    ScriptScope, VarType, VariableValue, is_reserved,
};
