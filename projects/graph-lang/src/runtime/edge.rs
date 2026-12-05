use super::context::Context;
use super::typed_value::{NodeError, NodeId, TypedValue};
use crate::convert;
use serde_json::json;
use template_core::{Condition, Scope};

#[derive(Debug, Clone)]
pub enum Target {
    Node(NodeId),
    Exit,
}

#[derive(Debug, Clone)]
pub struct Edge {
    pub from: NodeId,
    pub to: Target,
    pub condition: Option<Condition>,
}

impl Edge {
    pub fn matches(&self, output: &TypedValue, ctx: &Context) -> Result<bool, NodeError> {
        let Some(condition) = &self.condition else {
            return Ok(true);
        };

        let output_value = convert::to_data(&output.value).map_err(NodeError::Other)?;
        let context_value = convert::to_data(&json!({
            "task": ctx.task,
            "state": ctx.state,
        }))
        .map_err(NodeError::Other)?;

        let mut scope = Scope::new();
        scope.set_root("output", output_value);
        scope.set_root("ctx", context_value);

        condition
            .eval(&scope)
            .map_err(|error| NodeError::Condition(error.to_string()))
    }
}
