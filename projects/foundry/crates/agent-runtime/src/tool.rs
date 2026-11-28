//! Foundry tool-facing re-exports.
//!
//! The tool contract belongs to graph-agent. Foundry only implements that
//! contract and registers its tools.

pub use graph_agent::ToolDefinition as ToolSpec;
pub use graph_agent::{
    Tool, ToolContext, ToolDefinition, ToolError, ToolImage, ToolOutput, ToolRegistry,
};
