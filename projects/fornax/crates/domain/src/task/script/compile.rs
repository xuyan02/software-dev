//! Tree + scope to a compiled program.
//!
//! Resolves everything a script names: the stage variables and their types, the roles, the
//! builtins (`count_*`, `active_actors`), the task and event fields, and the workflows a
//! `create_issue` may refer to. The result is what the interpreter runs, so every rule the
//! evaluator relies on is decided here: the evaluator matches on shapes, it does not re-check them.

use std::collections::BTreeSet;

use super::ast::{CompareOp, Expression, ExpressionKind, PathRoot, Statement};
use super::lexer::{TokenKind, lex};
use super::limits::{MAX_SOURCE_BYTES, check_expression, check_program};
use super::parser::Parser;
use super::syntax::{
    CompiledAction, CompiledExpression, EventAccess, EventFieldSet, ScriptIssue, ScriptScope,
    VarType,
};

pub fn compile_action(
    source: &str,
    scope: &ScriptScope<'_>,
) -> Result<CompiledAction, Vec<ScriptIssue>> {
    if source.len() > MAX_SOURCE_BYTES {
        return Err(vec![ScriptIssue::new(
            "script_source_too_large",
            1,
            1,
            format!("script exceeds {MAX_SOURCE_BYTES} bytes"),
        )]);
    }
    let tokens = lex(source).map_err(|issue| vec![issue])?;
    let mut parser = Parser::new(tokens);
    let statements = parser.program().map_err(|issue| vec![issue])?;
    check_program(&statements).map_err(|issue| vec![issue])?;
    let mut checker = Checker::new(scope);
    checker.check_statements(&statements);
    if !checker.issues.is_empty() {
        return Err(checker.issues);
    }
    Ok(CompiledAction {
        statements,
        reads: checker.reads,
        writes: checker.writes,
    })
}

pub fn compile_condition(
    source: &str,
    scope: &ScriptScope<'_>,
) -> Result<CompiledExpression, Vec<ScriptIssue>> {
    if source.trim().is_empty() {
        return Err(vec![ScriptIssue::new(
            "script_syntax_error",
            1,
            1,
            "on must not be empty",
        )]);
    }
    if source.len() > MAX_SOURCE_BYTES {
        return Err(vec![ScriptIssue::new(
            "script_source_too_large",
            1,
            1,
            format!("script exceeds {MAX_SOURCE_BYTES} bytes"),
        )]);
    }
    let tokens = lex(source).map_err(|issue| vec![issue])?;
    let mut parser = Parser::new(tokens);
    if matches!(
        parser.peek().kind,
        TokenKind::If | TokenKind::Add | TokenKind::LBrace
    ) {
        return Err(vec![ScriptIssue::new(
            "script_statement_not_allowed",
            parser.peek().line,
            parser.peek().column,
            "on accepts an expression, not a statement",
        )]);
    }
    let expression = parser.expression().map_err(|issue| vec![issue])?;
    if !matches!(parser.peek().kind, TokenKind::Eof) {
        let token = parser.peek();
        let code = if matches!(token.kind, TokenKind::Assign | TokenKind::LBrace) {
            "script_statement_not_allowed"
        } else {
            "script_syntax_error"
        };
        return Err(vec![ScriptIssue::new(
            code,
            token.line,
            token.column,
            "unexpected text after the expression",
        )]);
    }

    check_expression(&expression, 1).map_err(|issue| vec![issue])?;
    let mut checker = Checker::new(scope);
    let ty = checker.check_expression(&expression);
    if ty != Some(Type::Bool) && ty.is_some() {
        checker.issues.push(ScriptIssue::new(
            "script_condition_not_boolean",
            expression.line,
            expression.column,
            "on must evaluate to bool",
        ));
    }
    if !checker.issues.is_empty() {
        return Err(checker.issues);
    }
    Ok(CompiledExpression {
        expression,
        reads: checker.reads,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Type {
    Bool,
    Int,
    String,
    StringOptional,
    Null,
    Actor,
    ActorSet,
}

struct Checker<'a> {
    scope: &'a ScriptScope<'a>,
    reads: BTreeSet<String>,
    writes: BTreeSet<String>,
    issues: Vec<ScriptIssue>,
}

impl<'a> Checker<'a> {
    fn new(scope: &'a ScriptScope<'a>) -> Self {
        Self {
            scope,
            reads: BTreeSet::new(),
            writes: BTreeSet::new(),
            issues: Vec::new(),
        }
    }

    fn check_statements(&mut self, statements: &[Statement]) {
        for statement in statements {
            self.check_statement(statement);
        }
    }

    fn check_statement(&mut self, statement: &Statement) {
        match statement {
            Statement::Assign {
                name,
                expression,
                line,
                column,
            } => {
                let value_type = self.check_expression(expression);
                let Some(expected) = self.scope.variables.get(name).copied() else {
                    self.issues.push(ScriptIssue::new(
                        "script_unknown_variable",
                        *line,
                        *column,
                        format!("unknown variable {name:?}"),
                    ));
                    return;
                };
                self.writes.insert(name.clone());
                if let Some(actual) = value_type
                    && actual != type_of(expected)
                {
                    self.issues.push(ScriptIssue::new(
                        "script_type_mismatch",
                        expression.line,
                        expression.column,
                        format!(
                            "cannot assign {} to {name} of type {}",
                            type_name(actual),
                            type_name(type_of(expected))
                        ),
                    ));
                }
            }
            Statement::Add {
                expression,
                name,
                line,
                column,
            } => {
                let value_type = self.check_expression(expression);
                let Some(expected) = self.scope.variables.get(name).copied() else {
                    self.issues.push(ScriptIssue::new(
                        "script_unknown_variable",
                        *line,
                        *column,
                        format!("unknown variable {name:?}"),
                    ));
                    return;
                };
                self.writes.insert(name.clone());
                if expected != VarType::ActorSet {
                    self.issues.push(ScriptIssue::new(
                        "script_type_mismatch",
                        *line,
                        *column,
                        format!("add target {name:?} must be actor_set"),
                    ));
                }
                if let Some(actual) = value_type
                    && actual != Type::Actor
                {
                    self.issues.push(ScriptIssue::new(
                        "script_type_mismatch",
                        expression.line,
                        expression.column,
                        format!("add operand must be actor, got {}", type_name(actual)),
                    ));
                }
            }
            Statement::CreateIssue {
                task_workflow,
                title,
                task_title,
                line,
                column,
                ..
            } => {
                if let Some(workflow) = task_workflow
                    && !(self.scope.known_workflow)(workflow)
                {
                    self.issues.push(ScriptIssue::new(
                        "script_unknown_workflow",
                        *line,
                        *column,
                        format!("create_issue references unknown workflow {workflow:?}"),
                    ));
                }
                // `title` / `task_title` are script string literals, so the body stores them as
                // text and `TitleTemplate::parse` only reads them at publish: the template's
                // `count_children` ids are part of this statement and follow the same rule as the
                // expressions above. An unknown id is not an error at run time - `render_async`
                // counts rows and finds none - so every Issue and child Task of this statement
                // would carry the same number for the life of the workflow, with nothing to show
                // for it. Publish is the last place that still knows the workflow directory.
                let mut counted: BTreeSet<&str> = BTreeSet::new();
                for template in [Some(title), task_title.as_ref()].into_iter().flatten() {
                    counted.extend(template.counted_workflows());
                }
                for workflow in counted {
                    if !(self.scope.known_workflow)(workflow) {
                        self.issues.push(ScriptIssue::new(
                            "script_unknown_workflow",
                            *line,
                            *column,
                            format!(
                                "create_issue title template references unknown workflow {workflow:?}"
                            ),
                        ));
                    }
                }
            }
            Statement::If {
                condition,
                then_branch,
                else_branch,
                line,
                column,
            } => {
                let condition_type = self.check_expression(condition);
                if condition_type != Some(Type::Bool) && condition_type.is_some() {
                    self.issues.push(ScriptIssue::new(
                        "script_condition_not_boolean",
                        *line,
                        *column,
                        "if condition must be bool",
                    ));
                }
                self.check_statements(then_branch);
                if let Some(else_branch) = else_branch {
                    self.check_statements(else_branch);
                }
            }
            Statement::Block(statements) => self.check_statements(statements),
        }
    }

    fn check_expression(&mut self, expression: &Expression) -> Option<Type> {
        match &expression.kind {
            ExpressionKind::Bool(_) => Some(Type::Bool),
            ExpressionKind::Int(_) => Some(Type::Int),
            ExpressionKind::Str(_) => Some(Type::String),
            ExpressionKind::Null => Some(Type::Null),
            ExpressionKind::Variable(name) => match self.scope.variables.get(name) {
                Some(var_type) => {
                    self.reads.insert(name.clone());
                    Some(type_of(*var_type))
                }
                None => {
                    self.issues.push(ScriptIssue::new(
                        "script_unknown_variable",
                        expression.line,
                        expression.column,
                        format!("unknown variable {name:?}"),
                    ));
                    None
                }
            },
            ExpressionKind::Path { root, segments } => {
                self.check_path(*root, segments, expression.line, expression.column)
            }
            ExpressionKind::ActiveActors(role) => {
                if !self.scope.roles.iter().any(|declared| declared == role) {
                    self.issues.push(ScriptIssue::new(
                        "script_unknown_role",
                        expression.line,
                        expression.column,
                        format!("unknown role {role:?}"),
                    ));
                } else if !self.scope.active_roles.iter().any(|active| active == role) {
                    self.issues.push(ScriptIssue::new(
                        "script_role_not_active",
                        expression.line,
                        expression.column,
                        format!("role {role:?} is not active in this stage"),
                    ));
                }
                Some(Type::ActorSet)
            }
            ExpressionKind::CountChildren(workflow)
            | ExpressionKind::CountActiveChildren(workflow)
            | ExpressionKind::CountFailedChildren(workflow)
            | ExpressionKind::CountAbandonedChildren(workflow) => {
                if !(self.scope.known_workflow)(workflow) {
                    self.issues.push(ScriptIssue::new(
                        "script_unknown_workflow",
                        expression.line,
                        expression.column,
                        format!("unknown workflow {workflow:?}"),
                    ));
                }
                Some(Type::Int)
            }
            ExpressionKind::Not(operand) => {
                let operand_type = self.check_expression(operand);
                if operand_type != Some(Type::Bool) && operand_type.is_some() {
                    self.type_mismatch(expression, "not operand must be bool");
                }
                Some(Type::Bool)
            }
            ExpressionKind::And(left, right) | ExpressionKind::Or(left, right) => {
                let left_type = self.check_expression(left);
                let right_type = self.check_expression(right);
                if (left_type != Some(Type::Bool) && left_type.is_some())
                    || (right_type != Some(Type::Bool) && right_type.is_some())
                {
                    self.type_mismatch(expression, "boolean operator operands must be bool");
                }
                Some(Type::Bool)
            }
            ExpressionKind::Compare(operator, left, right) => {
                let left_type = self.check_expression(left);
                let right_type = self.check_expression(right);
                if let (Some(left_type), Some(right_type)) = (left_type, right_type) {
                    let ok = match operator {
                        CompareOp::Eq | CompareOp::Ne => equality_compatible(left_type, right_type),
                        CompareOp::Lt | CompareOp::Le | CompareOp::Gt | CompareOp::Ge => {
                            left_type == Type::Int && right_type == Type::Int
                        }
                        CompareOp::Superset => {
                            left_type == Type::ActorSet && right_type == Type::ActorSet
                        }
                    };
                    if !ok {
                        self.type_mismatch(
                            expression,
                            format!(
                                "cannot compare {} and {} with {}",
                                type_name(left_type),
                                type_name(right_type),
                                compare_name(*operator)
                            ),
                        );
                    }
                }
                Some(Type::Bool)
            }
            ExpressionKind::Add(left, right) | ExpressionKind::Subtract(left, right) => {
                let left_type = self.check_expression(left);
                let right_type = self.check_expression(right);
                if (left_type != Some(Type::Int) && left_type.is_some())
                    || (right_type != Some(Type::Int) && right_type.is_some())
                {
                    self.type_mismatch(expression, "arithmetic operands must be int");
                }
                Some(Type::Int)
            }
            ExpressionKind::Negate(operand) => {
                let operand_type = self.check_expression(operand);
                if operand_type != Some(Type::Int) && operand_type.is_some() {
                    self.type_mismatch(expression, "unary - operand must be int");
                }
                Some(Type::Int)
            }
        }
    }

    fn check_path(
        &mut self,
        root: PathRoot,
        segments: &[String],
        line: usize,
        column: usize,
    ) -> Option<Type> {
        match root {
            PathRoot::Task => match segments {
                [field] if field == "state" => Some(Type::String),
                [field] if field == "title" => Some(Type::String),
                _ => {
                    self.issues.push(ScriptIssue::new(
                        "script_unknown_field",
                        line,
                        column,
                        format!("unknown task field task.{}", segments.join(".")),
                    ));
                    None
                }
            },
            PathRoot::Event => {
                let fields = segments.join(".");
                if self.scope.event == EventAccess::Condition {
                    self.issues.push(ScriptIssue::new(
                        "script_event_field_not_available",
                        line,
                        column,
                        "on cannot read event data",
                    ));
                    return None;
                }
                let available = match (&self.scope.event, field_type(&fields)) {
                    (EventAccess::Operation, Some(Type::Actor)) if fields == "actor" => {
                        Some(Type::Actor)
                    }
                    (EventAccess::Event(EventFieldSet::None), _) => None,
                    (EventAccess::Event(EventFieldSet::TaskStateChanged), Some(Type::String))
                        if fields == "state" =>
                    {
                        Some(Type::String)
                    }
                    (EventAccess::Event(EventFieldSet::ChildCreated), Some(ty))
                        if matches!(
                            fields.as_str(),
                            "child.id" | "child.workflow" | "child.title"
                        ) =>
                    {
                        Some(ty)
                    }
                    (EventAccess::Event(EventFieldSet::ChildStateChanged), Some(ty))
                        if matches!(
                            fields.as_str(),
                            "child.id" | "child.workflow" | "child.state" | "child.result"
                        ) =>
                    {
                        Some(ty)
                    }
                    _ => None,
                };
                if let Some(ty) = available {
                    return Some(ty);
                }
                let code = if field_type(&fields).is_some() {
                    "script_event_field_not_available"
                } else {
                    "script_unknown_field"
                };
                self.issues.push(ScriptIssue::new(
                    code,
                    line,
                    column,
                    format!("event field event.{fields} is not available here"),
                ));
                None
            }
        }
    }

    fn type_mismatch(&mut self, expression: &Expression, message: impl Into<String>) {
        self.issues.push(ScriptIssue::new(
            "script_type_mismatch",
            expression.line,
            expression.column,
            message,
        ));
    }
}

fn type_of(var_type: VarType) -> Type {
    match var_type {
        VarType::Bool => Type::Bool,
        VarType::String => Type::String,
        VarType::Int => Type::Int,
        VarType::ActorSet => Type::ActorSet,
    }
}

fn field_type(path: &str) -> Option<Type> {
    Some(match path {
        "actor" => Type::Actor,
        "state" => Type::String,
        "child.id" | "child.workflow" | "child.title" | "child.state" => Type::String,
        "child.result" => Type::StringOptional,
        _ => return None,
    })
}

fn equality_compatible(left: Type, right: Type) -> bool {
    let optional = |ty: Type| matches!(ty, Type::StringOptional | Type::Null);
    if optional(left) || optional(right) {
        matches!(
            (left, right),
            (
                Type::String | Type::StringOptional | Type::Null,
                Type::String | Type::StringOptional | Type::Null
            )
        )
    } else {
        matches!(
            (left, right),
            (Type::Bool, Type::Bool) | (Type::Int, Type::Int) | (Type::String, Type::String)
        )
    }
}

fn type_name(ty: Type) -> &'static str {
    match ty {
        Type::Bool => "bool",
        Type::Int => "int",
        Type::String => "string",
        Type::StringOptional => "string?",
        Type::Null => "null",
        Type::Actor => "actor",
        Type::ActorSet => "actor_set",
    }
}

fn compare_name(operator: CompareOp) -> &'static str {
    match operator {
        CompareOp::Eq => "==",
        CompareOp::Ne => "!=",
        CompareOp::Lt => "<",
        CompareOp::Le => "<=",
        CompareOp::Gt => ">",
        CompareOp::Ge => ">=",
        CompareOp::Superset => "⊇",
    }
}
