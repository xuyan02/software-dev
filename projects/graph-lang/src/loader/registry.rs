use crate::def::{GraphDef, LibraryDef, parse_graph, parse_library};
use async_trait::async_trait;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[async_trait]
pub trait GraphRegistry: Send + Sync {
    async fn read_graph(&self, path: &Path) -> Result<GraphDef, RegistryError>;
    async fn read_library(&self, path: &Path) -> Result<LibraryDef, RegistryError>;
    /// Read a text file referenced by a definition, such as a system prompt.
    async fn read_text(&self, path: &Path) -> Result<String, RegistryError>;
}

#[derive(Debug, thiserror::Error)]
pub enum RegistryError {
    #[error("definition not found: {0}")]
    NotFound(PathBuf),

    #[error("io error for {path}: {message}")]
    Io { path: PathBuf, message: String },

    #[error("parse error for {path}: {message}")]
    Parse { path: PathBuf, message: String },
}

pub struct FileGraphRegistry;

impl FileGraphRegistry {
    pub fn new() -> Self {
        Self
    }
}

impl Default for FileGraphRegistry {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl GraphRegistry for FileGraphRegistry {
    async fn read_graph(&self, path: &Path) -> Result<GraphDef, RegistryError> {
        let source = tokio::fs::read_to_string(path)
            .await
            .map_err(|error| RegistryError::Io {
                path: path.to_path_buf(),
                message: error.to_string(),
            })?;

        parse_graph(&source, path.to_path_buf()).map_err(|error| RegistryError::Parse {
            path: path.to_path_buf(),
            message: error.to_string(),
        })
    }

    async fn read_library(&self, path: &Path) -> Result<LibraryDef, RegistryError> {
        let source = tokio::fs::read_to_string(path)
            .await
            .map_err(|error| RegistryError::Io {
                path: path.to_path_buf(),
                message: error.to_string(),
            })?;

        parse_library(&source, path.to_path_buf()).map_err(|error| RegistryError::Parse {
            path: path.to_path_buf(),
            message: error.to_string(),
        })
    }

    async fn read_text(&self, path: &Path) -> Result<String, RegistryError> {
        tokio::fs::read_to_string(path)
            .await
            .map_err(|error| RegistryError::Io {
                path: path.to_path_buf(),
                message: error.to_string(),
            })
    }
}

#[derive(Default)]
pub struct MemoryGraphRegistry {
    graphs: HashMap<PathBuf, GraphDef>,
    libraries: HashMap<PathBuf, LibraryDef>,
    texts: HashMap<PathBuf, String>,
}

impl MemoryGraphRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert_graph(&mut self, path: PathBuf, definition: GraphDef) {
        self.graphs.insert(path, definition);
    }

    pub fn insert_library(&mut self, path: PathBuf, definition: LibraryDef) {
        self.libraries.insert(path, definition);
    }

    /// Register the content of a prompt file.
    pub fn insert_text(&mut self, path: PathBuf, content: String) {
        self.texts.insert(path, content);
    }
}

#[async_trait]
impl GraphRegistry for MemoryGraphRegistry {
    async fn read_graph(&self, path: &Path) -> Result<GraphDef, RegistryError> {
        self.graphs
            .get(path)
            .cloned()
            .ok_or_else(|| RegistryError::NotFound(path.to_path_buf()))
    }

    async fn read_library(&self, path: &Path) -> Result<LibraryDef, RegistryError> {
        self.libraries
            .get(path)
            .cloned()
            .ok_or_else(|| RegistryError::NotFound(path.to_path_buf()))
    }

    async fn read_text(&self, path: &Path) -> Result<String, RegistryError> {
        self.texts
            .get(path)
            .cloned()
            .ok_or_else(|| RegistryError::NotFound(path.to_path_buf()))
    }
}
