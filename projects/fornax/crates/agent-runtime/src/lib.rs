#![recursion_limit = "512"]

//! Fornax's agent runtime for the current workflow set.
//!
//! Graph execution, model messages and the tool loop belong to graph-lang.
//! Fornax owns the agent definitions, prompts and business tools.

pub mod code_tool;
pub mod context;
pub mod error;
pub mod fornax;
pub mod fornax_issue;
pub mod fornax_merge_request;
pub mod fornax_project;
pub mod fornax_task_tools;
pub mod git_merge_request;
pub mod graph_runtime;
pub mod image;
pub mod runtime;
pub mod shell;
pub mod skills;
pub mod tool;
pub mod tool_shell;

#[cfg(test)]
mod test_http;

pub use code_tool::CodeTool;
pub use context::*;
pub use error::*;
pub use fornax::*;
pub use fornax_issue::*;
pub use fornax_merge_request::*;
pub use fornax_project::*;
pub use fornax_task_tools::*;
pub use git_merge_request::*;
pub use image::*;
pub use runtime::*;
pub use shell::*;
pub use skills::*;
pub use tool::*;
pub use tool_shell::*;
