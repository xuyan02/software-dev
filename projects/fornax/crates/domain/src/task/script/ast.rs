//! The syntax tree the parser builds, and the compiler, the depth check and the evaluator walk.
//!
//! Every node carries the `line`/`column` of the token that introduced it: that position is what a
//! publish error points at, so it is part of the tree rather than bookkeeping kept beside it.

use crate::task::definition::TitleTemplate;

#[derive(Debug, Clone)]
pub(super) struct Expression {
    pub(super) kind: ExpressionKind,
    pub(super) line: usize,
    pub(super) column: usize,
}

#[derive(Debug, Clone)]
pub(super) enum ExpressionKind {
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
pub(super) enum PathRoot {
    Task,
    Event,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CompareOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Superset,
}

#[derive(Debug, Clone)]
pub(super) enum Statement {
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
