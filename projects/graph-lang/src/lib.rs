//! The Foundry graph language: schemas, definitions, loading, and runtime.

pub mod convert;
pub mod def;
pub mod llm;
pub mod loader;
pub mod runtime;
pub mod schema;

pub use runtime::Agent;
pub use template_core::{Condition, Scope, Template, ValueExpr};
