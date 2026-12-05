use super::context::Context;
use super::edge::{Edge, Target};
use super::node::Node;
use super::typed_value::{NodeError, NodeId, TypedValue};
use crate::schema::{SchemaDef, SchemaId};
use std::collections::HashMap;
use std::rc::Rc;

pub struct Graph {
    pub entry: NodeId,
    pub exit_schema: SchemaId,
    pub capsules: Vec<crate::def::CapsuleKind>,
    pub nodes: HashMap<NodeId, Rc<dyn Node>>,
    pub edges: HashMap<NodeId, Vec<Edge>>,
    pub schemas: Rc<HashMap<SchemaId, SchemaDef>>,
}

impl Graph {
    pub fn context(&self) -> Context {
        Context::new(self.schemas.clone())
    }

    pub fn capsules(&self) -> &[crate::def::CapsuleKind] {
        &self.capsules
    }

    pub async fn run(&self, ctx: &mut Context, input: TypedValue) -> Result<TypedValue, NodeError> {
        let mut current = self.entry.clone();
        let entry_node = self
            .nodes
            .get(&current)
            .ok_or_else(|| NodeError::Other(format!("unknown entry node `{current}`")))?;

        let matched = ctx
            .match_input(entry_node.input_schemas(), &input.value)
            .ok_or_else(|| NodeError::NoMatchingInput(current.clone()))?;

        let mut input = TypedValue {
            schema: matched,
            value: input.value,
        };
        let mut steps = 0usize;

        loop {
            let node = self
                .nodes
                .get(&current)
                .ok_or_else(|| NodeError::Other(format!("unknown node `{current}`")))?;

            ctx.current_node = Some(current.clone());
            let output = node.run(ctx, input).await?;
            ctx.validate(node.output_schema(), &output.value)?;

            let edges = self
                .edges
                .get(&current)
                .ok_or_else(|| NodeError::NoMatchingEdge(current.clone()))?;

            let mut selected = None;

            for edge in edges {
                if edge.matches(&output, ctx)? {
                    selected = Some(edge);
                    break;
                }
            }

            let edge = selected.ok_or_else(|| NodeError::NoMatchingEdge(current.clone()))?;

            match &edge.to {
                Target::Exit => {
                    ctx.validate(&self.exit_schema, &output.value)?;

                    return Ok(TypedValue {
                        schema: self.exit_schema.clone(),
                        value: output.value,
                    });
                }
                Target::Node(next) => {
                    let next_node = self
                        .nodes
                        .get(next)
                        .ok_or_else(|| NodeError::Other(format!("unknown target node `{next}`")))?;

                    let matched = ctx
                        .match_input(next_node.input_schemas(), &output.value)
                        .ok_or_else(|| NodeError::NoMatchingInput(next.clone()))?;

                    input = TypedValue {
                        schema: matched,
                        value: output.value,
                    };
                    current = next.clone();
                }
            }

            steps += 1;

            if steps > ctx.max_steps {
                return Err(NodeError::StepLimitExceeded);
            }
        }
    }
}
