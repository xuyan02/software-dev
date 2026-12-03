//! A node that runs another graph.
//!
//! The input is passed unchanged to the child graph's entry node. The output is
//! a tagged result:
//!
//! ```json
//! {"result": "<child exit id>", "data": <child exit input>}
//! ```
//!
//! `data` is the value that reached the child graph's virtual exit, which is
//! the output of the node immediately before that exit.

use crate::{Context, Graph, GraphError, Node, NodeError, NodeId, TransitionIndex};
use async_trait::async_trait;
use serde_json::{Value, json};
use std::sync::Arc;

/// A fixed node that executes a child graph.
///
/// Local transition `i` corresponds to exit `i` in [`Graph::exits`] order
/// (ascending [`NodeId`] order). The parent graph should bind each transition
/// to the node that handles that child result.
pub struct GraphNode {
    graph: Arc<Graph>,
    exits: Vec<NodeId>,
    failure_exit: Option<NodeId>,
}

impl GraphNode {
    /// Wrap a graph. Accepts either a [`Graph`] or an [`Arc<Graph>`].
    pub fn new(graph: impl Into<Arc<Graph>>) -> Self {
        Self::from_parts(graph.into(), None)
    }

    /// Wrap a graph and route child execution errors to `failure_exit`.
    ///
    /// The error is returned as:
    ///
    /// ```json
    /// {"result": "<failure_exit>", "data": {"error": "..."}}
    /// ```
    pub fn with_failure_exit(
        graph: impl Into<Arc<Graph>>,
        failure_exit: impl Into<NodeId>,
    ) -> Result<Self, GraphError> {
        let graph = graph.into();
        let failure_exit = failure_exit.into();
        if !graph.exits().any(|exit| exit == &failure_exit) {
            return Err(GraphError::UnknownExit(failure_exit));
        }
        Ok(Self::from_parts(graph, Some(failure_exit)))
    }

    fn from_parts(graph: Arc<Graph>, failure_exit: Option<NodeId>) -> Self {
        let exits = graph.exits().cloned().collect();
        Self {
            graph,
            exits,
            failure_exit,
        }
    }

    /// Child exits in local transition order.
    pub fn exits(&self) -> &[NodeId] {
        &self.exits
    }
}

#[async_trait]
impl Node for GraphNode {
    async fn run(&self, input: Value, ctx: &mut Context) -> Result<Value, NodeError> {
        // The child graph rewrites the shared `current_node` marker. Restore the
        // parent's marker before returning so `Context::current_llm_config`
        // keeps describing the node the parent graph is actually running.
        let parent_node = ctx.current_node().cloned();
        let result = self.graph.run(ctx, input).await;
        ctx.restore_current_node(parent_node);
        let output = match result {
            Ok(output) => output,
            Err(error) => {
                if let Some(failure_exit) = &self.failure_exit {
                    return Ok(json!({
                        "result": failure_exit.as_str(),
                        "data": {"error": format!("graph {}: {error}", self.graph.id())},
                    }));
                }
                return Err(NodeError::failed(format!(
                    "graph {}: {error}",
                    self.graph.id()
                )));
            }
        };
        Ok(json!({
            "result": output.exit.as_str(),
            "data": output.output,
        }))
    }

    fn to(&self, output: &Value, _ctx: &Context) -> Result<TransitionIndex, NodeError> {
        let result = output
            .get("result")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                NodeError::failed("graph node output is missing string field `result`")
            })?;
        let index = self.exits.iter().position(|exit| exit.as_str() == result);
        index.map(TransitionIndex).ok_or_else(|| {
            NodeError::failed(format!("graph node returned unknown result `{result}`"))
        })
    }

    fn transition_count(&self) -> usize {
        self.exits.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Node, TransitionIndex};
    use async_trait::async_trait;
    use serde_json::json;

    struct SwitchNode;

    #[async_trait]
    impl Node for SwitchNode {
        async fn run(&self, input: Value, _ctx: &mut Context) -> Result<Value, NodeError> {
            Ok(input)
        }

        fn to(&self, output: &Value, _ctx: &Context) -> Result<TransitionIndex, NodeError> {
            let failed = output.get("fail").and_then(Value::as_bool).unwrap_or(false);
            Ok(TransitionIndex(if failed { 1 } else { 0 }))
        }

        fn transition_count(&self) -> usize {
            2
        }
    }

    struct FailingNode;

    #[async_trait]
    impl Node for FailingNode {
        async fn run(&self, _input: Value, _ctx: &mut Context) -> Result<Value, NodeError> {
            Err(NodeError::failed("child failed"))
        }

        fn to(&self, _output: &Value, _ctx: &Context) -> Result<TransitionIndex, NodeError> {
            Ok(TransitionIndex(0))
        }

        fn transition_count(&self) -> usize {
            1
        }
    }

    fn child_graph() -> Graph {
        Graph::builder("child")
            .entry("switch")
            .exit("done")
            .exit("failed")
            .node("switch", SwitchNode)
            .edge("switch", 0, "done")
            .edge("switch", 1, "failed")
            .build()
            .unwrap()
    }

    fn failing_graph() -> Graph {
        Graph::builder("failing")
            .entry("fail")
            .exit("failed")
            .node("fail", FailingNode)
            .edge("fail", 0, "failed")
            .build()
            .unwrap()
    }

    #[tokio::test]
    async fn returns_the_exit_and_the_value_that_reached_it() {
        let node = GraphNode::new(child_graph());
        let mut ctx = Context::new();

        let output = node.run(json!({"fail": false}), &mut ctx).await.unwrap();

        assert_eq!(output, json!({"result": "done", "data": {"fail": false}}));
        assert_eq!(node.to(&output, &ctx).unwrap(), TransitionIndex(0));
        assert_eq!(node.transition_count(), 2);
        assert_eq!(
            node.exits().iter().map(NodeId::as_str).collect::<Vec<_>>(),
            vec!["done", "failed"]
        );
    }

    #[tokio::test]
    async fn maps_the_failed_exit_to_the_second_transition() {
        let node = GraphNode::new(child_graph());
        let mut ctx = Context::new();

        let output = node.run(json!({"fail": true}), &mut ctx).await.unwrap();

        assert_eq!(output, json!({"result": "failed", "data": {"fail": true}}));
        assert_eq!(node.to(&output, &ctx).unwrap(), TransitionIndex(1));
    }

    #[tokio::test]
    async fn rejects_output_without_a_valid_result() {
        let node = GraphNode::new(child_graph());
        let ctx = Context::new();

        assert!(node.to(&json!({"data": 1}), &ctx).is_err());
        assert!(
            node.to(&json!({"result": "missing", "data": 1}), &ctx)
                .is_err()
        );
    }

    #[tokio::test]
    async fn routes_child_errors_to_the_failure_exit() {
        let node = GraphNode::with_failure_exit(failing_graph(), "failed").unwrap();
        let mut ctx = Context::new();

        let output = node.run(Value::Null, &mut ctx).await.unwrap();

        assert_eq!(output["result"], "failed");
        assert!(
            output["data"]["error"]
                .as_str()
                .unwrap()
                .contains("child failed")
        );
        assert_eq!(node.to(&output, &ctx).unwrap(), TransitionIndex(0));
    }

    #[tokio::test]
    async fn rejects_an_unknown_failure_exit() {
        assert!(matches!(
            GraphNode::with_failure_exit(child_graph(), "missing"),
            Err(GraphError::UnknownExit(exit)) if exit.as_str() == "missing"
        ));
    }

    #[tokio::test]
    async fn runs_inside_an_outer_graph() {
        let outer = Graph::builder("outer")
            .entry("child")
            .exit("outer_done")
            .exit("outer_failed")
            .node("child", GraphNode::new(child_graph()))
            .edge("child", 0, "outer_done")
            .edge("child", 1, "outer_failed")
            .build()
            .unwrap();

        let output = outer
            .run(&mut Context::new(), json!({"fail": true}))
            .await
            .unwrap();

        assert_eq!(output.exit.as_str(), "outer_failed");
        assert_eq!(
            output.output,
            json!({"result": "failed", "data": {"fail": true}})
        );
    }
}
