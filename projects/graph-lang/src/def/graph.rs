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

#[derive(Debug, Clone)]
pub struct GraphDef {
    pub source: PathBuf,
    pub imports: Vec<String>,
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
