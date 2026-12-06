//! File-system workflow definitions.
//!
//! `.workflow` files are the authoring source. They compile once at startup
//! into immutable in-memory definitions. File definitions use a version range
//! disjoint from database versions so a task pinned to a database workflow can
//! never be resolved to a file workflow with the same integer version.

use super::ast::WorkflowBody;
use super::dsl::parse_workflow;
use super::interpreter::DefinitionWorkflow;
use super::validate::validate;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, OnceLock, RwLock};

/// First version reserved for file-system definitions.
pub const FILE_VERSION_BASE: u32 = 1_000_000;

/// The version every file definition currently uses.
///
/// The first phase keeps one live version per file. Durable historical file
/// versions need a version directory or content-addressed store; until then a
/// running task pinned to an older file version cannot be resumed after a
/// restart.
pub const FILE_VERSION: u32 = FILE_VERSION_BASE;

/// A loaded file workflow. Wrapped in a concrete type so the registry can be
/// queried without exposing the global lock.
#[derive(Clone)]
pub struct LoadedFileWorkflow {
    pub id: String,
    pub title: String,
    pub version: u32,
    pub body: WorkflowBody,
    workflow: Arc<DefinitionWorkflow>,
}

impl LoadedFileWorkflow {
    pub fn workflow(&self) -> Arc<dyn crate::TaskWorkflow> {
        self.workflow.clone()
    }
}

static REGISTRY: OnceLock<RwLock<HashMap<String, LoadedFileWorkflow>>> = OnceLock::new();

fn registry() -> &'static RwLock<HashMap<String, LoadedFileWorkflow>> {
    REGISTRY.get_or_init(|| RwLock::new(HashMap::new()))
}

/// Load every `.workflow` file in `directory`.
///
/// Existing entries are replaced only after every file parses and validates, so
/// a broken source directory does not half-replace the running catalog.
pub fn load_directory(directory: &Path) -> Result<usize, String> {
    let entries = std::fs::read_dir(directory)
        .map_err(|error| format!("cannot read {}: {error}", directory.display()))?;
    let mut paths = entries
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| format!("cannot read {}: {error}", directory.display()))?;
    paths.sort();
    paths.retain(|path| {
        path.extension()
            .is_some_and(|extension| extension == "workflow")
    });

    let mut loaded = HashMap::new();
    for path in paths {
        let source = std::fs::read_to_string(&path)
            .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
        let parsed =
            parse_workflow(&source).map_err(|error| format!("{}: {error}", path.display()))?;
        let validation = validate(&parsed.body, &|_| true);
        if !validation.is_valid() {
            return Err(format!(
                "{}: {}",
                path.display(),
                validation
                    .errors
                    .iter()
                    .map(|issue| format!("{}: {}", issue.code, issue.message))
                    .collect::<Vec<_>>()
                    .join("; ")
            ));
        }
        let workflow = Arc::new(DefinitionWorkflow::new(
            parsed.id.clone(),
            parsed.body.clone(),
        ));
        loaded.insert(
            parsed.id.clone(),
            LoadedFileWorkflow {
                id: parsed.id,
                title: parsed.title,
                version: FILE_VERSION,
                body: parsed.body,
                workflow,
            },
        );
    }

    let mut registry = registry().write().expect("workflow registry lock poisoned");
    *registry = loaded;
    Ok(registry.len())
}

pub fn get(id: &str, version: u32) -> Option<LoadedFileWorkflow> {
    if version < FILE_VERSION_BASE {
        return None;
    }
    registry()
        .read()
        .expect("workflow registry lock poisoned")
        .get(id)
        .filter(|workflow| workflow.version == version)
        .cloned()
}

pub fn latest(id: &str) -> Option<LoadedFileWorkflow> {
    registry()
        .read()
        .expect("workflow registry lock poisoned")
        .get(id)
        .cloned()
}

pub fn all() -> Vec<LoadedFileWorkflow> {
    registry()
        .read()
        .expect("workflow registry lock poisoned")
        .values()
        .cloned()
        .collect()
}

pub fn contains(id: &str) -> bool {
    registry()
        .read()
        .expect("workflow registry lock poisoned")
        .contains_key(id)
}
