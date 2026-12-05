use crate::schema::SchemaId;
use serde_json::Value;

pub type NodeId = String;

#[derive(Debug, Clone)]
pub struct TypedValue {
    pub schema: SchemaId,
    pub value: Value,
}

#[derive(Debug, thiserror::Error)]
pub enum NodeError {
    #[error("unknown schema `{0}`")]
    UnknownSchema(SchemaId),

    #[error("value does not match schema `{schema}`: {message}")]
    InvalidOutput { schema: SchemaId, message: String },

    #[error("no input schema of node `{0}` accepts the value")]
    NoMatchingInput(NodeId),

    #[error("no outgoing edge matched at node `{0}`")]
    NoMatchingEdge(NodeId),

    #[error("step limit exceeded")]
    StepLimitExceeded,

    #[error("llm error: {0}")]
    Llm(String),

    #[error("lua error: {0}")]
    Lua(String),

    #[error("condition error: {0}")]
    Condition(String),

    #[error("{0}")]
    Other(String),
}
