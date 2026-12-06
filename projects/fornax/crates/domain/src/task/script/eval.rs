//! Compiled program + task snapshot to values, issues and child counts.
//!
//! A pure function of what the caller passes in [`RuntimeContext`], with one deliberate exception:
//! a `count_*` call asks the `tasks` table when the caller has a connection, because the children
//! a previous mutation created are not in the aggregate snapshot (see [`count`](super::count)).
//!
//! Nothing here compiles or type-checks. The tree arriving here has already been accepted by
//! [`compile`](super::compile), which is what lets the evaluator match on shapes instead of
//! validating them a second time.

use std::collections::{BTreeMap, BTreeSet};

use uuid::Uuid;

use crate::task::definition::TitleContext;
use crate::{ChildState, TaskIssueCreate, TaskIssueTask, TaskState};

use super::ast::{CompareOp, Expression, ExpressionKind, PathRoot, Statement};
use super::count::{ChildFilter, child_count};
use super::syntax::{CompiledAction, CompiledExpression, VarType, VariableValue};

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
