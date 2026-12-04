//! A template: literal text with `{{ expression }}` substitutions, and the lookup a
//! substitution is resolved against.

use data_core::Value;

use crate::TemplateError;
use crate::eval::{eval, render_value};
use crate::expr::{Expr, ExprParser};

/// Root variable lookup for templates.
///
/// Implementations resolve only the first identifier of an expression. Member
/// access (`a.b`, `a[0]`) is evaluated by the template system.
pub trait VariableSet {
    fn get(&self, name: &str) -> Option<Value>;
}

impl VariableSet for Value {
    fn get(&self, name: &str) -> Option<Value> {
        self.as_object()?.get(name).cloned()
    }
}

/// A template with `{{ expression }}` substitutions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Template {
    source: String,
    parts: Vec<TemplatePart>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TemplatePart {
    Literal(String),
    Expression(Expr),
}

impl Template {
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
            // `Parse { position }` is reported against the template text as a whole, like
            // `UnclosedVariable`, so a caller that holds the prompt file can point at the
            // character that failed. The expression is parsed from its trimmed text, so the
            // parser has to be told where that text starts.
            let trimmed_start = after[..end].len() - after[..end].trim_start().len();
            let expression_offset = absolute_start + 2 + trimmed_start;

            parts.push(TemplatePart::Expression(
                ExprParser::new_at(raw, expression_offset).parse()?,
            ));
            rest = &after[end + 2..];
        }

        if !rest.is_empty() {
            parts.push(TemplatePart::Literal(rest.to_owned()));
        }

        Ok(Self { source, parts })
    }

    pub fn as_str(&self) -> &str {
        &self.source
    }

    pub fn render(&self, variables: &dyn VariableSet) -> Result<String, TemplateError> {
        let mut output = String::with_capacity(self.source.len());

        for part in &self.parts {
            match part {
                TemplatePart::Literal(text) => output.push_str(text),
                TemplatePart::Expression(expr) => {
                    let value = eval(expr, variables)?;
                    output.push_str(&render_value(&value)?);
                }
            }
        }

        Ok(output)
    }
}
