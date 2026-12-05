//! A small, code-first graph runtime for deterministic node execution.
//!
//! A [`Graph`] is assembled from [`Node`] implementations and [`Edge`]
//! bindings. Node implementations decide which local [`TransitionIndex`] to
//! follow; the graph decides which node that index points to.
//!
//! Graph definitions are code, not serializable data. Conditions and node
//! behavior live in Rust, so a run must be replayed with the same code version.
//!
//! [`Graph::builder`] validates the assembly before returning a graph:
//! entry/exits, duplicate nodes, node names that collide with exits, duplicate
//! or out-of-range edges, missing targets, unreachable nodes/exits, and exits
//! with outgoing edges.
//!
//! Node input and output are JSON values. Fixed nodes stay deterministic and do
//! not write [`History`]. The LLM node adapter owns the conversation history:
//! it renders the node's user prompt from context variables and the previous
//! node's JSON, records assistant tool calls and tool results, records the final
//! reply, and parses that reply as JSON to produce the node output. Raw input
//! JSON is not appended to the user message; templates use `{{input}}` or
//! `{{input.field}}` when they need it.
//!
//! Variables are addressed as `<name>` / `<name>.<field>`. Local variables and
//! external [`VariableSource`] implementations are all resolved through
//! [`Context`]. Prompt templates use the same paths inside `{{...}}`; `input`
//! is the one reserved root for the previous node's JSON.

mod agent;
mod context;
mod dsml;
mod graph;
mod graph_node;
mod id;
mod llm;
mod message;
mod node;
mod openai;
pub mod retry;
mod scripted;
mod template;
mod tool;
mod variable;

pub use agent::{Agent, AgentOutput};
pub use context::{Context, ContextError, History};
pub use graph::{DEFAULT_MAX_STEPS, Edge, Graph, GraphBuilder, GraphError, GraphOutput};
pub use graph_node::GraphNode;
pub use id::{NodeId, TransitionIndex};
pub(crate) use llm::LlmNodeAdapter;
pub use llm::{
    DEFAULT_MAX_TOOL_ROUNDS, LlmConfig, LlmNode, LlmParams, LlmRequest, LlmResponse, LlmRuntime,
    ModelError, ModelGateway, ModelProfileRef, SkillError, SkillRegistry,
};
pub use message::{LlmImage, LlmMessage, LlmRole, LlmToolCall, Usage};
pub use node::{Node, NodeError};
pub use openai::{
    OpenAiCompatibleConfig, OpenAiCompatibleModel, ProviderProfile, context_window_for_model,
};
pub use scripted::{MAX_RECORDED_REQUESTS, ScriptedModel};
pub use template::{PromptTemplate, TemplateError};
pub use tool::{
    RegistryError, Tool, ToolContext, ToolDefinition, ToolError, ToolImage, ToolOutput,
    ToolRegistry, codes,
};
pub use variable::{MapSource, VariableError, VariablePath, VariableSource};
