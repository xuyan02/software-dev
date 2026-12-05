use super::registry::{GraphRegistry, RegistryError};
use crate::def::{
    EdgeTarget, FnNodeDef, LibraryDef, LlmNodeDef, NodeDef, NodeDefKind, SystemPrompt,
};
use crate::runtime::{Edge, FnNode, Graph, LlmNode, Node, NodeId, Target};
use crate::schema::{SchemaDef, SchemaId};
use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

#[derive(Debug, thiserror::Error)]
pub enum BuildError {
    #[error(transparent)]
    Registry(#[from] RegistryError),

    #[error("duplicate schema `{0}`")]
    DuplicateSchema(SchemaId),

    #[error("duplicate node definition `{0}`")]
    DuplicateNodeDef(String),

    #[error("duplicate node instance `{0}`")]
    DuplicateNode(String),

    #[error("node instance `{0}` is reserved")]
    ReservedNodeName(String),

    #[error("unknown node definition `{0}`")]
    UnknownNodeDef(String),

    #[error("unknown schema `{0}`")]
    UnknownSchema(SchemaId),

    #[error("unknown node `{0}`")]
    UnknownNode(String),

    #[error("missing entry declaration")]
    MissingEntry,

    #[error("missing exit declaration")]
    MissingExit,

    #[error("import cycle at `{0}`")]
    ImportCycle(PathBuf),

    #[error("invalid edge: {0}")]
    InvalidEdge(String),

    #[error("{0}")]
    Other(String),
}

pub struct GraphBuilder {
    registry: Arc<dyn GraphRegistry>,
}

impl GraphBuilder {
    pub fn new(registry: Arc<dyn GraphRegistry>) -> Self {
        Self { registry }
    }

    /// Read every file-backed system prompt into text, preserving declaration
    /// order. Inline prompts stay as they are.
    async fn resolve_system_prompts(
        &self,
        definition: &LlmNodeDef,
    ) -> Result<Vec<String>, BuildError> {
        let mut prompts = Vec::with_capacity(definition.system_prompts.len());

        for prompt in &definition.system_prompts {
            match prompt {
                SystemPrompt::Inline(text) => prompts.push(text.clone()),
                SystemPrompt::File(path) => prompts.push(self.registry.read_text(path).await?),
            }
        }

        Ok(prompts)
    }

    pub async fn build(&self, graph_path: &Path) -> Result<Graph, BuildError> {
        let entry_path = normalize_path(graph_path);
        let graph = self.registry.read_graph(&entry_path).await?;

        let mut schemas = builtin_schemas();
        let mut node_defs: HashMap<String, Arc<dyn NodeDef>> = HashMap::new();
        let mut visiting = HashSet::new();
        let mut loaded = HashSet::new();
        let mut stack = Vec::new();

        for import in graph.imports.iter().rev() {
            stack.push(Task::Load(resolve_import(&entry_path, import)));
        }

        while let Some(task) = stack.pop() {
            match task {
                Task::Load(path) => {
                    let path = normalize_path(&path);

                    if loaded.contains(&path) {
                        continue;
                    }

                    if !visiting.insert(path.clone()) {
                        return Err(BuildError::ImportCycle(path));
                    }

                    let library = self.registry.read_library(&path).await?;
                    merge_library(&library, &mut schemas, &mut node_defs)?;

                    stack.push(Task::Done(path.clone()));

                    for import in library.imports.iter().rev() {
                        stack.push(Task::Load(resolve_import(&path, import)));
                    }
                }
                Task::Done(path) => {
                    visiting.remove(&path);
                    loaded.insert(path);
                }
            }
        }

        merge_schemas(&graph.schemas, &mut schemas)?;
        merge_node_defs(&graph.node_defs, &mut node_defs)?;

        let entry = graph.entry.clone().ok_or(BuildError::MissingEntry)?;
        let exit_schema = graph.exit.clone().ok_or(BuildError::MissingExit)?;

        if !schemas.contains_key(&exit_schema) {
            return Err(BuildError::UnknownSchema(exit_schema));
        }

        validate_node_defs(&node_defs, &schemas)?;

        let mut nodes: HashMap<NodeId, Rc<dyn Node>> = HashMap::new();

        for instance in &graph.nodes {
            if instance.name == "exit" {
                return Err(BuildError::ReservedNodeName(instance.name.clone()));
            }

            if nodes.contains_key(&instance.name) {
                return Err(BuildError::DuplicateNode(instance.name.clone()));
            }

            let definition = node_defs
                .get(&instance.definition)
                .ok_or_else(|| BuildError::UnknownNodeDef(instance.definition.clone()))?;

            let node: Rc<dyn Node> = match definition.kind() {
                NodeDefKind::Llm => {
                    let definition = definition
                        .as_any()
                        .downcast_ref::<LlmNodeDef>()
                        .ok_or_else(|| {
                            BuildError::Other(format!(
                                "node definition `{}` is not an llm definition",
                                instance.definition
                            ))
                        })?
                        .clone();

                    let system_prompts = self.resolve_system_prompts(&definition).await?;
                    Rc::new(
                        LlmNode::new(definition, system_prompts)
                            .map_err(|error| BuildError::Other(error.to_string()))?,
                    )
                }
                NodeDefKind::Fn => {
                    let definition = definition
                        .as_any()
                        .downcast_ref::<FnNodeDef>()
                        .ok_or_else(|| {
                            BuildError::Other(format!(
                                "node definition `{}` is not an fn definition",
                                instance.definition
                            ))
                        })?
                        .clone();

                    Rc::new(FnNode::new(definition))
                }
            };

            nodes.insert(instance.name.clone(), node);
        }

        if !nodes.contains_key(&entry) {
            return Err(BuildError::UnknownNode(entry));
        }

        let mut edges: HashMap<NodeId, Vec<Edge>> = HashMap::new();

        for edge in &graph.edges {
            if !nodes.contains_key(&edge.from) {
                return Err(BuildError::UnknownNode(edge.from.clone()));
            }

            let target = match &edge.to {
                EdgeTarget::Exit => Target::Exit,
                EdgeTarget::Node(name) => {
                    if !nodes.contains_key(name) {
                        return Err(BuildError::UnknownNode(name.clone()));
                    }
                    Target::Node(name.clone())
                }
            };

            edges.entry(edge.from.clone()).or_default().push(Edge {
                from: edge.from.clone(),
                to: target,
                condition: edge.condition.clone(),
            });
        }

        for name in nodes.keys() {
            let Some(outgoing) = edges.get(name) else {
                return Err(BuildError::InvalidEdge(format!(
                    "node `{name}` has no outgoing edges"
                )));
            };

            match outgoing.iter().position(|edge| edge.condition.is_none()) {
                Some(index) if index + 1 == outgoing.len() => {}
                Some(_) => {
                    return Err(BuildError::InvalidEdge(format!(
                        "node `{name}` has an unconditional edge before the last edge"
                    )));
                }
                None => {
                    return Err(BuildError::InvalidEdge(format!(
                        "node `{name}` must end with an unconditional edge"
                    )));
                }
            }
        }

        Ok(Graph {
            entry,
            exit_schema,
            capsules: graph.capsules.clone(),
            nodes,
            edges,
            schemas: Rc::new(schemas),
        })
    }
}

enum Task {
    Load(PathBuf),
    Done(PathBuf),
}

fn builtin_schemas() -> HashMap<SchemaId, SchemaDef> {
    let mut schemas = HashMap::new();

    for name in ["lang.boolean", "lang.integer", "lang.number", "lang.string"] {
        let definition = SchemaDef::preset(name).expect("builtin schema");
        schemas.insert(name.to_owned(), definition);
    }

    schemas
}

fn merge_library(
    library: &LibraryDef,
    schemas: &mut HashMap<SchemaId, SchemaDef>,
    node_defs: &mut HashMap<String, Arc<dyn NodeDef>>,
) -> Result<(), BuildError> {
    merge_schemas(&library.schemas, schemas)?;
    merge_node_defs(&library.node_defs, node_defs)
}

fn merge_schemas(
    definitions: &[SchemaDef],
    schemas: &mut HashMap<SchemaId, SchemaDef>,
) -> Result<(), BuildError> {
    for definition in definitions {
        if schemas.contains_key(&definition.name) {
            return Err(BuildError::DuplicateSchema(definition.name.clone()));
        }

        schemas.insert(definition.name.clone(), definition.clone());
    }

    Ok(())
}

fn merge_node_defs(
    definitions: &[Arc<dyn NodeDef>],
    node_defs: &mut HashMap<String, Arc<dyn NodeDef>>,
) -> Result<(), BuildError> {
    for definition in definitions {
        if node_defs.contains_key(definition.name()) {
            return Err(BuildError::DuplicateNodeDef(definition.name().to_owned()));
        }

        node_defs.insert(definition.name().to_owned(), Arc::clone(definition));
    }

    Ok(())
}

fn validate_node_defs(
    node_defs: &HashMap<String, Arc<dyn NodeDef>>,
    schemas: &HashMap<SchemaId, SchemaDef>,
) -> Result<(), BuildError> {
    for definition in node_defs.values() {
        for schema in definition.input_schemas() {
            if !schemas.contains_key(schema) {
                return Err(BuildError::UnknownSchema(schema.clone()));
            }
        }

        if !schemas.contains_key(definition.output_schema()) {
            return Err(BuildError::UnknownSchema(
                definition.output_schema().clone(),
            ));
        }

        if let Some(llm) = definition.as_any().downcast_ref::<LlmNodeDef>() {
            if let Some(schema) = &llm.llm_schema {
                if !schemas.contains_key(schema) {
                    return Err(BuildError::UnknownSchema(schema.clone()));
                }
            }
        }
    }

    Ok(())
}

fn resolve_import(base: &Path, import: &str) -> PathBuf {
    let directory = base.parent().unwrap_or_else(|| Path::new("."));
    normalize_path(&directory.join(import))
}

fn normalize_path(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };

    let mut output = PathBuf::new();

    for component in absolute.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                output.pop();
            }
            Component::RootDir | Component::Prefix(_) | Component::Normal(_) => {
                output.push(component.as_os_str());
            }
        }
    }

    output
}
