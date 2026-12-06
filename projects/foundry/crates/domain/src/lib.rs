//! Domain model for Foundry.
//!
//! The domain may use I/O, async runtimes, or web frameworks when a rule needs
//! them. Prefer small, testable interfaces so the rule remains covered without
//! requiring a live database or network.

pub mod account;
pub mod actor;
pub mod agent;
pub mod arche;
pub mod code_comment;
pub mod event;
pub mod file_quality;
pub mod git_merge_request;
pub mod issue;
pub mod project;
pub mod quality;
pub mod state_machine;
pub mod task;
pub mod task_relation;
pub mod trigger;
pub mod workflow;

pub use account::*;
pub use actor::Actor;
pub use agent::*;
pub use arche::*;
pub use code_comment::*;
pub use event::*;
pub use file_quality::*;
pub use git_merge_request::*;
pub use issue::*;
pub use project::*;
pub use quality::*;
pub use state_machine::*;
pub use task::*;
pub use task_relation::*;
pub use trigger::*;
pub use workflow::*;
