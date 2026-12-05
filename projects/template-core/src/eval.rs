//! What an expression means: the value it names, and the type errors a template read
//! raises on the way.
//!
//! Evaluation is recursive, so every recursion point counts against [`crate::MAX_DEPTH`]
//! again: a tree that was hand-built (or that reached this crate as data) is refused
//! with [`TemplateError::TooDeep`] instead of overflowing the process stack.

use data_core::Value;

use crate::TemplateError;
use crate::expr::{BinaryOp, Expr, UnaryOp};
use crate::template::VariableSet;

pub(crate) fn eval(expr: &Expr, variables: &dyn VariableSet) -> Result<Value, TemplateError> {
    eval_at(expr, variables, 0)
}

fn type_name(value: &Value) -> &'static str {
    match value.type_of() {
        data_core::ValueType::Null => "null",
        data_core::ValueType::Bool => "boolean",
        data_core::ValueType::Number => "number",
        data_core::ValueType::String => "string",
        data_core::ValueType::Array => "array",
        data_core::ValueType::Object(_) => "object",
    }
}

fn eval_at(expr: &Expr, variables: &dyn VariableSet, depth: usize) -> Result<Value, TemplateError> {
    if depth > MAX_DEPTH {
        return Err(TemplateError::TooDeep(MAX_DEPTH));
    }
    match expr {
        Expr::Literal(value) => Ok(value.clone()),
        Expr::Variable(name) => variables
            .get(name)
            .ok_or_else(|| TemplateError::MissingVariable(name.clone())),
        Expr::Field { base, name } => {
            let base = eval_at(base, variables, depth + 1)?;
            let object = base.as_object().ok_or_else(|| {
                TemplateError::Type(format!(
                    "cannot read field {name:?} of a {}",
                    type_name(&base)
                ))
            })?;
            object
                .get(name)
                .cloned()
                .ok_or_else(|| TemplateError::MissingField(name.clone()))
        }
        Expr::Index { base, index } => {
            let base = eval_at(base, variables, depth + 1)?;
            let index_value = eval_at(index, variables, depth + 1)?;
            let index = index_value
                .as_i64()
                .and_then(|value| usize::try_from(value).ok())
                .ok_or_else(|| TemplateError::Type("array index must be an integer".into()))?;

            let array = base.as_array().ok_or_else(|| {
                TemplateError::Type(format!(
                    "cannot index a {} with [{index}]",
                    type_name(&base)
                ))
            })?;
            array
                .get(index)
                .cloned()
                .ok_or(TemplateError::IndexOutOfBounds(index))
        }
        Expr::Unary { op, expr } => {
            let value = eval_at(expr, variables, depth + 1)?;
            eval_unary(*op, &value)
        }
        Expr::Binary { op, left, right } => {
            if *op == BinaryOp::And {
                let left = eval_at(left, variables, depth + 1)?;
                if !truthy(&left) {
                    return Ok(Value::bool(false));
                }
                return Ok(Value::bool(truthy(&eval_at(right, variables, depth + 1)?)));
            }
            if *op == BinaryOp::Or {
                let left = eval_at(left, variables, depth + 1)?;
                if truthy(&left) {
                    return Ok(Value::bool(true));
                }
                return Ok(Value::bool(truthy(&eval_at(right, variables, depth + 1)?)));
            }

            let left = eval_at(left, variables, depth + 1)?;
            let right = eval_at(right, variables, depth + 1)?;
            eval_binary(*op, &left, &right)
        }
        Expr::Ternary {
            condition,
            then_branch,
            else_branch,
        } => {
            if truthy(&eval_at(condition, variables, depth + 1)?) {
                eval_at(then_branch, variables, depth + 1)
            } else {
                eval_at(else_branch, variables, depth + 1)
            }
        }
    }
}

fn eval_unary(op: UnaryOp, value: &Value) -> Result<Value, TemplateError> {
    match op {
        UnaryOp::Not => Ok(Value::bool(!truthy(value))),
        UnaryOp::Pos => {
            if value.as_i64().is_some() || value.as_f64().is_some() {
                Ok(value.clone())
            } else {
                Err(TemplateError::Type("unary + expects a number".into()))
            }
        }
        UnaryOp::Neg => {
            if let Some(integer) = value.as_i64()
                && let Some(negated) = integer.checked_neg()
            {
                return Ok(Value::integer(negated));
            }

            let number = exact_f64(value).ok_or_else(|| arithmetic_error(value))?;
            Ok(Value::number(-number))
        }
    }
}

fn eval_binary(op: BinaryOp, left: &Value, right: &Value) -> Result<Value, TemplateError> {
    match op {
        BinaryOp::Add if left.as_str().is_some() || right.as_str().is_some() => {
            let left = render_value(left)?;
            let right = render_value(right)?;
            Ok(Value::string(format!("{left}{right}")))
        }
        BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul | BinaryOp::Div | BinaryOp::Rem => {
            numeric_binary(op, left, right)
        }
        BinaryOp::Eq => Ok(Value::bool(values_equal(left, right))),
        BinaryOp::Ne => Ok(Value::bool(!values_equal(left, right))),
        BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge => {
            Ok(Value::bool(compare(op, left, right)?))
        }
        BinaryOp::And | BinaryOp::Or => unreachable!("short-circuited above"),
    }
}

/// `as_f64` refuses integers that cannot be represented exactly. Such a value is
/// still a number, so report it as a precision problem instead of claiming it is
/// not a number at all.
fn arithmetic_error(value: &Value) -> TemplateError {
    if value.as_i64().is_some() {
        return TemplateError::Precision(format!(
            "integer {value:?} cannot be represented exactly as a floating point number"
        ));
    }
    TemplateError::Type("arithmetic expects numbers".into())
}

fn numeric_binary(op: BinaryOp, left: &Value, right: &Value) -> Result<Value, TemplateError> {
    if let (Some(left_int), Some(right_int)) = (left.as_i64(), right.as_i64()) {
        let exact = match op {
            BinaryOp::Add => left_int.checked_add(right_int),
            BinaryOp::Sub => left_int.checked_sub(right_int),
            BinaryOp::Mul => left_int.checked_mul(right_int),
            BinaryOp::Rem if right_int != 0 => left_int.checked_rem(right_int),
            // Integer division stays exact when it divides evenly; otherwise it
            // falls through to floating point.
            BinaryOp::Div if right_int != 0 => left_int
                .checked_div(right_int)
                .filter(|quotient| quotient.checked_mul(right_int) == Some(left_int)),
            _ => None,
        };
        if let Some(result) = exact {
            return Ok(Value::integer(result));
        }
        if matches!(op, BinaryOp::Div | BinaryOp::Rem) && right_int == 0 {
            return Err(TemplateError::Type("division by zero".into()));
        }
    }

    let left = exact_f64(left).ok_or_else(|| arithmetic_error(left))?;
    let right = exact_f64(right).ok_or_else(|| arithmetic_error(right))?;

    // Division by zero is reported as such whatever the operands are: letting the
    // float path produce `inf`/`NaN` surfaced it later as "number is not finite",
    // an answer about the result's range instead of the expression's error.
    if matches!(op, BinaryOp::Div | BinaryOp::Rem) && right == 0.0 {
        return Err(TemplateError::Type("division by zero".into()));
    }

    let result = match op {
        BinaryOp::Add => left + right,
        BinaryOp::Sub => left - right,
        BinaryOp::Mul => left * right,
        BinaryOp::Div => left / right,
        BinaryOp::Rem => left % right,
        _ => unreachable!("not a numeric operator"),
    };
    Ok(Value::number(result))
}

fn compare(op: BinaryOp, left: &Value, right: &Value) -> Result<bool, TemplateError> {
    if let (Some(left), Some(right)) = (left.as_i64(), right.as_i64()) {
        return Ok(match op {
            BinaryOp::Lt => left < right,
            BinaryOp::Le => left <= right,
            BinaryOp::Gt => left > right,
            BinaryOp::Ge => left >= right,
            _ => unreachable!("not a comparison"),
        });
    }

    if let (Some(left), Some(right)) = (left.as_str(), right.as_str()) {
        return Ok(match op {
            BinaryOp::Lt => left < right,
            BinaryOp::Le => left <= right,
            BinaryOp::Gt => left > right,
            BinaryOp::Ge => left >= right,
            _ => unreachable!("not a comparison"),
        });
    }

    let left = exact_f64(left).ok_or_else(|| comparison_error(left))?;
    let right = exact_f64(right).ok_or_else(|| comparison_error(right))?;

    Ok(match op {
        BinaryOp::Lt => left < right,
        BinaryOp::Le => left <= right,
        BinaryOp::Gt => left > right,
        BinaryOp::Ge => left >= right,
        _ => unreachable!("not a comparison"),
    })
}

pub(crate) fn values_equal(left: &Value, right: &Value) -> bool {
    if left.is_null() || right.is_null() {
        return left.is_null() && right.is_null();
    }
    if let (Some(left), Some(right)) = (left.as_bool(), right.as_bool()) {
        return left == right;
    }
    if let (Some(left), Some(right)) = (left.as_i64(), right.as_i64()) {
        return left == right;
    }
    if let (Some(left), Some(right)) = (left.as_str(), right.as_str()) {
        return left == right;
    }
    // `Value` equality is value based (see data-core), so arrays, objects and
    // numbers (including integers vs. integral floats) compare by content.
    left == right
}

fn truthy(value: &Value) -> bool {
    if value.is_null() {
        return false;
    }
    if let Some(value) = value.as_bool() {
        return value;
    }
    if let Some(value) = value.as_i64() {
        return value != 0;
    }
    if let Some(value) = value.as_f64() {
        return value != 0.0;
    }
    if let Some(value) = value.as_str() {
        return !value.is_empty();
    }

    true
}

/// Exact `f64` representation: `as_f64` refuses integers that would lose
/// precision, so callers can tell "not a number" from "number too large".
fn exact_f64(value: &Value) -> Option<f64> {
    value.as_f64()
}

fn comparison_error(value: &Value) -> TemplateError {
    if value.as_i64().is_some() {
        return TemplateError::Precision(format!(
            "integer {value:?} cannot be compared exactly with a floating point number"
        ));
    }
    TemplateError::Type("comparison expects numbers or strings".into())
}

pub(crate) fn render_value(value: &Value) -> Result<String, TemplateError> {
    if value.is_null() {
        return Ok(String::new());
    }
    if let Some(value) = value.as_bool() {
        return Ok(value.to_string());
    }
    if let Some(value) = value.as_i64() {
        return Ok(value.to_string());
    }
    if let Some(value) = value.as_f64() {
        return Ok(value.to_string());
    }
    if let Some(value) = value.as_str() {
        return Ok(value.to_owned());
    }

    Ok(value.to_json()?.to_string())
}

/// Depth of an expression tree, computed iteratively so measuring it cannot
/// itself overflow the stack.
/// Maximum expression nesting. Parsing enforces it while building the AST and
/// evaluation enforces it again so a hand-built or deeply chained expression can
/// never recurse until the process stack overflows (a stack overflow aborts the
/// process, it is not catchable as `TemplateError`).
const MAX_DEPTH: usize = 128;
