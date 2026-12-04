//! The workflow script language.
//!
//! One lexer and expression grammar serve two modes: statement programs for
//! `action`, and boolean expressions for transition `on`. The compiler resolves
//! variables, types, roles and workflow references; runtime evaluation is a
//! pure function of the task snapshot and the current stage variables.

use crate::ChildState;
use crate::{TaskIssueCreate, TaskIssueTask, TaskState};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

use super::definition::{TitleContext, TitleTemplate};

pub const MAX_SOURCE_BYTES: usize = 16 * 1024;
/// How deep a script may nest, counted by the parser as it recurses (`()`/`{}` nesting, the
/// `not` / `-` prefix chains, and the `else if` chain, which is a recursion of its own) and by the
/// AST depth check for the operator chains the parser builds iteratively. Both sides use this one
/// number, so "it parses" means "walking it is bounded".
pub const MAX_DEPTH: usize = 32;
pub const MAX_STATEMENTS: usize = 1024;

/// The value type of a stage variable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VarType {
    Bool,
    String,
    Int,
    ActorSet,
}

impl VarType {
    pub fn default_value(self) -> VariableValue {
        match self {
            Self::Bool => VariableValue::Bool(false),
            Self::String => VariableValue::String(String::new()),
            Self::Int => VariableValue::Int(0),
            Self::ActorSet => VariableValue::ActorSet(BTreeSet::new()),
        }
    }
}

/// A persisted stage variable value.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum VariableValue {
    Bool(bool),
    String(String),
    Int(i64),
    ActorSet(BTreeSet<Uuid>),
}

impl VariableValue {
    pub fn var_type(&self) -> VarType {
        match self {
            Self::Bool(_) => VarType::Bool,
            Self::String(_) => VarType::String,
            Self::Int(_) => VarType::Int,
            Self::ActorSet(_) => VarType::ActorSet,
        }
    }
}

impl Serialize for VariableValue {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Bool(value) => serializer.serialize_bool(*value),
            Self::String(value) => serializer.serialize_str(value),
            Self::Int(value) => serializer.serialize_i64(*value),
            Self::ActorSet(values) => values
                .iter()
                .map(|value| value.to_string())
                .collect::<Vec<_>>()
                .serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for VariableValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        match value {
            serde_json::Value::Bool(value) => Ok(Self::Bool(value)),
            serde_json::Value::String(value) => Ok(Self::String(value)),
            serde_json::Value::Number(number) => number
                .as_i64()
                .map(Self::Int)
                .ok_or_else(|| serde::de::Error::custom("variable integer is out of range")),
            serde_json::Value::Array(values) => values
                .into_iter()
                .map(|value| {
                    value
                        .as_str()
                        .ok_or_else(|| serde::de::Error::custom("actor set must contain strings"))?
                        .parse::<Uuid>()
                        .map_err(|error| serde::de::Error::custom(error.to_string()))
                })
                .collect::<Result<BTreeSet<_>, _>>()
                .map(Self::ActorSet),
            _ => Err(serde::de::Error::custom(
                "variable must be a boolean, integer, string or actor set",
            )),
        }
    }
}

/// Which trigger's event fields a script may read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventAccess {
    /// `on`: no event data at all.
    Condition,
    /// An operation action: only `event.actor`.
    Operation,
    /// An event action: the fields published by that event.
    Event(EventFieldSet),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventFieldSet {
    None,
    TaskStateChanged,
    ChildCreated,
    ChildStateChanged,
}

/// A compile-time view of the stage in which a script runs.
pub struct ScriptScope<'a> {
    pub variables: &'a BTreeMap<String, VarType>,
    pub roles: &'a [String],
    pub active_roles: &'a [String],
    pub known_workflow: &'a dyn Fn(&str) -> bool,
    pub event: EventAccess,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptIssue {
    pub code: &'static str,
    pub message: String,
    pub line: usize,
    pub column: usize,
}

impl ScriptIssue {
    fn new(code: &'static str, line: usize, column: usize, message: impl Into<String>) -> Self {
        Self {
            code,
            message: format!("line {line}, column {column}: {}", message.into()),
            line,
            column,
        }
    }
}

#[derive(Debug, Clone)]
pub struct CompiledAction {
    statements: Vec<Statement>,
    pub reads: BTreeSet<String>,
    pub writes: BTreeSet<String>,
}

#[derive(Debug, Clone)]
pub struct CompiledExpression {
    expression: Expression,
    pub reads: BTreeSet<String>,
}

/// The reserved words of the language. Variables may not use these names.
pub const RESERVED: &[&str] = &[
    "if",
    "else",
    "add",
    "to",
    "and",
    "or",
    "not",
    "true",
    "false",
    "null",
    "task",
    "event",
    "active_actors",
    "count_children",
    "count_active_children",
    "count_failed_children",
    "count_abandoned_children",
    "create_issue",
    "result",
];

pub fn is_reserved(name: &str) -> bool {
    RESERVED.contains(&name)
}

fn is_workflow_id(value: &str) -> bool {
    let mut chars = value.chars();
    matches!(chars.next(), Some(first) if first.is_ascii_lowercase())
        && chars.all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_')
}

/// A `create_issue` title template, refused at publish when rendering it could only fail.
///
/// `TitleTemplate::parse` already refuses the syntax and the source-length/offset bounds;
/// `render_problem` adds the render-time rules (`build`) that the template itself decides, so
/// `create_issue(kind = 'bug', title = '')` is a publish error (`script_invalid_title`) instead
/// of a workflow that fails the first time the action runs.
fn issue_title_template(source: String, keyword: &Token) -> Result<TitleTemplate, ScriptIssue> {
    let title = TitleTemplate::parse(source).map_err(|error| {
        ScriptIssue::new("script_invalid_title", keyword.line, keyword.column, error)
    })?;
    if let Some((_, reason)) = title.render_problem() {
        return Err(ScriptIssue::new(
            "script_invalid_title",
            keyword.line,
            keyword.column,
            reason,
        ));
    }
    Ok(title)
}

// ---------------------------------------------------------------------------
// Lexer
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
enum TokenKind {
    Ident(String),
    Int(i64),
    Str(String),
    True,
    False,
    Null,
    If,
    Else,
    Add,
    To,
    And,
    Or,
    Not,
    Task,
    Event,
    ActiveActors,
    CountChildren,
    CountActiveChildren,
    CountFailedChildren,
    CountAbandonedChildren,
    CreateIssue,
    LParen,
    RParen,
    LBrace,
    RBrace,
    Comma,
    Dot,
    Assign,
    Plus,
    Minus,
    EqEq,
    NotEq,
    Lt,
    Le,
    Gt,
    Ge,
    Superset,
    Eof,
}

#[derive(Debug, Clone)]
struct Token {
    kind: TokenKind,
    line: usize,
    column: usize,
}

fn lex(source: &str) -> Result<Vec<Token>, ScriptIssue> {
    let source = source.strip_prefix('\u{feff}').unwrap_or(source);
    let chars: Vec<char> = source.chars().collect();
    let mut tokens = Vec::new();
    let mut index = 0;
    let mut line = 1;
    let mut column = 1;

    let advance = |ch: char, line: &mut usize, column: &mut usize| {
        if ch == '\n' {
            *line += 1;
            *column = 1;
        } else {
            *column += 1;
        }
    };

    while index < chars.len() {
        let ch = chars[index];
        if ch.is_whitespace() {
            advance(ch, &mut line, &mut column);
            index += 1;
            continue;
        }
        if ch == '/' && chars.get(index + 1) == Some(&'/') {
            while index < chars.len() && chars[index] != '\n' {
                advance(chars[index], &mut line, &mut column);
                index += 1;
            }
            continue;
        }

        let token_line = line;
        let token_column = column;
        let single = |kind: TokenKind| Token {
            kind,
            line: token_line,
            column: token_column,
        };

        if ch.is_ascii_lowercase() {
            let mut text = String::new();
            while index < chars.len() {
                let current = chars[index];
                if current.is_ascii_lowercase() || current.is_ascii_digit() || current == '_' {
                    text.push(current);
                    advance(current, &mut line, &mut column);
                    index += 1;
                } else {
                    break;
                }
            }
            let kind = match text.as_str() {
                "true" => TokenKind::True,
                "false" => TokenKind::False,
                "null" => TokenKind::Null,
                "if" => TokenKind::If,
                "else" => TokenKind::Else,
                "add" => TokenKind::Add,
                "to" => TokenKind::To,
                "and" => TokenKind::And,
                "or" => TokenKind::Or,
                "not" => TokenKind::Not,
                "task" => TokenKind::Task,
                "event" => TokenKind::Event,
                "active_actors" => TokenKind::ActiveActors,
                "count_children" => TokenKind::CountChildren,
                "count_active_children" => TokenKind::CountActiveChildren,
                "count_failed_children" => TokenKind::CountFailedChildren,
                "count_abandoned_children" => TokenKind::CountAbandonedChildren,
                "create_issue" => TokenKind::CreateIssue,
                _ => TokenKind::Ident(text),
            };
            tokens.push(single(kind));
            continue;
        }

        if ch.is_ascii_digit() {
            let mut text = String::new();
            while index < chars.len() && chars[index].is_ascii_digit() {
                text.push(chars[index]);
                advance(chars[index], &mut line, &mut column);
                index += 1;
            }
            if text.len() > 1 && text.starts_with('0') {
                return Err(ScriptIssue::new(
                    "script_syntax_error",
                    token_line,
                    token_column,
                    "integer literal must not have leading zeroes",
                ));
            }
            let value = text.parse::<i64>().map_err(|_| {
                ScriptIssue::new(
                    "script_syntax_error",
                    token_line,
                    token_column,
                    "integer literal is out of range",
                )
            })?;
            tokens.push(single(TokenKind::Int(value)));
            continue;
        }

        if ch == '\'' {
            advance(ch, &mut line, &mut column);
            index += 1;
            let mut text = String::new();
            let mut closed = false;
            while index < chars.len() {
                let current = chars[index];
                if current == '\'' {
                    advance(current, &mut line, &mut column);
                    index += 1;
                    closed = true;
                    break;
                }
                if current == '\n' {
                    return Err(ScriptIssue::new(
                        "script_syntax_error",
                        token_line,
                        token_column,
                        "string literal must not contain a newline",
                    ));
                }
                if current == '\\' {
                    let Some(&escaped) = chars.get(index + 1) else {
                        break;
                    };
                    let value = match escaped {
                        '\\' => '\\',
                        '\'' => '\'',
                        'n' => '\n',
                        'r' => '\r',
                        't' => '\t',
                        other => {
                            return Err(ScriptIssue::new(
                                "script_syntax_error",
                                line,
                                column,
                                format!("unknown string escape \\{other}"),
                            ));
                        }
                    };
                    text.push(value);
                    advance(current, &mut line, &mut column);
                    advance(escaped, &mut line, &mut column);
                    index += 2;
                    continue;
                }
                text.push(current);
                advance(current, &mut line, &mut column);
                index += 1;
            }
            if !closed {
                return Err(ScriptIssue::new(
                    "script_syntax_error",
                    token_line,
                    token_column,
                    "unterminated string literal",
                ));
            }
            tokens.push(single(TokenKind::Str(text)));
            continue;
        }

        let next = chars.get(index + 1).copied();
        let (kind, width) = match ch {
            '(' => (TokenKind::LParen, 1),
            ')' => (TokenKind::RParen, 1),
            '{' => (TokenKind::LBrace, 1),
            '}' => (TokenKind::RBrace, 1),
            ',' => (TokenKind::Comma, 1),
            '.' => (TokenKind::Dot, 1),
            '+' => (TokenKind::Plus, 1),
            '-' => (TokenKind::Minus, 1),
            '⊇' => (TokenKind::Superset, 1),
            '=' if next == Some('=') => (TokenKind::EqEq, 2),
            '=' => (TokenKind::Assign, 1),
            '!' if next == Some('=') => (TokenKind::NotEq, 2),
            '<' if next == Some('=') => (TokenKind::Le, 2),
            '<' => (TokenKind::Lt, 1),
            '>' if next == Some('=') => (TokenKind::Ge, 2),
            '>' => (TokenKind::Gt, 1),
            other => {
                return Err(ScriptIssue::new(
                    "script_syntax_error",
                    token_line,
                    token_column,
                    format!("unexpected character {other:?}"),
                ));
            }
        };
        for _ in 0..width {
            advance(chars[index], &mut line, &mut column);
            index += 1;
        }
        tokens.push(single(kind));
    }

    tokens.push(Token {
        kind: TokenKind::Eof,
        line,
        column,
    });
    Ok(tokens)
}

// ---------------------------------------------------------------------------
// Syntax tree
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Expression {
    kind: ExpressionKind,
    line: usize,
    column: usize,
}

#[derive(Debug, Clone)]
enum ExpressionKind {
    Bool(bool),
    Int(i64),
    Str(String),
    Null,
    Variable(String),
    Path {
        root: PathRoot,
        segments: Vec<String>,
    },
    ActiveActors(String),
    CountChildren(String),
    CountActiveChildren(String),
    CountFailedChildren(String),
    CountAbandonedChildren(String),
    Not(Box<Expression>),
    And(Box<Expression>, Box<Expression>),
    Or(Box<Expression>, Box<Expression>),
    Compare(CompareOp, Box<Expression>, Box<Expression>),
    Add(Box<Expression>, Box<Expression>),
    Subtract(Box<Expression>, Box<Expression>),
    Negate(Box<Expression>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PathRoot {
    Task,
    Event,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CompareOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Superset,
}

#[derive(Debug, Clone)]
enum Statement {
    Assign {
        name: String,
        expression: Expression,
        line: usize,
        column: usize,
    },
    Add {
        expression: Expression,
        name: String,
        line: usize,
        column: usize,
    },
    CreateIssue {
        kind: String,
        title: TitleTemplate,
        description: String,
        relation: String,
        pool: Option<String>,
        task_workflow: Option<String>,
        task_title: Option<TitleTemplate>,
        line: usize,
        column: usize,
    },
    If {
        condition: Expression,
        then_branch: Vec<Statement>,
        else_branch: Option<Vec<Statement>>,
        line: usize,
        column: usize,
    },
    Block(Vec<Statement>),
}

struct Parser {
    tokens: Vec<Token>,
    index: usize,
    depth: usize,
    statements: usize,
}

impl Parser {
    fn new(tokens: Vec<Token>) -> Self {
        Self {
            tokens,
            index: 0,
            depth: 0,
            statements: 0,
        }
    }

    fn peek(&self) -> &Token {
        &self.tokens[self.index]
    }

    fn next(&mut self) -> Token {
        let token = self.tokens[self.index].clone();
        if !matches!(token.kind, TokenKind::Eof) {
            self.index += 1;
        }
        token
    }

    fn eat(&mut self, kind: &TokenKind) -> bool {
        if std::mem::discriminant(&self.peek().kind) == std::mem::discriminant(kind) {
            self.next();
            true
        } else {
            false
        }
    }

    fn expect(&mut self, kind: &TokenKind, what: &str) -> Result<Token, ScriptIssue> {
        let token = self.peek().clone();
        if std::mem::discriminant(&token.kind) == std::mem::discriminant(kind) {
            Ok(self.next())
        } else {
            Err(ScriptIssue::new(
                "script_syntax_error",
                token.line,
                token.column,
                format!("expected {what}"),
            ))
        }
    }

    fn enter_depth(&mut self, line: usize, column: usize) -> Result<(), ScriptIssue> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(ScriptIssue::new(
                "script_too_deep",
                line,
                column,
                format!("script nesting exceeds {MAX_DEPTH}"),
            ));
        }
        Ok(())
    }

    fn leave_depth(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    fn count_statement(&mut self, line: usize, column: usize) -> Result<(), ScriptIssue> {
        self.statements += 1;
        if self.statements > MAX_STATEMENTS {
            return Err(ScriptIssue::new(
                "script_too_many_statements",
                line,
                column,
                format!("a program may contain at most {MAX_STATEMENTS} statements"),
            ));
        }
        Ok(())
    }

    fn program(&mut self) -> Result<Vec<Statement>, ScriptIssue> {
        let mut statements = Vec::new();
        while !matches!(self.peek().kind, TokenKind::Eof) {
            statements.push(self.statement()?);
        }
        Ok(statements)
    }

    fn statement(&mut self) -> Result<Statement, ScriptIssue> {
        let token = self.peek().clone();
        self.count_statement(token.line, token.column)?;
        match token.kind {
            TokenKind::LBrace => self.block(),
            TokenKind::If => self.if_statement(),
            TokenKind::Add => self.add_statement(),
            TokenKind::CreateIssue => self.create_issue_statement(),
            TokenKind::Ident(ref name) => {
                let name = name.clone();
                self.next();
                if !self.eat(&TokenKind::Assign) {
                    return Err(ScriptIssue::new(
                        "script_statement_not_allowed",
                        token.line,
                        token.column,
                        "a bare expression is not a statement",
                    ));
                }
                let expression = self.expression()?;
                Ok(Statement::Assign {
                    name,
                    expression,
                    line: token.line,
                    column: token.column,
                })
            }
            _ => Err(ScriptIssue::new(
                "script_syntax_error",
                token.line,
                token.column,
                "expected a statement",
            )),
        }
    }

    fn block(&mut self) -> Result<Statement, ScriptIssue> {
        let open = self.expect(&TokenKind::LBrace, "{")?;
        self.enter_depth(open.line, open.column)?;
        let mut statements = Vec::new();
        while !matches!(self.peek().kind, TokenKind::RBrace | TokenKind::Eof) {
            statements.push(self.statement()?);
        }
        if matches!(self.peek().kind, TokenKind::Eof) {
            return Err(ScriptIssue::new(
                "script_syntax_error",
                open.line,
                open.column,
                "unclosed block",
            ));
        }
        self.next();
        self.leave_depth();
        Ok(Statement::Block(statements))
    }

    fn if_statement(&mut self) -> Result<Statement, ScriptIssue> {
        let keyword = self.expect(&TokenKind::If, "if")?;
        let condition = self.expression()?;
        let then_branch = self.block_statements()?;
        let else_branch = if self.eat(&TokenKind::Else) {
            if matches!(self.peek().kind, TokenKind::If) {
                // `else if` recurses here rather than through `statement`, and the branch it
                // opens is not a `{}` block either: the condition's expression chain has already
                // left its depth (`expression` / `block` both `leave_depth` before this), so an
                // uncounted recursion here kept `MAX_DEPTH` at the baseline for the whole chain.
                // Each link costs `else if true{}` - 14 bytes - so 16 KiB bought ~1100 links, each
                // with its own frames while parsing and one per later walk of the AST. It pays the
                // same budget `not` and `-` do, for the same reason.
                let token = self.peek().clone();
                self.enter_depth(token.line, token.column)?;
                let nested = self.if_statement();
                self.leave_depth();
                Some(vec![nested?])
            } else {
                Some(self.block_statements()?)
            }
        } else {
            None
        };
        Ok(Statement::If {
            condition,
            then_branch,
            else_branch,
            line: keyword.line,
            column: keyword.column,
        })
    }

    fn block_statements(&mut self) -> Result<Vec<Statement>, ScriptIssue> {
        match self.block()? {
            Statement::Block(statements) => Ok(statements),
            _ => unreachable!(),
        }
    }

    fn add_statement(&mut self) -> Result<Statement, ScriptIssue> {
        let keyword = self.expect(&TokenKind::Add, "add")?;
        let expression = self.expression()?;
        self.expect(&TokenKind::To, "to")?;
        let target = self.peek().clone();
        let TokenKind::Ident(name) = target.kind else {
            return Err(ScriptIssue::new(
                "script_syntax_error",
                target.line,
                target.column,
                "expected a variable after to",
            ));
        };
        self.next();
        Ok(Statement::Add {
            expression,
            name,
            line: keyword.line,
            column: keyword.column,
        })
    }

    fn create_issue_statement(&mut self) -> Result<Statement, ScriptIssue> {
        let keyword = self.expect(&TokenKind::CreateIssue, "create_issue")?;
        self.expect(&TokenKind::LParen, "(")?;
        let mut kind: Option<String> = None;
        let mut title: Option<String> = None;
        let mut description: Option<String> = None;
        let mut relation: Option<String> = None;
        let mut pool: Option<String> = None;
        let mut task_workflow: Option<String> = None;
        let mut task_title: Option<String> = None;
        loop {
            if self.eat(&TokenKind::RParen) {
                break;
            }
            let key_token = self.peek().clone();
            let TokenKind::Ident(key) = key_token.kind else {
                return Err(ScriptIssue::new(
                    "script_syntax_error",
                    key_token.line,
                    key_token.column,
                    "create_issue arguments are named, for example kind = 'question'",
                ));
            };
            self.next();
            self.expect(&TokenKind::Assign, "=")?;
            let value_token = self.peek().clone();
            let TokenKind::Str(value) = value_token.kind else {
                return Err(ScriptIssue::new(
                    "script_syntax_error",
                    value_token.line,
                    value_token.column,
                    "create_issue arguments must be string literals",
                ));
            };
            self.next();
            let slot = match key.as_str() {
                "kind" => &mut kind,
                "title" => &mut title,
                "description" => &mut description,
                "relation" => &mut relation,
                "pool" => &mut pool,
                "task_workflow" => &mut task_workflow,
                "task_title" => &mut task_title,
                other => {
                    return Err(ScriptIssue::new(
                        "script_unknown_argument",
                        key_token.line,
                        key_token.column,
                        format!("unknown create_issue argument {other:?}"),
                    ));
                }
            };
            if slot.replace(value).is_some() {
                return Err(ScriptIssue::new(
                    "script_duplicate_argument",
                    key_token.line,
                    key_token.column,
                    format!("duplicate create_issue argument {key:?}"),
                ));
            }
            if !self.eat(&TokenKind::Comma) {
                self.expect(&TokenKind::RParen, ")")?;
                break;
            }
        }
        let kind = kind.ok_or_else(|| {
            ScriptIssue::new(
                "script_missing_argument",
                keyword.line,
                keyword.column,
                "create_issue requires kind",
            )
        })?;
        let title = title.ok_or_else(|| {
            ScriptIssue::new(
                "script_missing_argument",
                keyword.line,
                keyword.column,
                "create_issue requires title",
            )
        })?;
        if crate::IssueKind::parse(&kind).is_none() {
            return Err(ScriptIssue::new(
                "script_invalid_issue_kind",
                keyword.line,
                keyword.column,
                format!("unknown issue kind {kind:?}"),
            ));
        }
        let relation = relation.unwrap_or_else(|| "clarifies".to_string());
        if crate::TaskLinkRelation::parse(&relation).is_none() {
            return Err(ScriptIssue::new(
                "script_invalid_link_relation",
                keyword.line,
                keyword.column,
                format!("unknown link relation {relation:?}"),
            ));
        }
        if let Some(pool) = &pool
            && crate::IssuePool::parse(pool).is_none()
        {
            return Err(ScriptIssue::new(
                "script_invalid_issue_pool",
                keyword.line,
                keyword.column,
                format!("unknown issue pool {pool:?}"),
            ));
        }
        let title = issue_title_template(title, &keyword)?;
        let (task_workflow, task_title) = match (task_workflow, task_title) {
            (None, None) => (None, None),
            (Some(workflow), Some(title)) => {
                if !is_workflow_id(&workflow) {
                    return Err(ScriptIssue::new(
                        "script_invalid_workflow_id",
                        keyword.line,
                        keyword.column,
                        format!("workflow id {workflow:?} must match [a-z][a-z0-9_]*"),
                    ));
                }
                let title = issue_title_template(title, &keyword)?;
                (Some(workflow), Some(title))
            }
            _ => {
                return Err(ScriptIssue::new(
                    "script_incomplete_task",
                    keyword.line,
                    keyword.column,
                    "task_workflow and task_title must be provided together",
                ));
            }
        };
        Ok(Statement::CreateIssue {
            kind,
            title,
            description: description.unwrap_or_default(),
            relation,
            pool,
            task_workflow,
            task_title,
            line: keyword.line,
            column: keyword.column,
        })
    }

    fn expression(&mut self) -> Result<Expression, ScriptIssue> {
        let token = self.peek().clone();
        self.enter_depth(token.line, token.column)?;
        let result = self.or_expression();
        self.leave_depth();
        result
    }

    fn or_expression(&mut self) -> Result<Expression, ScriptIssue> {
        let mut left = self.and_expression()?;
        while matches!(self.peek().kind, TokenKind::Or) {
            let token = self.next();
            let right = self.and_expression()?;
            left = Expression {
                kind: ExpressionKind::Or(Box::new(left), Box::new(right)),
                line: token.line,
                column: token.column,
            };
        }
        Ok(left)
    }

    fn and_expression(&mut self) -> Result<Expression, ScriptIssue> {
        let mut left = self.not_expression()?;
        while matches!(self.peek().kind, TokenKind::And) {
            let token = self.next();
            let right = self.not_expression()?;
            left = Expression {
                kind: ExpressionKind::And(Box::new(left), Box::new(right)),
                line: token.line,
                column: token.column,
            };
        }
        Ok(left)
    }

    fn not_expression(&mut self) -> Result<Expression, ScriptIssue> {
        if matches!(self.peek().kind, TokenKind::Not) {
            let token = self.next();
            // Each `not` is one more frame of this function, so it pays into the same budget
            // `expression` and `block` use: `MAX_SOURCE_BYTES` alone leaves room for thousands of
            // prefix operators, i.e. thousands of frames before any post-parse check could run.
            self.enter_depth(token.line, token.column)?;
            let operand = self.not_expression();
            self.leave_depth();
            let operand = operand?;
            return Ok(Expression {
                kind: ExpressionKind::Not(Box::new(operand)),
                line: token.line,
                column: token.column,
            });
        }
        let left = self.additive()?;
        let Some(operator) = compare_operator(&self.peek().kind) else {
            return Ok(left);
        };
        let token = self.next();
        let right = self.additive()?;
        if compare_operator(&self.peek().kind).is_some() {
            let extra = self.peek();
            return Err(ScriptIssue::new(
                "script_syntax_error",
                extra.line,
                extra.column,
                "comparison operators are not associative; use parentheses",
            ));
        }
        Ok(Expression {
            kind: ExpressionKind::Compare(operator, Box::new(left), Box::new(right)),
            line: token.line,
            column: token.column,
        })
    }

    fn additive(&mut self) -> Result<Expression, ScriptIssue> {
        let mut left = self.unary()?;
        loop {
            let kind = match self.peek().kind {
                TokenKind::Plus => true,
                TokenKind::Minus => false,
                _ => break,
            };
            let token = self.next();
            let right = self.unary()?;
            left = Expression {
                kind: if kind {
                    ExpressionKind::Add(Box::new(left), Box::new(right))
                } else {
                    ExpressionKind::Subtract(Box::new(left), Box::new(right))
                },
                line: token.line,
                column: token.column,
            };
        }
        Ok(left)
    }

    fn unary(&mut self) -> Result<Expression, ScriptIssue> {
        if matches!(self.peek().kind, TokenKind::Minus) {
            let token = self.next();
            // Same budget as `not_expression`: `-` is the cheapest token the source limit allows,
            // so an uncounted recursion here was the easiest way to exhaust the stack.
            self.enter_depth(token.line, token.column)?;
            let operand = self.unary();
            self.leave_depth();
            let operand = operand?;
            return Ok(Expression {
                kind: ExpressionKind::Negate(Box::new(operand)),
                line: token.line,
                column: token.column,
            });
        }
        self.primary()
    }

    fn primary(&mut self) -> Result<Expression, ScriptIssue> {
        let token = self.peek().clone();
        match token.kind {
            TokenKind::True => {
                self.next();
                Ok(Expression {
                    kind: ExpressionKind::Bool(true),
                    line: token.line,
                    column: token.column,
                })
            }
            TokenKind::False => {
                self.next();
                Ok(Expression {
                    kind: ExpressionKind::Bool(false),
                    line: token.line,
                    column: token.column,
                })
            }
            TokenKind::Null => {
                self.next();
                Ok(Expression {
                    kind: ExpressionKind::Null,
                    line: token.line,
                    column: token.column,
                })
            }
            TokenKind::Int(value) => {
                self.next();
                Ok(Expression {
                    kind: ExpressionKind::Int(value),
                    line: token.line,
                    column: token.column,
                })
            }
            TokenKind::Str(value) => {
                self.next();
                Ok(Expression {
                    kind: ExpressionKind::Str(value),
                    line: token.line,
                    column: token.column,
                })
            }
            TokenKind::Ident(name) => {
                self.next();
                Ok(Expression {
                    kind: ExpressionKind::Variable(name),
                    line: token.line,
                    column: token.column,
                })
            }
            TokenKind::Task | TokenKind::Event => {
                let root = if matches!(token.kind, TokenKind::Task) {
                    PathRoot::Task
                } else {
                    PathRoot::Event
                };
                self.next();
                let mut segments = Vec::new();
                while self.eat(&TokenKind::Dot) {
                    let segment = self.peek().clone();
                    let TokenKind::Ident(name) = segment.kind else {
                        return Err(ScriptIssue::new(
                            "script_syntax_error",
                            segment.line,
                            segment.column,
                            "expected a field name after .",
                        ));
                    };
                    self.next();
                    segments.push(name);
                }
                if segments.is_empty() {
                    return Err(ScriptIssue::new(
                        "script_syntax_error",
                        token.line,
                        token.column,
                        "expected a field path",
                    ));
                }
                Ok(Expression {
                    kind: ExpressionKind::Path { root, segments },
                    line: token.line,
                    column: token.column,
                })
            }
            TokenKind::ActiveActors
            | TokenKind::CountChildren
            | TokenKind::CountActiveChildren
            | TokenKind::CountFailedChildren
            | TokenKind::CountAbandonedChildren => {
                let kind = match token.kind {
                    TokenKind::ActiveActors => 0,
                    TokenKind::CountChildren => 1,
                    TokenKind::CountActiveChildren => 2,
                    TokenKind::CountFailedChildren => 3,
                    TokenKind::CountAbandonedChildren => 4,
                    _ => unreachable!(),
                };
                self.next();
                self.expect(&TokenKind::LParen, "(")?;
                let argument = self.peek().clone();
                let TokenKind::Str(argument_value) = argument.kind else {
                    return Err(ScriptIssue::new(
                        "script_syntax_error",
                        argument.line,
                        argument.column,
                        "function argument must be a string literal",
                    ));
                };
                self.next();
                self.expect(&TokenKind::RParen, ")")?;
                Ok(Expression {
                    kind: match kind {
                        0 => ExpressionKind::ActiveActors(argument_value),
                        1 => ExpressionKind::CountChildren(argument_value),
                        2 => ExpressionKind::CountActiveChildren(argument_value),
                        3 => ExpressionKind::CountFailedChildren(argument_value),
                        _ => ExpressionKind::CountAbandonedChildren(argument_value),
                    },
                    line: token.line,
                    column: token.column,
                })
            }
            TokenKind::LParen => {
                self.next();
                let inner = self.expression()?;
                self.expect(&TokenKind::RParen, ")")?;
                Ok(inner)
            }
            _ => Err(ScriptIssue::new(
                "script_syntax_error",
                token.line,
                token.column,
                "expected an expression",
            )),
        }
    }
}

fn compare_operator(kind: &TokenKind) -> Option<CompareOp> {
    Some(match kind {
        TokenKind::EqEq => CompareOp::Eq,
        TokenKind::NotEq => CompareOp::Ne,
        TokenKind::Lt => CompareOp::Lt,
        TokenKind::Le => CompareOp::Le,
        TokenKind::Gt => CompareOp::Gt,
        TokenKind::Ge => CompareOp::Ge,
        TokenKind::Superset => CompareOp::Superset,
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// Compilation
// ---------------------------------------------------------------------------

/// Depth of the deepest expression node, counted iteratively so the check itself
/// cannot overflow the stack.
fn expression_depth(root: &Expression) -> (usize, usize, usize) {
    let mut max = 0;
    let mut line = root.line;
    let mut column = root.column;
    let mut stack = vec![(root, 1usize)];
    while let Some((expression, depth)) = stack.pop() {
        if depth > max {
            max = depth;
            line = expression.line;
            column = expression.column;
        }
        match &expression.kind {
            ExpressionKind::Not(inner) | ExpressionKind::Negate(inner) => {
                stack.push((inner, depth + 1));
            }
            ExpressionKind::And(left, right)
            | ExpressionKind::Or(left, right)
            | ExpressionKind::Add(left, right)
            | ExpressionKind::Subtract(left, right)
            | ExpressionKind::Compare(_, left, right) => {
                stack.push((left, depth + 1));
                stack.push((right, depth + 1));
            }
            _ => {}
        }
    }
    (max, line, column)
}

fn check_expression_depth(expression: &Expression) -> Result<(), ScriptIssue> {
    let (depth, line, column) = expression_depth(expression);
    if depth > MAX_DEPTH {
        return Err(ScriptIssue::new(
            "script_too_deep",
            line,
            column,
            format!("script nesting exceeds {MAX_DEPTH}"),
        ));
    }
    Ok(())
}

/// Every expression and nested branch of a program, checked iteratively: the parser only counts
/// the nesting it recurses through itself, so `1+1+…`, `not not …` and `a and a and …` build
/// arbitrarily deep trees without passing through it.
fn check_statements_depth(statements: &[Statement]) -> Result<(), ScriptIssue> {
    let mut stack: Vec<&Statement> = statements.iter().collect();
    while let Some(statement) = stack.pop() {
        match statement {
            Statement::Assign { expression, .. } | Statement::Add { expression, .. } => {
                check_expression_depth(expression)?;
            }
            Statement::CreateIssue { .. } => {}
            Statement::If {
                condition,
                then_branch,
                else_branch,
                ..
            } => {
                check_expression_depth(condition)?;
                stack.extend(then_branch.iter());
                if let Some(branch) = else_branch {
                    stack.extend(branch.iter());
                }
            }
            Statement::Block(body) => stack.extend(body.iter()),
        }
    }
    Ok(())
}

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
    check_statements_depth(&statements).map_err(|issue| vec![issue])?;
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

    check_expression_depth(&expression).map_err(|issue| vec![issue])?;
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

// ---------------------------------------------------------------------------
// Evaluation
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub enum EventData<'a> {
    Operation {
        actor: Uuid,
    },
    TaskCreated,
    TaskStateChanged {
        state: &'a str,
    },
    ChildCreated {
        id: &'a str,
        workflow: &'a str,
        title: &'a str,
    },
    ChildStateChanged {
        id: &'a str,
        workflow: &'a str,
        state: &'a str,
        result: Option<&'a str>,
    },
}

pub struct RuntimeContext<'a> {
    pub task_id: Uuid,
    pub task_state: &'a str,
    pub task_title: &'a str,
    pub active_actors: &'a (dyn Fn(&str) -> BTreeSet<Uuid> + Sync),
    /// The children storage already held when this mutation read them.
    ///
    /// A count with a connection asks the `tasks` table for these instead: the snapshot is
    /// read before the events this run applies, so a child that changed state in between is
    /// still in here with its previous one.
    pub stored_children: &'a [ChildState],
    /// The children this mutation created and the `tasks` table cannot answer for yet.
    ///
    /// It grows while the script runs: a `create_issue` with a `task_workflow` creates its child
    /// where the statement runs (see `Statement::CreateIssue`), so a `count_children(...)` or a
    /// title later in the same action sees it - the same rule `enter_stage`'s `created` effects
    /// follow by counting themselves. The caller seeds it with the children this mutation already
    /// created, and the mutation adopts the ones the action made under the ids it gave them, so
    /// the child a count saw and the child storage gets are one and the same.
    pub created_children: &'a mut Vec<ChildState>,
    pub conn: Option<&'a mut sqlx::PgConnection>,
    pub event: Option<EventData<'a>>,
}

#[derive(Debug, Clone)]
enum Value {
    Bool(bool),
    Int(i64),
    String(String),
    StringOptional(Option<String>),
    Null,
    Actor(Uuid),
    ActorSet(BTreeSet<Uuid>),
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RuntimeError {
    #[error("script_integer_overflow")]
    IntegerOverflow,
    #[error("workflow error: {0}")]
    Internal(String),
}

pub async fn run_action(
    compiled: &CompiledAction,
    variables: &mut BTreeMap<String, VariableValue>,
    context: &mut RuntimeContext<'_>,
) -> Result<Vec<TaskIssueCreate>, RuntimeError> {
    let mut issues = Vec::new();
    for statement in &compiled.statements {
        run_statement(statement, variables, context, &mut issues).await?;
    }
    Ok(issues)
}

pub async fn eval_condition(
    compiled: &CompiledExpression,
    variables: &BTreeMap<String, VariableValue>,
    context: &mut RuntimeContext<'_>,
) -> Result<bool, RuntimeError> {
    match evaluate(&compiled.expression, variables, context).await? {
        Value::Bool(value) => Ok(value),
        _ => Err(RuntimeError::Internal(
            "condition did not evaluate to bool".to_string(),
        )),
    }
}

pub fn default_variables(declared: &BTreeMap<String, VarType>) -> BTreeMap<String, VariableValue> {
    declared
        .iter()
        .map(|(name, var_type)| (name.clone(), var_type.default_value()))
        .collect()
}

async fn run_statement(
    statement: &Statement,
    variables: &mut BTreeMap<String, VariableValue>,
    context: &mut RuntimeContext<'_>,
    issues: &mut Vec<TaskIssueCreate>,
) -> Result<(), RuntimeError> {
    match statement {
        Statement::Assign {
            name, expression, ..
        } => {
            let value = Box::pin(evaluate(expression, variables, context)).await?;
            let stored = to_variable(value)?;
            variables.insert(name.clone(), stored);
        }
        Statement::Add {
            expression, name, ..
        } => {
            let value = Box::pin(evaluate(expression, variables, context)).await?;
            let Value::Actor(actor) = value else {
                return Err(RuntimeError::Internal(
                    "add operand is not an actor".to_string(),
                ));
            };
            match variables.get_mut(name) {
                Some(VariableValue::ActorSet(values)) => {
                    values.insert(actor);
                }
                _ => {
                    return Err(RuntimeError::Internal(format!(
                        "{name} is not an actor_set variable"
                    )));
                }
            }
        }
        Statement::CreateIssue {
            kind,
            title,
            description,
            relation,
            pool,
            task_workflow,
            task_title,
            ..
        } => {
            // The child of a `create_issue(task_workflow = ...)` is created here, where the
            // statement runs, instead of after the whole action: otherwise a later
            // `count_children(...)` and a later title in the same action would see the children
            // the trigger started with, while the transition conditions that run right after the
            // action would see this one too - one expression, two answers in one trigger.
            let (title, task, child) = {
                let title_context = TitleContext {
                    task_id: context.task_id,
                    task_title: context.task_title,
                    stored_children: context.stored_children,
                    created_children: context.created_children.as_slice(),
                };
                let title = title
                    .render_async(&title_context, context.conn.as_deref_mut())
                    .await
                    .map_err(|error| RuntimeError::Internal(error.to_string()))?;
                match (task_workflow, task_title) {
                    (Some(workflow), Some(template)) => {
                        // The title is rendered before the child is counted, so a
                        // `count_children('x') + 1` whose child is itself an `x` numbers it as
                        // the child it is about to become, exactly like `enter_stage` does.
                        let child_title = template
                            .render_async(&title_context, context.conn.as_deref_mut())
                            .await
                            .map_err(|error| RuntimeError::Internal(error.to_string()))?;
                        let id = Uuid::now_v7();
                        let child = ChildState {
                            task_id: id,
                            workflow: crate::WorkflowId::new(workflow),
                            state: TaskState::Pending,
                            result: None,
                        };
                        (
                            title,
                            Some(TaskIssueTask {
                                id,
                                workflow: workflow.clone(),
                                title: child_title,
                            }),
                            Some(child),
                        )
                    }
                    _ => (title, None, None),
                }
            };
            if let Some(child) = child {
                context.created_children.push(child);
            }
            issues.push(TaskIssueCreate {
                kind: kind.clone(),
                title,
                description: description.clone(),
                relation: relation.clone(),
                pool: pool.clone(),
                task,
                link_task_id: None,
            });
        }
        Statement::If {
            condition,
            then_branch,
            else_branch,
            ..
        } => {
            if matches!(
                Box::pin(evaluate(condition, variables, context)).await?,
                Value::Bool(true)
            ) {
                for statement in then_branch {
                    Box::pin(run_statement(statement, variables, context, issues)).await?;
                }
            } else if let Some(else_branch) = else_branch {
                for statement in else_branch {
                    Box::pin(run_statement(statement, variables, context, issues)).await?;
                }
            }
        }
        Statement::Block(statements) => {
            for statement in statements {
                Box::pin(run_statement(statement, variables, context, issues)).await?;
            }
        }
    }
    Ok(())
}

fn to_variable(value: Value) -> Result<VariableValue, RuntimeError> {
    Ok(match value {
        Value::Bool(value) => VariableValue::Bool(value),
        Value::Int(value) => VariableValue::Int(value),
        Value::String(value) => VariableValue::String(value),
        Value::ActorSet(values) => VariableValue::ActorSet(values),
        other => {
            return Err(RuntimeError::Internal(format!(
                "value {other:?} cannot be stored in a variable"
            )));
        }
    })
}

async fn evaluate(
    expression: &Expression,
    variables: &BTreeMap<String, VariableValue>,
    context: &mut RuntimeContext<'_>,
) -> Result<Value, RuntimeError> {
    Ok(match &expression.kind {
        ExpressionKind::Bool(value) => Value::Bool(*value),
        ExpressionKind::Int(value) => Value::Int(*value),
        ExpressionKind::Str(value) => Value::String(value.clone()),
        ExpressionKind::Null => Value::Null,
        ExpressionKind::Variable(name) => match variables.get(name) {
            Some(VariableValue::Bool(value)) => Value::Bool(*value),
            Some(VariableValue::String(value)) => Value::String(value.clone()),
            Some(VariableValue::Int(value)) => Value::Int(*value),
            Some(VariableValue::ActorSet(value)) => Value::ActorSet(value.clone()),
            None => {
                return Err(RuntimeError::Internal(format!(
                    "variable {name:?} is not initialized"
                )));
            }
        },
        ExpressionKind::Path { root, segments } => match root {
            PathRoot::Task => match segments.join(".").as_str() {
                "state" => Value::String(context.task_state.to_string()),
                "title" => Value::String(context.task_title.to_string()),
                other => {
                    return Err(RuntimeError::Internal(format!(
                        "unknown task field {other}"
                    )));
                }
            },
            PathRoot::Event => event_value(segments.join(".").as_str(), context)?,
        },
        ExpressionKind::ActiveActors(role) => Value::ActorSet((context.active_actors)(role)),
        ExpressionKind::CountChildren(workflow) => {
            Value::Int(child_count(context, workflow, ChildFilter::All).await?)
        }
        ExpressionKind::CountActiveChildren(workflow) => {
            Value::Int(child_count(context, workflow, ChildFilter::Active).await?)
        }
        ExpressionKind::CountFailedChildren(workflow) => {
            Value::Int(child_count(context, workflow, ChildFilter::Failed).await?)
        }
        ExpressionKind::CountAbandonedChildren(workflow) => {
            Value::Int(child_count(context, workflow, ChildFilter::Abandoned).await?)
        }
        ExpressionKind::Not(operand) => {
            match Box::pin(evaluate(operand, variables, context)).await? {
                Value::Bool(value) => Value::Bool(!value),
                _ => {
                    return Err(RuntimeError::Internal(
                        "not operand is not bool".to_string(),
                    ));
                }
            }
        }
        ExpressionKind::And(left, right) => {
            let left = match Box::pin(evaluate(left, variables, context)).await? {
                Value::Bool(value) => value,
                _ => {
                    return Err(RuntimeError::Internal(
                        "and operand is not bool".to_string(),
                    ));
                }
            };
            if !left {
                Value::Bool(false)
            } else {
                match Box::pin(evaluate(right, variables, context)).await? {
                    Value::Bool(value) => Value::Bool(value),
                    _ => {
                        return Err(RuntimeError::Internal(
                            "and operand is not bool".to_string(),
                        ));
                    }
                }
            }
        }
        ExpressionKind::Or(left, right) => {
            let left = match Box::pin(evaluate(left, variables, context)).await? {
                Value::Bool(value) => value,
                _ => return Err(RuntimeError::Internal("or operand is not bool".to_string())),
            };
            if left {
                Value::Bool(true)
            } else {
                match Box::pin(evaluate(right, variables, context)).await? {
                    Value::Bool(value) => Value::Bool(value),
                    _ => {
                        return Err(RuntimeError::Internal("or operand is not bool".to_string()));
                    }
                }
            }
        }
        ExpressionKind::Compare(operator, left, right) => {
            let left = Box::pin(evaluate(left, variables, context)).await?;
            let right = Box::pin(evaluate(right, variables, context)).await?;
            Value::Bool(compare(*operator, left, right)?)
        }
        ExpressionKind::Add(left, right) => {
            let left = int_value(Box::pin(evaluate(left, variables, context)).await?)?;
            let right = int_value(Box::pin(evaluate(right, variables, context)).await?)?;
            Value::Int(
                left.checked_add(right)
                    .ok_or(RuntimeError::IntegerOverflow)?,
            )
        }
        ExpressionKind::Subtract(left, right) => {
            let left = int_value(Box::pin(evaluate(left, variables, context)).await?)?;
            let right = int_value(Box::pin(evaluate(right, variables, context)).await?)?;
            Value::Int(
                left.checked_sub(right)
                    .ok_or(RuntimeError::IntegerOverflow)?,
            )
        }
        ExpressionKind::Negate(operand) => {
            let value = int_value(Box::pin(evaluate(operand, variables, context)).await?)?;
            Value::Int(value.checked_neg().ok_or(RuntimeError::IntegerOverflow)?)
        }
    })
}

/// Which children [`child_count`] counts.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ChildFilter {
    /// Every child of the workflow.
    All,
    /// Children still waiting or running.
    Active,
    /// Children that ended in the platform failure state and are waiting to be retried or
    /// abandoned. They are not terminal, so a parent cannot complete while one exists.
    Failed,
    /// Children a human gave up on: `completed` with `result = 'abandoned'`. They are
    /// terminal, but they are neither a success nor a failure of the work they were created
    /// for, so neither `count_children` nor `count_failed_children` can express them: an
    /// abandoned child would otherwise look like a finished one and the parent would report
    /// success for a change that never landed.
    Abandoned,
}

impl ChildFilter {
    fn state_clause(self) -> &'static str {
        match self {
            ChildFilter::All => "",
            ChildFilter::Active => " and state in ('pending', 'in_progress')",
            ChildFilter::Failed => " and state = 'failed'",
            ChildFilter::Abandoned => " and state = 'completed' and result = 'abandoned'",
        }
    }

    fn accepts(self, child: &ChildState) -> bool {
        match self {
            ChildFilter::All => true,
            ChildFilter::Active => {
                matches!(child.state, TaskState::Pending | TaskState::InProgress)
            }
            ChildFilter::Failed => matches!(child.state, TaskState::Failed),
            ChildFilter::Abandoned => {
                child.state == TaskState::Completed
                    && child
                        .result
                        .as_ref()
                        .is_some_and(|result| result.as_str() == "abandoned")
            }
        }
    }
}

/// Count the task's direct children of `workflow` that `filter` accepts.
///
/// A database connection is authoritative for the children that are in the table: the count
/// comes from `tasks` inside the caller's transaction and never from the aggregate snapshot.
/// Only adapters without a database (the in-memory adapter and unit tests) fall back to the
/// snapshot they pass in.
///
/// Either way the children this mutation created are added on top: `create_child` only appends
/// them to the aggregate, so the table cannot answer for them, and a definition that creates
/// children and then branches on the count used to take the branch for "no child yet".
async fn child_count(
    context: &mut RuntimeContext<'_>,
    workflow: &str,
    filter: ChildFilter,
) -> Result<i64, RuntimeError> {
    let stored: Vec<Uuid> = match context.conn.as_deref_mut() {
        Some(conn) => {
            let query = format!(
                "select id from tasks where parent_id = $1 and workflow = $2{}",
                filter.state_clause()
            );
            sqlx::query_scalar(&query)
                .bind(context.task_id)
                .bind(workflow)
                .fetch_all(&mut *conn)
                .await
                .map_err(|error| RuntimeError::Internal(error.to_string()))?
        }
        // The snapshot is the stored children as they were before the events this run applies
        // (`WorkflowContext::stored_children`), i.e. the same set the table holds; it is only
        // read as a set, never as the answer for a child the table already knows.
        None => context
            .stored_children
            .iter()
            .filter(|child| child.workflow.as_str() == workflow && filter.accepts(child))
            .map(|child| child.task_id)
            .collect(),
    };
    Ok(counted_children(
        stored,
        context.created_children.as_slice(),
        workflow,
        filter,
    ))
}

/// The number of distinct children `stored` and the created ones cover, counting each id once.
///
/// `stored` is what answered for the children that are not this mutation's, already narrowed by
/// `workflow` and `filter`: the `tasks` rows with a connection, the snapshot without. `created`
/// are the children no table holds yet, so they are narrowed here. Only the second half may
/// come from the aggregate: a stored child's state in the snapshot is older than the row the
/// same transaction can read, so counting it here would count it by a state it no longer has.
fn counted_children(
    stored: impl IntoIterator<Item = Uuid>,
    created: &[ChildState],
    workflow: &str,
    filter: ChildFilter,
) -> i64 {
    let mut ids: BTreeSet<Uuid> = stored.into_iter().collect();
    ids.extend(
        created
            .iter()
            .filter(|child| child.workflow.as_str() == workflow && filter.accepts(child))
            .map(|child| child.task_id),
    );
    ids.len() as i64
}

fn event_value(path: &str, context: &RuntimeContext<'_>) -> Result<Value, RuntimeError> {
    let Some(event) = &context.event else {
        return Err(RuntimeError::Internal(
            "event data is not available".to_string(),
        ));
    };
    Ok(match (event, path) {
        (EventData::Operation { actor }, "actor") => Value::Actor(*actor),
        (EventData::TaskStateChanged { state }, "state") => Value::String((*state).to_string()),
        (EventData::ChildCreated { id, .. }, "child.id") => Value::String((*id).to_string()),
        (EventData::ChildCreated { workflow, .. }, "child.workflow") => {
            Value::String((*workflow).to_string())
        }
        (EventData::ChildCreated { title, .. }, "child.title") => {
            Value::String((*title).to_string())
        }
        (EventData::ChildStateChanged { id, .. }, "child.id") => Value::String((*id).to_string()),
        (EventData::ChildStateChanged { workflow, .. }, "child.workflow") => {
            Value::String((*workflow).to_string())
        }
        (EventData::ChildStateChanged { state, .. }, "child.state") => {
            Value::String((*state).to_string())
        }
        (EventData::ChildStateChanged { result, .. }, "child.result") => {
            Value::StringOptional(result.map(str::to_string))
        }
        _ => {
            return Err(RuntimeError::Internal(format!(
                "event field event.{path} is not available"
            )));
        }
    })
}

fn int_value(value: Value) -> Result<i64, RuntimeError> {
    match value {
        Value::Int(value) => Ok(value),
        _ => Err(RuntimeError::Internal("operand is not int".to_string())),
    }
}

fn compare(operator: CompareOp, left: Value, right: Value) -> Result<bool, RuntimeError> {
    if operator == CompareOp::Superset {
        let (Value::ActorSet(left), Value::ActorSet(right)) = (left, right) else {
            return Err(RuntimeError::Internal(
                "⊇ operands are not actor sets".to_string(),
            ));
        };
        return Ok(right.is_subset(&left));
    }
    Ok(match operator {
        CompareOp::Eq | CompareOp::Ne => {
            let equal = values_equal(&left, &right)?;
            if operator == CompareOp::Eq {
                equal
            } else {
                !equal
            }
        }
        CompareOp::Lt | CompareOp::Le | CompareOp::Gt | CompareOp::Ge => {
            let (Value::Int(left), Value::Int(right)) = (left, right) else {
                return Err(RuntimeError::Internal(
                    "comparison operands are not int".to_string(),
                ));
            };
            match operator {
                CompareOp::Lt => left < right,
                CompareOp::Le => left <= right,
                CompareOp::Gt => left > right,
                CompareOp::Ge => left >= right,
                _ => unreachable!(),
            }
        }
        CompareOp::Superset => unreachable!(),
    })
}

fn values_equal(left: &Value, right: &Value) -> Result<bool, RuntimeError> {
    Ok(match (left, right) {
        (Value::Bool(left), Value::Bool(right)) => left == right,
        (Value::Int(left), Value::Int(right)) => left == right,
        (Value::String(left), Value::String(right)) => left == right,
        (Value::StringOptional(left), Value::StringOptional(right)) => left == right,
        (Value::StringOptional(left), Value::Null) | (Value::Null, Value::StringOptional(left)) => {
            left.is_none()
        }
        (Value::String(_), Value::Null) | (Value::Null, Value::String(_)) => false,
        (Value::String(left), Value::StringOptional(right))
        | (Value::StringOptional(right), Value::String(left)) => right.as_ref() == Some(left),
        (Value::Null, Value::Null) => true,
        _ => {
            return Err(RuntimeError::Internal(
                "values are not equality-comparable".to_string(),
            ));
        }
    })
}

#[cfg(test)]
mod tests {
    use super::{ChildFilter, counted_children};
    use crate::{ChildState, TaskResult, TaskState, WorkflowId};
    use uuid::Uuid;

    fn child(workflow: &str, state: TaskState, result: Option<&str>) -> ChildState {
        ChildState {
            task_id: Uuid::now_v7(),
            workflow: WorkflowId::new(workflow),
            state,
            result: result.map(TaskResult::new),
        }
    }

    #[test]
    fn a_count_adds_the_children_of_this_mutation_and_not_what_the_snapshot_says() {
        // The child the stored answer already covers: the `tasks` table says it is running, and
        // this is the id it answered with for the filters that select it.
        let stored = child("group", TaskState::InProgress, None);
        // What this mutation created so far: two running children, one failed, and one of a
        // workflow the count does not ask about.
        let created = [
            child("group", TaskState::Pending, None),
            child("group", TaskState::InProgress, None),
            child("group", TaskState::Failed, None),
            child("other", TaskState::Pending, None),
        ];

        // The stored child plus the two created ones that are still running.
        assert_eq!(
            counted_children([stored.task_id], &created, "group", ChildFilter::Active),
            3
        );
        // Everything the two halves hold, counted once per id.
        assert_eq!(
            counted_children([stored.task_id], &created, "group", ChildFilter::All),
            4
        );
        assert_eq!(
            counted_children(
                [stored.task_id, created[0].task_id],
                &created,
                "group",
                ChildFilter::All
            ),
            4
        );
        // The stored child is running, so nothing answered for it here: only the created failed
        // child counts.
        assert_eq!(
            counted_children(Vec::new(), &created, "group", ChildFilter::Failed),
            1
        );
        // A created child of another workflow is not part of this count.
        assert_eq!(
            counted_children(Vec::new(), &created, "other", ChildFilter::All),
            1
        );
    }

    #[test]
    fn abandoned_children_are_counted_as_what_they_are() {
        let abandoned = child("group", TaskState::Completed, Some("abandoned"));
        let merged = child("group", TaskState::Completed, Some("merged"));
        assert_eq!(
            counted_children(
                Vec::new(),
                &[abandoned, merged],
                "group",
                ChildFilter::Abandoned
            ),
            1
        );
    }
}
