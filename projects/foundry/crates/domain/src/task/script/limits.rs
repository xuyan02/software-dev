//! The resource bounds of the language, and the one check that makes "it parses" mean "walking it
//! is bounded".
//!
//! Two later stages recurse over a parsed script - the checker at publish time and the evaluator
//! at run time - once per node, so a tree deeper than `MAX_DEPTH` is not a style problem but a
//! stack overflow in whichever worker walks it. Depth can be produced in two ways, and both are
//! bounded here rather than in the stage that happens to see them:
//!
//! - while parsing: `Parser::enter` pays the budget, because the parser recurses and would
//!   overflow before any check could look at the tree;
//! - in the finished tree: [`check_program`]/[`check_expression`] measure it, which is what covers
//!   the chains the parser builds iteratively (`1 + 1 + …`, `a and a and …`, `not`/`-` runs, and
//!   the `()`/`{}` nesting that is already flat by then).
//!
//! The tree walk visits every node kind and composes statement nesting with the expressions inside
//! it, so a new syntax form only has to say whether the parser recurses through `statement` or
//! `expression`; the second half cannot be forgotten because there is no per-form list of it.

use super::ast::{Expression, ExpressionKind, Statement};
use super::syntax::ScriptIssue;

pub const MAX_SOURCE_BYTES: usize = 16 * 1024;

/// How deep a script may nest.
///
/// One number for both halves above: the parser spends it while descending, the tree walk spends
/// it on the nesting the parser builds iteratively. "It compiles" therefore means "every walk of
/// it is bounded", which is the property the checker and the evaluator rely on.
pub const MAX_DEPTH: usize = 32;

pub const MAX_STATEMENTS: usize = 1024;

/// Depth of the deepest expression node below `root`, counted from `base` and iteratively so the
/// check itself cannot overflow the stack.
fn expression_depth(root: &Expression, base: usize) -> (usize, usize, usize) {
    let mut max = base;
    let mut line = root.line;
    let mut column = root.column;
    let mut stack = vec![(root, base)];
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

fn too_deep(line: usize, column: usize) -> ScriptIssue {
    ScriptIssue::new(
        "script_too_deep",
        line,
        column,
        format!("script nesting exceeds {MAX_DEPTH}"),
    )
}

/// Refuse `expression` when walking it from `base` would exceed `MAX_DEPTH`.
pub(super) fn check_expression(expression: &Expression, base: usize) -> Result<(), ScriptIssue> {
    let (depth, line, column) = expression_depth(expression, base);
    if depth > MAX_DEPTH {
        return Err(too_deep(line, column));
    }
    Ok(())
}

/// Refuse a program whose statements and the expressions inside them nest deeper than `MAX_DEPTH`.
///
/// Iterative, and composed: a statement one level inside a block contributes that level to the
/// expressions it holds, so `{{{{ … if <30 operators> … }}}}` is one depth, not two independent
/// ones. The parser cannot answer this on its own - it only counts the nesting it recurses
/// through itself, while `1+1+…` and `a and a and …` are built in loops.
pub(super) fn check_program(statements: &[Statement]) -> Result<(), ScriptIssue> {
    let mut stack: Vec<(&Statement, usize)> = statements.iter().map(|item| (item, 1)).collect();
    while let Some((statement, depth)) = stack.pop() {
        match statement {
            Statement::Assign { expression, .. } | Statement::Add { expression, .. } => {
                check_expression(expression, depth)?;
            }
            Statement::CreateIssue { .. } => {}
            Statement::If {
                condition,
                then_branch,
                else_branch,
                ..
            } => {
                check_expression(condition, depth)?;
                stack.extend(then_branch.iter().map(|item| (item, depth + 1)));
                if let Some(branch) = else_branch {
                    stack.extend(branch.iter().map(|item| (item, depth + 1)));
                }
            }
            Statement::Block(body) => stack.extend(body.iter().map(|item| (item, depth + 1))),
        }
    }
    Ok(())
}
