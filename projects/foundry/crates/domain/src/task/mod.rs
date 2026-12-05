//! Task aggregate, workflow runtime, and declarative built-in workflows.
//!
//! `model` holds persistence and view types. `definition` holds the AST,
//! validator, interpreter and embedded built-in definitions. `runtime` applies
//! one event to one aggregate and returns a mutation; it may perform I/O when
//! the rule requires it.

pub mod definition;
mod model;
mod runtime;
pub mod script;
pub mod workflow;

#[cfg(test)]
mod tests;

pub use definition::*;
pub use model::*;
pub use runtime::*;
pub use workflow::*;
