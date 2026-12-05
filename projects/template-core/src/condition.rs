use crate::TemplateError;
use crate::eval::{eval, values_equal};
use crate::expr::{BinaryOp, Expr, ExprParser, UnaryOp};
use crate::template::VariableSet;
use data_core::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Condition {
    expr: Expr,
}

impl Condition {
    pub fn parse(input: &str) -> Result<Self, TemplateError> {
        let expr = ExprParser::new_at(input, 0).parse()?;
        validate_condition(&expr)?;
        Ok(Self { expr })
    }

    pub fn eval(&self, variables: &dyn VariableSet) -> Result<bool, TemplateError> {
        eval_condition(&self.expr, variables)
    }
}

fn validate_condition(expr: &Expr) -> Result<(), TemplateError> {
    match expr {
        Expr::Literal(_) | Expr::Variable(_) | Expr::Field { .. } | Expr::Index { .. } => Ok(()),
        Expr::Unary {
            op: UnaryOp::Not,
            expr,
        } => validate_condition(expr),
        Expr::Unary { .. } => Err(TemplateError::Evaluation(
            "arithmetic is not allowed in conditions".to_owned(),
        )),
        Expr::Binary {
            op: BinaryOp::And | BinaryOp::Or,
            left,
            right,
        } => {
            validate_condition(left)?;
            validate_condition(right)
        }
        Expr::Binary {
            op:
                BinaryOp::Eq | BinaryOp::Ne | BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge,
            left,
            right,
        } => {
            validate_operand(left)?;
            validate_operand(right)
        }
        Expr::Binary { .. } => Err(TemplateError::Evaluation(
            "arithmetic is not allowed in conditions".to_owned(),
        )),
        Expr::Ternary { .. } => Err(TemplateError::Evaluation(
            "ternary expressions are not allowed in conditions".to_owned(),
        )),
    }
}

fn validate_operand(expr: &Expr) -> Result<(), TemplateError> {
    match expr {
        Expr::Literal(_) | Expr::Variable(_) | Expr::Field { .. } | Expr::Index { .. } => Ok(()),
        _ => Err(TemplateError::Evaluation(
            "comparison operands must be paths or literals".to_owned(),
        )),
    }
}

fn eval_condition(expr: &Expr, variables: &dyn VariableSet) -> Result<bool, TemplateError> {
    match expr {
        Expr::Literal(value) => value.as_bool().ok_or_else(|| {
            TemplateError::Evaluation("condition literal must be a boolean".to_owned())
        }),
        Expr::Variable(_) | Expr::Field { .. } | Expr::Index { .. } => {
            let value = eval(expr, variables)?;
            value.as_bool().ok_or_else(|| {
                TemplateError::Evaluation("condition path must evaluate to a boolean".to_owned())
            })
        }
        Expr::Unary {
            op: UnaryOp::Not,
            expr,
        } => Ok(!eval_condition(expr, variables)?),
        Expr::Unary { .. } => Err(TemplateError::Evaluation(
            "arithmetic is not allowed in conditions".to_owned(),
        )),
        Expr::Binary {
            op: BinaryOp::And,
            left,
            right,
        } => {
            if !eval_condition(left, variables)? {
                return Ok(false);
            }
            eval_condition(right, variables)
        }
        Expr::Binary {
            op: BinaryOp::Or,
            left,
            right,
        } => {
            if eval_condition(left, variables)? {
                return Ok(true);
            }
            eval_condition(right, variables)
        }
        Expr::Binary {
            op: BinaryOp::Eq,
            left,
            right,
        } => Ok(values_equal(
            &eval_operand(left, variables)?,
            &eval_operand(right, variables)?,
        )),
        Expr::Binary {
            op: BinaryOp::Ne,
            left,
            right,
        } => Ok(!values_equal(
            &eval_operand(left, variables)?,
            &eval_operand(right, variables)?,
        )),
        Expr::Binary {
            op: BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge,
            left,
            right,
        } => {
            let left = eval_operand(left, variables)?;
            let right = eval_operand(right, variables)?;
            let left = left.as_f64().ok_or_else(|| {
                TemplateError::Evaluation("ordered comparison expects numbers".to_owned())
            })?;
            let right = right.as_f64().ok_or_else(|| {
                TemplateError::Evaluation("ordered comparison expects numbers".to_owned())
            })?;

            Ok(match expr {
                Expr::Binary {
                    op: BinaryOp::Lt, ..
                } => left < right,
                Expr::Binary {
                    op: BinaryOp::Le, ..
                } => left <= right,
                Expr::Binary {
                    op: BinaryOp::Gt, ..
                } => left > right,
                Expr::Binary {
                    op: BinaryOp::Ge, ..
                } => left >= right,
                _ => unreachable!(),
            })
        }
        Expr::Binary { .. } => Err(TemplateError::Evaluation(
            "arithmetic is not allowed in conditions".to_owned(),
        )),
        Expr::Ternary { .. } => Err(TemplateError::Evaluation(
            "ternary expressions are not allowed in conditions".to_owned(),
        )),
    }
}

fn eval_operand(expr: &Expr, variables: &dyn VariableSet) -> Result<Value, TemplateError> {
    match expr {
        Expr::Literal(_) | Expr::Variable(_) | Expr::Field { .. } | Expr::Index { .. } => {
            eval(expr, variables)
        }
        _ => Err(TemplateError::Evaluation(
            "comparison operands must be paths or literals".to_owned(),
        )),
    }
}
