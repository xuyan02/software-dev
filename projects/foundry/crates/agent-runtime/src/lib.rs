#![recursion_limit = "512"]

//! Foundry's agent runtime for the current workflow set.
//!
//! Graph execution, model messages and the tool loop belong to graph-lang.
//! Foundry owns the agent definitions, prompts and business tools.

pub mod code_tool;
pub mod context;
pub mod error;
pub mod foundry;
pub mod foundry_issue;
pub mod foundry_merge_request;
pub mod foundry_project;
pub mod foundry_task_tools;
pub mod git_merge_request;
pub mod graph_runtime;
pub mod image;
pub mod runtime;
pub mod shell;
pub mod skills;
pub mod system_tool;
pub mod tool;
pub mod tool_shell;

#[cfg(test)]
mod test_http;

pub use code_tool::CodeTool;
pub use context::*;
pub use error::*;
pub use foundry::*;
pub use foundry_issue::*;
pub use foundry_merge_request::*;
pub use foundry_project::*;
pub use foundry_task_tools::*;
pub use git_merge_request::*;
pub use image::*;
pub use runtime::*;
pub use shell::*;
pub use skills::*;
pub use system_tool::SystemTool;
pub use tool::*;
pub use tool_shell::*;
