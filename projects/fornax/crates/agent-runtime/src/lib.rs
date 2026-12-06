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
pub mod system_tool;
pub mod tool;
pub mod tool_shell;

#[cfg(test)]
mod test_http;

pub use code_tool::CodeTool;
pub use context::{ContextBundle, ContextItem};
pub use error::RunError;
pub use fornax::{FornaxClient, FornaxError};
pub use fornax_issue::{
    DevelopmentPoolBatchTool, IssueCommentTool, IssueCreateTool, IssueGetTool, IssueListTool,
    IssueTransitionTool, IssueTriageBatchTool, IssueTriageResultTool, TaskLinksListTool,
};
pub use fornax_merge_request::MergeRequestTool;
pub use fornax_project::ProjectTool;
pub use fornax_task_tools::{
    TaskAddLinkTool, TaskAllowedOperationsTool, TaskAssignAgentTool, TaskBindActorTool,
    TaskChildrenTool, TaskCommentTool, TaskCreateFollowUpTool, TaskGetTool, TaskHistoryTool,
    TaskOperationTool, TaskSpawnChildrenTool, TaskStartTool, TaskTool, TasksListTool,
    TasksReadyListTool,
};
pub use git_merge_request::GitMergeRequestTool;
pub use image::ReadImageTool;
pub use runtime::{AgentRunRequest, AgentRuntime, RunResult, graph_file_for_role};
pub use shell::{Shell, ShellInput, ShellOutput, ShellTool};
pub use skills::{Skill, SkillError};
pub use system_tool::SystemTool;
pub use tool::{
    RegistryError, Tool, ToolContext, ToolDefinition, ToolError, ToolImage, ToolOutput,
    ToolRegistry, ToolSpec,
};
