//! The LLM stages of a round and the nodes that apply their answers.

use async_trait::async_trait;
use graph_agent::{Context, LlmNode, Node, NodeError, PromptTemplate, TransitionIndex};
use serde_json::{Value, json};
use std::sync::Arc;

use crate::Shell;
use crate::tool_shell::quote;

use super::*;

pub(crate) const SUMMARY_SYSTEM_PROMPT: &str =
    include_str!("../../prompts/code-summary/summary.system.md");

pub(crate) const FIX_SYSTEM_PROMPT: &str = include_str!("../../prompts/code-summary/fix.system.md");

pub(crate) const REVIEW_SYSTEM_PROMPT: &str =
    include_str!("../../prompts/code-summary/review.system.md");

pub(crate) const SUMMARY_PROMPT: &str = include_str!("../../prompts/code-summary/summary.user.md");

pub(crate) const FIX_PROMPT: &str = include_str!("../../prompts/code-summary/fix.user.md");
pub(crate) const REVIEW_FILE_PROMPT: &str =
    include_str!("../../prompts/code-summary/review-file.user.md");
pub(crate) const REVIEW_DIR_PROMPT: &str =
    include_str!("../../prompts/code-summary/review-dir.user.md");
pub(crate) const REVIEW_ALL_PROMPT: &str =
    include_str!("../../prompts/code-summary/review-all.user.md");
pub(crate) struct SummaryNode;

impl LlmNode for SummaryNode {
    fn system(&self) -> &PromptTemplate {
        static TEMPLATE: std::sync::OnceLock<PromptTemplate> = std::sync::OnceLock::new();
        TEMPLATE.get_or_init(|| PromptTemplate::literal(""))
    }

    fn user(&self) -> &PromptTemplate {
        static TEMPLATE: std::sync::OnceLock<PromptTemplate> = std::sync::OnceLock::new();
        TEMPLATE
            .get_or_init(|| PromptTemplate::parse(SUMMARY_PROMPT).expect("valid summary prompt"))
    }

    fn to(&self, _output: &Value, ctx: &Context) -> Result<TransitionIndex, NodeError> {
        let item = current_work_item(ctx)?;
        Ok(TransitionIndex(match item.kind.as_str() {
            "file" => 0,
            "directory" => 1,
            _ => return Err(NodeError::failed("unknown work item kind")),
        }))
    }

    fn transition_count(&self) -> usize {
        2
    }
}

pub(crate) fn current_work_item(ctx: &Context) -> Result<WorkItem, NodeError> {
    ctx.var("current_item")
        .map_err(|error| NodeError::failed(error.to_string()))
}

pub(crate) struct FixNode;

impl LlmNode for FixNode {
    fn system(&self) -> &PromptTemplate {
        static TEMPLATE: std::sync::OnceLock<PromptTemplate> = std::sync::OnceLock::new();
        TEMPLATE.get_or_init(|| PromptTemplate::literal(""))
    }

    fn user(&self) -> &PromptTemplate {
        static TEMPLATE: std::sync::OnceLock<PromptTemplate> = std::sync::OnceLock::new();
        TEMPLATE.get_or_init(|| PromptTemplate::parse(FIX_PROMPT).expect("valid fix prompt"))
    }

    fn to(&self, _output: &Value, ctx: &Context) -> Result<TransitionIndex, NodeError> {
        let item = current_work_item(ctx)?;
        Ok(TransitionIndex(match item.kind.as_str() {
            "file" => 0,
            "directory" => 1,
            _ => return Err(NodeError::failed("unknown work item kind")),
        }))
    }

    fn transition_count(&self) -> usize {
        2
    }
}

pub(crate) struct ReviewFileNode;

impl LlmNode for ReviewFileNode {
    fn system(&self) -> &PromptTemplate {
        static TEMPLATE: std::sync::OnceLock<PromptTemplate> = std::sync::OnceLock::new();
        TEMPLATE.get_or_init(|| PromptTemplate::literal(""))
    }

    fn user(&self) -> &PromptTemplate {
        static TEMPLATE: std::sync::OnceLock<PromptTemplate> = std::sync::OnceLock::new();
        TEMPLATE
            .get_or_init(|| PromptTemplate::parse(REVIEW_FILE_PROMPT).expect("valid review prompt"))
    }

    fn to(&self, _output: &Value, _ctx: &Context) -> Result<TransitionIndex, NodeError> {
        Ok(TransitionIndex(0))
    }

    fn transition_count(&self) -> usize {
        1
    }
}

pub(crate) struct ApplyFileNode {
    pub(crate) shell: Arc<dyn Shell>,
}

#[async_trait]
impl Node for ApplyFileNode {
    async fn run(&self, input: Value, ctx: &mut Context) -> Result<Value, NodeError> {
        let verdict = parse_verdict(&input);
        let workspace = workspace_path(ctx)?;
        let shell = Arc::clone(&self.shell);
        let mut item = current_work_item(ctx)?;
        tracing::info!(
            file = %item.path,
            passed = verdict.passed,
            sections = ?verdict.sections,
            "file review finished"
        );

        if verdict.passed {
            arche_ok(
                &shell,
                &workspace,
                format!("add --file {}", quote(&item.path)),
            )
            .await?;
            return Ok(json!({"next":"select"}));
        }

        item.sections = verdict.sections.clone();
        ctx.set_var("current_item", item.clone())?;
        let signature = format!("file:{}:{:?}", item.path, item.sections);
        if no_progress(ctx, signature)? {
            return Ok(json!({"failed":true}));
        }
        json_result(&item)
    }

    fn to(&self, output: &Value, _ctx: &Context) -> Result<TransitionIndex, NodeError> {
        Ok(TransitionIndex(
            match output.get("next").and_then(Value::as_str) {
                Some("select") => 0,
                _ if output.get("failed").and_then(Value::as_bool) == Some(true) => 2,
                _ => 1,
            },
        ))
    }

    fn transition_count(&self) -> usize {
        3
    }
}

pub(crate) struct ReviewDirNode;

impl LlmNode for ReviewDirNode {
    fn system(&self) -> &PromptTemplate {
        static TEMPLATE: std::sync::OnceLock<PromptTemplate> = std::sync::OnceLock::new();
        TEMPLATE.get_or_init(|| PromptTemplate::literal(""))
    }

    fn user(&self) -> &PromptTemplate {
        static TEMPLATE: std::sync::OnceLock<PromptTemplate> = std::sync::OnceLock::new();
        TEMPLATE
            .get_or_init(|| PromptTemplate::parse(REVIEW_DIR_PROMPT).expect("valid review prompt"))
    }

    fn to(&self, _output: &Value, _ctx: &Context) -> Result<TransitionIndex, NodeError> {
        Ok(TransitionIndex(0))
    }

    fn transition_count(&self) -> usize {
        1
    }
}

pub(crate) struct ApplyDirNode {
    pub(crate) shell: Arc<dyn Shell>,
}

#[async_trait]
impl Node for ApplyDirNode {
    async fn run(&self, input: Value, ctx: &mut Context) -> Result<Value, NodeError> {
        let verdict = parse_verdict(&input);
        let workspace = workspace_path(ctx)?;
        let shell = Arc::clone(&self.shell);
        let mut item = current_work_item(ctx)?;
        tracing::info!(
            directory = %item.path,
            passed = verdict.passed,
            sections = ?verdict.sections,
            "directory review finished"
        );

        if verdict.passed {
            arche_ok(
                &shell,
                &workspace,
                format!("add --directory {}", quote(&item.path)),
            )
            .await?;
            return Ok(json!({"next":"select"}));
        }

        item.sections = verdict.sections.clone();
        ctx.set_var("current_item", item.clone())?;
        let signature = format!("dir:{}:{:?}", item.path, item.sections);
        if no_progress(ctx, signature)? {
            return Ok(json!({"failed":true}));
        }
        json_result(&item)
    }

    fn to(&self, output: &Value, _ctx: &Context) -> Result<TransitionIndex, NodeError> {
        Ok(TransitionIndex(
            match output.get("next").and_then(Value::as_str) {
                Some("select") => 0,
                _ if output.get("failed").and_then(Value::as_bool) == Some(true) => 2,
                _ => 1,
            },
        ))
    }

    fn transition_count(&self) -> usize {
        3
    }
}

pub(crate) struct ReviewAllNode;

impl LlmNode for ReviewAllNode {
    fn system(&self) -> &PromptTemplate {
        static TEMPLATE: std::sync::OnceLock<PromptTemplate> = std::sync::OnceLock::new();
        TEMPLATE.get_or_init(|| PromptTemplate::literal(""))
    }

    fn user(&self) -> &PromptTemplate {
        static TEMPLATE: std::sync::OnceLock<PromptTemplate> = std::sync::OnceLock::new();
        TEMPLATE.get_or_init(|| PromptTemplate::literal(REVIEW_ALL_PROMPT))
    }

    fn to(&self, output: &Value, _ctx: &Context) -> Result<TransitionIndex, NodeError> {
        Ok(TransitionIndex(
            if output.get("passed").and_then(Value::as_bool) == Some(true) {
                0
            } else {
                1
            },
        ))
    }

    fn transition_count(&self) -> usize {
        2
    }
}

pub(crate) struct ApplyAllNode {
    pub(crate) shell: Arc<dyn Shell>,
}

#[async_trait]
impl Node for ApplyAllNode {
    async fn run(&self, input: Value, ctx: &mut Context) -> Result<Value, NodeError> {
        let verdict = parse_verdict(&input);
        let workspace = workspace_path(ctx)?;
        let signature = format!("all:{input}");
        if no_progress(ctx, signature)? {
            return Err(NodeError::failed(
                "review_all returned the same blocking verdict again; no rework progress"
                    .to_owned(),
            ));
        }

        let mut any = false;
        for item in &verdict.files {
            arche_ok(
                &self.shell,
                &workspace,
                format!("unstage --file {}", quote(&item.path)),
            )
            .await?;
            enqueue_rework(ctx, "file", &item.path, &item.sections)?;
            any = true;
        }
        for item in &verdict.directories {
            arche_ok(
                &self.shell,
                &workspace,
                format!("unstage --directory {}", quote(&item.path)),
            )
            .await?;
            enqueue_rework(ctx, "directory", &item.path, &item.sections)?;
            any = true;
        }
        if !any {
            return Err(NodeError::failed(
                "review_all rejected but returned no files or directories to rework".to_owned(),
            ));
        }
        Ok(json!({"next":"select"}))
    }

    fn to(&self, output: &Value, _ctx: &Context) -> Result<TransitionIndex, NodeError> {
        Ok(TransitionIndex(
            if output.get("next").and_then(Value::as_str) == Some("select") {
                0
            } else {
                1
            },
        ))
    }

    fn transition_count(&self) -> usize {
        2
    }
}
