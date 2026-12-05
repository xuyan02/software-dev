//! Tokens to [`ast`](super::ast).
//!
//! This is the only stage that recurses while building a tree, so it is the only one that needs a
//! stack budget while doing so: `statement` and `expression` are the two functions every nested
//! form goes through, and each of them pays `MAX_DEPTH` before descending (`Parser::enter`).
//! Anything the source limit makes cheap - a run of prefix operators, an operator chain - is
//! collected iteratively here and bounded by the finished-tree check in `limits` instead, so no
//! later syntax form has to remember a third place to count.

use crate::task::definition::TitleTemplate;

use super::ast::{CompareOp, Expression, ExpressionKind, PathRoot, Statement};
use super::lexer::{Token, TokenKind};
use super::limits::{MAX_DEPTH, MAX_STATEMENTS};
use super::syntax::ScriptIssue;

pub(super) struct Parser {
    tokens: Vec<Token>,
    index: usize,
    depth: usize,
    statements: usize,
}

impl Parser {
    pub(super) fn new(tokens: Vec<Token>) -> Self {
        Self {
            tokens,
            index: 0,
            depth: 0,
            statements: 0,
        }
    }

    pub(super) fn peek(&self) -> &Token {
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

    /// Pay one level of `MAX_DEPTH` for descending into a nested statement or expression.
    ///
    /// Called from exactly two places, `statement` and `expression`: every recursive form of the
    /// grammar passes through one of them, so this is the whole parser-side budget. The nesting
    /// the parser builds in loops is bounded afterwards, by `limits::check_program`.
    fn enter(&mut self, token: &Token) -> Result<(), ScriptIssue> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(ScriptIssue::new(
                "script_too_deep",
                token.line,
                token.column,
                format!("script nesting exceeds {MAX_DEPTH}"),
            ));
        }
        Ok(())
    }

    fn leave(&mut self) {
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

    pub(super) fn program(&mut self) -> Result<Vec<Statement>, ScriptIssue> {
        let mut statements = Vec::new();
        while !matches!(self.peek().kind, TokenKind::Eof) {
            statements.push(self.statement()?);
        }
        Ok(statements)
    }

    pub(super) fn statement(&mut self) -> Result<Statement, ScriptIssue> {
        let token = self.peek().clone();
        self.enter(&token)?;
        let statement = self.nested_statement();
        self.leave();
        statement
    }

    /// The body of [`statement`](Self::statement), paid for by its caller's `enter`/`leave`.
    fn nested_statement(&mut self) -> Result<Statement, ScriptIssue> {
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
        Ok(Statement::Block(statements))
    }

    fn if_statement(&mut self) -> Result<Statement, ScriptIssue> {
        let keyword = self.expect(&TokenKind::If, "if")?;
        let condition = self.expression()?;
        let then_branch = self.block_statements()?;
        let else_branch = if self.eat(&TokenKind::Else) {
            if matches!(self.peek().kind, TokenKind::If) {
                // `else if` opens one more statement at this nesting level, so it is parsed
                // through `statement` - the single place that pays the depth budget - instead of
                // recursing into `if_statement` beside it. That bypass was what let an `else if`
                // chain of ~1100 links (14 bytes each, well inside `MAX_SOURCE_BYTES`) keep
                // `MAX_DEPTH` at its baseline for the whole chain.
                Some(vec![self.statement()?])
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

    pub(super) fn expression(&mut self) -> Result<Expression, ScriptIssue> {
        let token = self.peek().clone();
        self.enter(&token)?;
        let expression = self.or_expression();
        self.leave();
        expression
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

    /// Prefix `not`s, then one comparison level.
    ///
    /// The `not` run is collected in a loop and folded afterwards: `not` used to recurse once per
    /// operator, and `-`/`not` are the cheapest tokens the source limit allows, so a handful of
    /// kilobytes bought thousands of frames before any post-parse check could run. Each collected
    /// `not` still becomes one node, i.e. one level of `MAX_DEPTH`, so the tree check in `limits`
    /// bounds the chain - and this function no longer needs its own budget.
    fn not_expression(&mut self) -> Result<Expression, ScriptIssue> {
        let mut prefixes = Vec::new();
        while matches!(self.peek().kind, TokenKind::Not) {
            prefixes.push(self.next());
        }
        let mut expression = self.comparison()?;
        for token in prefixes.into_iter().rev() {
            expression = Expression {
                kind: ExpressionKind::Not(Box::new(expression)),
                line: token.line,
                column: token.column,
            };
        }
        Ok(expression)
    }

    /// `additive`, optionally compared to a second `additive`.
    fn comparison(&mut self) -> Result<Expression, ScriptIssue> {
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

    /// Prefix `-`s, folded the same way as `not`: the run is collected in a loop, so it costs tree
    /// depth (checked in `limits`) rather than parser stack.
    fn unary(&mut self) -> Result<Expression, ScriptIssue> {
        let mut prefixes = Vec::new();
        while matches!(self.peek().kind, TokenKind::Minus) {
            prefixes.push(self.next());
        }
        let mut expression = self.primary()?;
        for token in prefixes.into_iter().rev() {
            expression = Expression {
                kind: ExpressionKind::Negate(Box::new(expression)),
                line: token.line,
                column: token.column,
            };
        }
        Ok(expression)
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
