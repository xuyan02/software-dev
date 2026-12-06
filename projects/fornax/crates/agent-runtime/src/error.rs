//! Runtime errors.

#[derive(Debug, thiserror::Error)]
pub enum RunError {
    #[error("agent graph error: {0}")]
    Graph(String),
}
