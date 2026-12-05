use crate::schema::SchemaId;
use std::any::Any;
use std::path::PathBuf;
use template_core::ValueExpr;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeDefKind {
    Llm,
    Fn,
}

pub trait NodeDef: Send + Sync + std::fmt::Debug + 'static {
    fn name(&self) -> &str;
    fn input_schemas(&self) -> &[SchemaId];
    fn output_schema(&self) -> &SchemaId;
    fn kind(&self) -> NodeDefKind;
    fn as_any(&self) -> &dyn Any;
}

/// One system prompt: inline text, or an `.md` file read relative to the
/// definition file that declared it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SystemPrompt {
    Inline(String),
    File(PathBuf),
}

#[derive(Debug, Clone)]
pub struct LlmNodeDef {
    pub name: String,
    pub input_schemas: Vec<SchemaId>,
    pub output_schema: SchemaId,
    pub llm_schema: Option<SchemaId>,
    /// System prompts in declaration order. The runtime renders each one and
    /// joins the non-empty results with a blank line.
    pub system_prompts: Vec<SystemPrompt>,
    pub user_prompts: Vec<(SchemaId, String)>,
    pub transform: Option<ValueExpr>,
}

impl NodeDef for LlmNodeDef {
    fn name(&self) -> &str {
        &self.name
    }

    fn input_schemas(&self) -> &[SchemaId] {
        &self.input_schemas
    }

    fn output_schema(&self) -> &SchemaId {
        &self.output_schema
    }

    fn kind(&self) -> NodeDefKind {
        NodeDefKind::Llm
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[derive(Debug, Clone)]
pub struct FnNodeDef {
    pub name: String,
    pub input_schemas: Vec<SchemaId>,
    pub output_schema: SchemaId,
    pub scripts: Vec<FnScript>,
}

#[derive(Debug, Clone)]
pub struct FnScript {
    pub input_schemas: Vec<SchemaId>,
    pub source: String,
}

impl NodeDef for FnNodeDef {
    fn name(&self) -> &str {
        &self.name
    }

    fn input_schemas(&self) -> &[SchemaId] {
        &self.input_schemas
    }

    fn output_schema(&self) -> &SchemaId {
        &self.output_schema
    }

    fn kind(&self) -> NodeDefKind {
        NodeDefKind::Fn
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}
