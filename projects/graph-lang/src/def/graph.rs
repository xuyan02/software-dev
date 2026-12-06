use super::node::NodeDef;
use crate::schema::{SchemaDef, SchemaId};
use std::path::PathBuf;
use std::sync::Arc;
use template_core::Condition;

#[derive(Debug, Clone)]
pub struct NodeInstanceDef {
    pub definition: String,
    pub name: String,
}

#[derive(Debug, Clone)]
pub enum EdgeTarget {
    Node(String),
    Exit,
}

#[derive(Debug, Clone)]
pub struct EdgeDef {
    pub from: String,
    pub to: EdgeTarget,
    pub condition: Option<Condition>,
}

/// A capsule the graph needs at runtime.
///
/// Only `Shell` and `Service` have an implementation today. `Browser` and
/// `Desktop` are still parseable so an existing graph keeps loading, but agentd
/// builds neither: a graph that declares one is refused when its worker is
/// prepared (`agentd::refused_capsule`), with an error naming the role and the
/// kind. Declaring them is not a way to get a browser or a desktop; it is a
/// build-time request for a capability this runtime does not have.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CapsuleKind {
    /// Persistent shell / workspace: agentd creates a headless shell capsule.
    Shell,
    /// Headless browser. Not implemented: agentd refuses a graph that declares
    /// it instead of degrading to the headless shell capsule.
    Browser,
    /// Desktop GUI with screenshot and input. Not implemented: agentd refuses
    /// a graph that declares it instead of degrading to the headless shell
    /// capsule.
    Desktop,
    /// Service capsule used by artifact tests: agentd builds the service
    /// capsules and registers the `service_*` tools when a graph declares this
    /// (or `Shell`, which carries the same tools).
    Service,
}

impl CapsuleKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Shell => "shell",
            Self::Browser => "browser",
            Self::Desktop => "desktop",
            Self::Service => "service",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "shell" => Some(Self::Shell),
            "browser" => Some(Self::Browser),
            "desktop" => Some(Self::Desktop),
            "service" => Some(Self::Service),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct GraphDef {
    pub source: PathBuf,
    pub imports: Vec<String>,
    /// Capsules the graph itself needs. Libraries do not declare capsules.
    pub capsules: Vec<CapsuleKind>,
    pub schemas: Vec<SchemaDef>,
    pub node_defs: Vec<Arc<dyn NodeDef>>,
    pub nodes: Vec<NodeInstanceDef>,
    pub edges: Vec<EdgeDef>,
    pub entry: Option<String>,
    pub exit: Option<SchemaId>,
}

#[derive(Debug, Clone)]
pub struct LibraryDef {
    pub source: PathBuf,
    pub imports: Vec<String>,
    pub schemas: Vec<SchemaDef>,
    pub node_defs: Vec<Arc<dyn NodeDef>>,
}
