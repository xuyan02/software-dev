use async_trait::async_trait;
use graph_agent::{Context, Graph, GraphBuilder, GraphError, Node, NodeError, TransitionIndex};
use serde_json::{Value, json};

struct FixedNode {
    count: usize,
    next: TransitionIndex,
    output: &'static str,
}

#[async_trait]
impl Node for FixedNode {
    async fn run(&self, _input: Value, _ctx: &mut Context) -> Result<Value, NodeError> {
        Ok(Value::String(self.output.to_owned()))
    }

    fn to(&self, _output: &Value, _ctx: &Context) -> Result<TransitionIndex, NodeError> {
        Ok(self.next)
    }

    fn transition_count(&self) -> usize {
        self.count
    }
}

struct BranchNode;

#[async_trait]
impl Node for BranchNode {
    async fn run(&self, input: Value, _ctx: &mut Context) -> Result<Value, NodeError> {
        Ok(input)
    }

    fn to(&self, _output: &Value, ctx: &Context) -> Result<TransitionIndex, NodeError> {
        if ctx.var::<bool>("go")? {
            Ok(TransitionIndex(0))
        } else {
            Ok(TransitionIndex(1))
        }
    }

    fn transition_count(&self) -> usize {
        2
    }
}

fn build_error(builder: GraphBuilder) -> GraphError {
    builder.build().err().expect("graph should fail to build")
}

fn fixed(count: usize, output: &'static str) -> FixedNode {
    FixedNode {
        count,
        next: TransitionIndex::ZERO,
        output,
    }
}

fn simple_graph() -> Graph {
    Graph::builder("simple")
        .entry("load")
        .exit("done")
        .node("load", fixed(1, "loaded"))
        .edge("load", 0, "done")
        .build()
        .expect("valid graph")
}

#[tokio::test]
async fn builds_and_runs_complete_graph() {
    let graph = simple_graph();
    let mut ctx = Context::new();

    let output = graph.run(&mut ctx, json!(null)).await.expect("run");

    assert_eq!(output.exit.as_str(), "done");
    assert_eq!(output.output, json!("loaded"));
}

#[tokio::test]
async fn follows_the_selected_transition_index() {
    let graph = Graph::builder("branch")
        .entry("branch")
        .exit("left")
        .exit("right")
        .node("branch", BranchNode)
        .edge("branch", 0, "left")
        .edge("branch", 1, "right")
        .build()
        .expect("valid graph");

    let mut ctx = Context::new();
    ctx.set_var("go", true).unwrap();
    assert_eq!(
        graph
            .run(&mut ctx, json!(null))
            .await
            .unwrap()
            .exit
            .as_str(),
        "left"
    );

    let mut ctx = Context::new();
    ctx.set_var("go", false).unwrap();
    assert_eq!(
        graph
            .run(&mut ctx, json!(null))
            .await
            .unwrap()
            .exit
            .as_str(),
        "right"
    );
}

#[test]
fn rejects_missing_edge() {
    let error = build_error(
        Graph::builder("missing")
            .entry("validate")
            .exit("approve")
            .node("validate", fixed(2, "validate"))
            .edge("validate", 0, "approve"),
    );

    assert!(matches!(
        error,
        GraphError::MissingEdge { ref node, index } if node.as_str() == "validate" && index.0 == 1
    ));
}

#[test]
fn rejects_out_of_range_transition() {
    let error = build_error(
        Graph::builder("range")
            .entry("load")
            .exit("done")
            .node("load", fixed(1, "load"))
            .edge("load", 1, "done"),
    );

    assert!(matches!(
        error,
        GraphError::TransitionOutOfRange { index, count, .. }
            if index.0 == 1 && count == 1
    ));
}

#[test]
fn rejects_exit_with_outgoing_edge() {
    let error = build_error(
        Graph::builder("exit-edge")
            .entry("load")
            .exit("done")
            .node("load", fixed(1, "load"))
            .edge("load", 0, "done")
            .edge("done", 0, "load"),
    );

    assert!(matches!(
        error,
        GraphError::ExitHasOutgoingEdge(ref node) if node.as_str() == "done"
    ));
}

#[test]
fn rejects_unreachable_node() {
    let error = build_error(
        Graph::builder("unreachable")
            .entry("load")
            .exit("done")
            .node("load", fixed(1, "load"))
            .node("orphan", fixed(1, "orphan"))
            .edge("load", 0, "done")
            .edge("orphan", 0, "done"),
    );

    assert!(matches!(
        error,
        GraphError::UnreachableNode(ref node) if node.as_str() == "orphan"
    ));
}

#[test]
fn rejects_unreachable_exit() {
    let error = build_error(
        Graph::builder("unreachable-exit")
            .entry("load")
            .exit("done")
            .exit("failed")
            .node("load", fixed(1, "load"))
            .edge("load", 0, "done"),
    );

    assert!(matches!(
        error,
        GraphError::UnreachableExit(ref exit) if exit.as_str() == "failed"
    ));
}

#[test]
fn rejects_duplicate_node() {
    let error = build_error(
        Graph::builder("duplicate")
            .entry("load")
            .exit("done")
            .node("load", fixed(0, "load"))
            .node("load", fixed(0, "load")),
    );

    assert!(matches!(
        error,
        GraphError::DuplicateNode(ref node) if node.as_str() == "load"
    ));
}

#[test]
fn rejects_missing_entry() {
    let error = build_error(
        Graph::builder("no-entry")
            .exit("done")
            .node("load", fixed(0, "load")),
    );

    assert!(matches!(error, GraphError::MissingEntry));
}

#[test]
fn rejects_missing_exit() {
    let error = build_error(
        Graph::builder("no-exit")
            .entry("load")
            .node("load", fixed(0, "load")),
    );

    assert!(matches!(error, GraphError::NoExits));
}

#[test]
fn rejects_non_exit_without_transitions() {
    let error = build_error(
        Graph::builder("no-transitions")
            .entry("load")
            .exit("done")
            .node("load", fixed(0, "load")),
    );

    assert!(matches!(
        error,
        GraphError::NodeHasNoTransitions(ref node) if node.as_str() == "load"
    ));
}

#[test]
fn rejects_duplicate_edge() {
    let error = build_error(
        Graph::builder("duplicate-edge")
            .entry("load")
            .exit("done")
            .node("load", fixed(1, "load"))
            .edge("load", 0, "done")
            .edge("load", 0, "done"),
    );

    assert!(matches!(
        error,
        GraphError::DuplicateEdge { ref node, index }
            if node.as_str() == "load" && index.0 == 0
    ));
}

#[test]
fn rejects_node_named_like_exit() {
    let error = build_error(
        Graph::builder("conflict")
            .entry("load")
            .exit("done")
            .node("load", fixed(1, "load"))
            .node("done", fixed(0, "done"))
            .edge("load", 0, "done"),
    );

    assert!(matches!(
        error,
        GraphError::NodeNameConflictsWithExit(ref node) if node.as_str() == "done"
    ));
}

#[test]
fn rejects_unknown_edge_target() {
    let error = build_error(
        Graph::builder("unknown-target")
            .entry("load")
            .exit("done")
            .node("load", fixed(1, "load"))
            .edge("load", 0, "missing"),
    );

    assert!(matches!(
        error,
        GraphError::UnknownEdgeTo(ref node) if node.as_str() == "missing"
    ));
}

struct OutputBranch;

#[async_trait]
impl Node for OutputBranch {
    async fn run(&self, _input: Value, _ctx: &mut Context) -> Result<Value, NodeError> {
        Ok(json!({ "go": true }))
    }

    fn to(&self, output: &Value, _ctx: &Context) -> Result<TransitionIndex, NodeError> {
        Ok(TransitionIndex(if output["go"] == true { 0 } else { 1 }))
    }

    fn transition_count(&self) -> usize {
        2
    }
}

#[tokio::test]
async fn transition_receives_the_node_output() {
    let graph = Graph::builder("output-branch")
        .entry("branch")
        .exit("left")
        .exit("right")
        .node("branch", OutputBranch)
        .edge("branch", 0, "left")
        .edge("branch", 1, "right")
        .build()
        .expect("valid graph");
    let mut ctx = Context::new();

    let output = graph.run(&mut ctx, json!(null)).await.expect("run");
    assert_eq!(output.exit.as_str(), "left");
}

#[tokio::test]
async fn a_graph_that_never_reaches_an_exit_stops_after_its_step_budget() {
    // `build` only requires reachability, so a cycle like this one is legal.
    // Without a step bound the run would loop forever, spending one node
    // execution (and one billable LLM request, for an LLM node) per step.
    let graph = Graph::builder("cycling")
        .entry("a")
        .exit("done")
        .max_steps(4)
        .node("a", fixed(1, "a"))
        // `b` can reach the exit, but its `to` keeps choosing the cycle: a
        // single wrong transition index is enough to loop forever.
        .node("b", fixed(2, "b"))
        .edge("a", 0, "b")
        .edge("b", 0, "a")
        .edge("b", 1, "done")
        .build()
        .expect("valid graph");
    let mut ctx = Context::new();

    let error = graph.run(&mut ctx, json!(null)).await.expect_err("run");

    assert!(matches!(
        error,
        GraphError::TooManySteps { ref graph, steps: 4, .. } if graph == "cycling"
    ));
}

#[tokio::test]
async fn a_graph_defaults_to_the_documented_step_budget() {
    let graph = simple_graph();
    assert_eq!(graph.max_steps(), graph_agent::DEFAULT_MAX_STEPS);
}
