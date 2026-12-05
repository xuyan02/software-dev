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

/// A template with `{{ expression }}` substitutions and `{{for}}...{{end}}` loops.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Template {
    source: String,
    parts: Vec<TemplatePart>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TemplatePart {
    Literal(String),
    Expression(Expr),
    For {
        var: String,
        iterable: Expr,
        body: Vec<TemplatePart>,
    },
}

impl Template {
    pub fn parse(input: impl Into<String>) -> Result<Self, TemplateError> {
        let source = input.into();
        let (parts, position, ended) = parse_text_until(&source, 0, false)?;

        if ended {
            return Err(TemplateError::Parse {
                position,
                message: "unexpected {{end}}".to_owned(),
            });
        }

        Ok(Self { source, parts })
    }

    pub fn as_str(&self) -> &str {
        &self.source
    }

    pub fn render(&self, variables: &dyn VariableSet) -> Result<String, TemplateError> {
        let mut output = String::with_capacity(self.source.len());
        render_text_parts(&self.parts, variables, &mut output)?;
        Ok(output)
    }
}

fn parse_text_until(
    input: &str,
    mut position: usize,
    in_for: bool,
) -> Result<(Vec<TemplatePart>, usize, bool), TemplateError> {
    let mut parts = Vec::new();
    let mut literal = String::new();

    loop {
        if position >= input.len() {
            if in_for {
                return Err(TemplateError::Parse {
                    position,
                    message: "unterminated for-loop, expected {{end}}".to_owned(),
                });
            }

            if !literal.is_empty() {
                parts.push(TemplatePart::Literal(literal));
            }

            return Ok((parts, position, false));
        }

        if input[position..].starts_with("{{") {
            if !literal.is_empty() {
                parts.push(TemplatePart::Literal(std::mem::take(&mut literal)));
            }

            let tag_start = position;
            let content_start = position + 2;
            let end = input[content_start..]
                .find("}}")
                .map(|offset| content_start + offset)
                .ok_or(TemplateError::UnclosedVariable(tag_start))?;
            let raw = &input[content_start..end];
            let content = raw.trim();
            position = end + 2;

            if content.is_empty() {
                return Err(TemplateError::EmptyVariable);
            }

            if content == "end" {
                if in_for {
                    return Ok((parts, position, true));
                }

                return Err(TemplateError::Parse {
                    position,
                    message: "unexpected {{end}}".to_owned(),
                });
            }

            let trimmed_start = raw.len() - raw.trim_start().len();
            let expression_offset = content_start + trimmed_start;

            if let Some(rest) = content.strip_prefix("for ") {
                let (var, expression) =
                    rest.split_once(" in ")
                        .ok_or_else(|| TemplateError::Parse {
                            position: expression_offset,
                            message: "expected `for <name> in <expression>`".to_owned(),
                        })?;

                let var = var.trim();
                if !is_identifier(var) {
                    return Err(TemplateError::Parse {
                        position: expression_offset,
                        message: format!("invalid for-loop variable `{var}`"),
                    });
                }

                let expression_leading = expression.len() - expression.trim_start().len();
                let expression_offset = expression_offset
                    + "for ".len()
                    + var.len()
                    + " in ".len()
                    + expression_leading;
                let iterable = ExprParser::new_at(expression.trim(), expression_offset).parse()?;

                let (body, next_position, ended) = parse_text_until(input, position, true)?;
                if !ended {
                    return Err(TemplateError::Parse {
                        position: next_position,
                        message: "unterminated for-loop, expected {{end}}".to_owned(),
                    });
                }

                position = next_position;
                parts.push(TemplatePart::For {
                    var: var.to_owned(),
                    iterable,
                    body,
                });
            } else {
                parts.push(TemplatePart::Expression(
                    ExprParser::new_at(content, expression_offset).parse()?,
                ));
            }
        } else {
            let ch = input[position..]
                .chars()
                .next()
                .expect("position is within input");
            literal.push(ch);
            position += ch.len_utf8();
        }
    }
}

fn render_text_parts(
    parts: &[TemplatePart],
    variables: &dyn VariableSet,
    output: &mut String,
) -> Result<(), TemplateError> {
    for part in parts {
        match part {
            TemplatePart::Literal(text) => output.push_str(text),
            TemplatePart::Expression(expr) => {
                let value = eval(expr, variables)?;
                output.push_str(&render_value(&value)?);
            }
            TemplatePart::For {
                var,
                iterable,
                body,
            } => {
                let value = eval(iterable, variables)?;
                let items = value
                    .as_array()
                    .ok_or_else(|| TemplateError::Type("for-loop expects an array".into()))?;

                for item in items {
                    let scope = LocalScope {
                        parent: variables,
                        name: var,
                        value: item,
                    };
                    render_text_parts(body, &scope, output)?;
                }
            }
        }
    }

    Ok(())
}

struct LocalScope<'a> {
    parent: &'a dyn VariableSet,
    name: &'a str,
    value: &'a Value,
}

impl VariableSet for LocalScope<'_> {
    fn get(&self, name: &str) -> Option<Value> {
        if name == self.name {
            Some(self.value.clone())
        } else {
            self.parent.get(name)
        }
    }
}

fn is_identifier(value: &str) -> bool {
    let mut chars = value.chars();
    let Some(first) = chars.next() else {
        return false;
    };

    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }

    chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}
