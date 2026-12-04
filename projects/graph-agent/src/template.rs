use crate::variable::traverse_value;
use crate::{Context, VariableError, VariablePath};
use serde_json::Value;

/// A prompt template with `{{name}}` / `{{name.field}}`
/// substitutions.
///
/// Supported substitutions are variable lookup only. There are no expressions,
/// conditionals, loops, or function calls. Literal `{{` is not escapable in the
/// first version. When rendered with [`PromptTemplate::render_with_input`], the
/// root `input` is reserved for the previous node's JSON.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptTemplate {
    source: String,
    parts: Vec<TemplatePart>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TemplatePart {
    Literal(String),
    Variable(VariablePath),
}

impl PromptTemplate {
    pub fn new(input: impl Into<String>) -> Result<Self, TemplateError> {
        Self::parse(input)
    }

    pub fn parse(input: impl Into<String>) -> Result<Self, TemplateError> {
        let source = input.into();
        let mut parts = Vec::new();
        let mut rest = source.as_str();

        // `start` is an offset into `rest`, but `UnclosedVariable` is reported against the
        // template text as a whole (the message says "starting at byte N"): after the first
        // successful expression it pointed at the wrong place in the file, which is the only
        // clue a caller has when a prompt file is missing a `}}`.
        while let Some(start) = rest.find("{{") {
            let absolute_start = source.len() - rest.len() + start;
            let literal = &rest[..start];
            if !literal.is_empty() {
                parts.push(TemplatePart::Literal(literal.to_owned()));
            }

            let after = &rest[start + 2..];
            let end = after
                .find("}}")
                .ok_or(TemplateError::UnclosedVariable(absolute_start))?;
            let raw = after[..end].trim();
            if raw.is_empty() {
                return Err(TemplateError::EmptyVariable);
            }

            parts.push(TemplatePart::Variable(VariablePath::parse(raw)?));
            rest = &after[end + 2..];
        }

        if !rest.is_empty() {
            parts.push(TemplatePart::Literal(rest.to_owned()));
        }

        Ok(Self { source, parts })
    }

    /// A template with no variable substitution. Useful for prompts that
    /// contain literal `{{` text.
    pub fn literal(input: impl Into<String>) -> Self {
        let source = input.into();
        let parts = if source.is_empty() {
            Vec::new()
        } else {
            vec![TemplatePart::Literal(source.clone())]
        };
        Self { source, parts }
    }

    pub fn as_str(&self) -> &str {
        &self.source
    }

    pub fn render(&self, ctx: &Context) -> Result<String, TemplateError> {
        self.render_with_input(ctx, &Value::Null)
    }

    /// Render the template with the previous node's JSON as the `input` root.
    ///
    /// `{{input}}` renders the whole value; `{{input.kind}}` and similar paths
    /// traverse it like any other variable. Other roots still resolve from the
    /// context.
    pub fn render_with_input(&self, ctx: &Context, input: &Value) -> Result<String, TemplateError> {
        let mut output = String::with_capacity(self.source.len());

        for part in &self.parts {
            match part {
                TemplatePart::Literal(text) => output.push_str(text),
                TemplatePart::Variable(path) => {
                    // `input` is walked in place. Building a `Variable` for it copied the
                    // whole previous-node value and inferred a type tree for every field, on
                    // every render - including the renders whose template never mentions
                    // `input` at all, and this runs once per prompt per node run.
                    let segments = path.segments();
                    if segments.first().map(String::as_str) == Some("input") {
                        let value = traverse_value(input, &segments[1..], &path.to_string())?;
                        output.push_str(&render_value(value)?);
                    } else {
                        let variable = ctx.resolve_variable(path)?;
                        output.push_str(&render_value(variable.value())?);
                    }
                }
            }
        }

        Ok(output)
    }
}

fn render_value(value: &Value) -> Result<String, TemplateError> {
    Ok(match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        Value::Bool(boolean) => boolean.to_string(),
        Value::Number(number) => number.to_string(),
        Value::Array(_) | Value::Object(_) => serde_json::to_string(value)?,
    })
}

#[derive(Debug, thiserror::Error)]
pub enum TemplateError {
    #[error("unclosed variable starting at byte {0}")]
    UnclosedVariable(usize),

    #[error("empty variable")]
    EmptyVariable,

    #[error(transparent)]
    Variable(#[from] VariableError),

    #[error("template json: {0}")]
    Json(#[from] serde_json::Error),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Context, VariableError};
    use serde_json::json;

    fn context() -> Context {
        let mut ctx = Context::new();
        ctx.set_var("task", "login").unwrap();
        ctx.set_var("meta", json!({"priority": 3, "tags": ["a", "b"]}))
            .unwrap();
        ctx.set_var("empty", serde_json::Value::Null).unwrap();
        ctx.set_var("requirement", json!({"summary": "auth"}))
            .unwrap();
        ctx
    }

    #[test]
    fn renders_vars_and_nested_paths() {
        let template =
            PromptTemplate::parse("任务：{{ task }}\n需求：{{requirement.summary}}").unwrap();

        assert_eq!(
            template.render(&context()).unwrap(),
            "任务：login\n需求：auth"
        );
    }

    #[test]
    fn renders_supported_value_types() {
        let template = PromptTemplate::parse("{{meta.priority}}|{{meta.tags}}|{{empty}}").unwrap();

        assert_eq!(template.render(&context()).unwrap(), "3|[\"a\",\"b\"]|");
    }

    #[test]
    fn renders_input_values() {
        let template =
            PromptTemplate::parse("kind={{input.kind}} sections={{input.sections}}").unwrap();
        let ctx = Context::new();
        assert_eq!(
            template
                .render_with_input(&ctx, &json!({"kind": "file", "sections": ["a", "b"]}))
                .unwrap(),
            "kind=file sections=[\"a\",\"b\"]"
        );
    }

    #[test]
    fn fails_on_missing_variable() {
        let template = PromptTemplate::parse("{{missing}}").unwrap();
        let error = template.render(&context()).unwrap_err();

        assert!(matches!(
            error,
            TemplateError::Variable(VariableError::Unknown(_))
        ));
    }

    #[test]
    fn fails_on_unclosed_variable() {
        let error = PromptTemplate::parse("{{task").unwrap_err();
        assert!(matches!(error, TemplateError::UnclosedVariable(_)));
    }

    #[test]
    fn fails_on_empty_variable() {
        let error = PromptTemplate::parse("{{  }}").unwrap_err();
        assert!(matches!(error, TemplateError::EmptyVariable));
    }
}
