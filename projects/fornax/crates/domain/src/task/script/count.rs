//! Which children a `count_*` call counts.
//!
//! The answer has two sources and they cover different halves, which is why they are joined here
//! and nowhere else: the `tasks` table holds the children a previous mutation left there, and
//! `RuntimeContext::created_children` holds the ones this mutation created - the table cannot
//! answer for those yet, and the aggregate snapshot is older than the row the same transaction can
//! read.
//!
//! Both halves are narrowed by the same [`ChildFilter`], so the result word list (`failed`,
//! `abandoned`, …) is stated once: a new filter, or a change to what counts as an abandoned child,
//! touches this file and nothing else.

use uuid::Uuid;

use crate::{ChildState, TaskState};

use super::eval::{RuntimeContext, RuntimeError};

/// Which children [`child_count`] counts.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ChildFilter {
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
    pub(super) fn state_clause(self) -> &'static str {
        match self {
            ChildFilter::All => "",
            ChildFilter::Active => " and state in ('pending', 'in_progress')",
            ChildFilter::Failed => " and state = 'failed'",
            ChildFilter::Abandoned => " and state = 'completed' and result = 'abandoned'",
        }
    }

    pub(super) fn accepts(self, child: &ChildState) -> bool {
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
pub(super) async fn child_count(
    context: &mut RuntimeContext<'_>,
    workflow: &str,
    filter: ChildFilter,
) -> Result<i64, RuntimeError> {
    // The children this mutation created are not in the table yet, so the table is asked
    // only about the rest and the created ones are added on top.
    let created = created_children_matching(context.created_children.as_slice(), workflow, filter);
    let stored: i64 = match context.conn.as_deref_mut() {
        Some(conn) => {
            // A count, not the id list: the answer is a number, and the caller has no use
            // for the rows that produce it.
            let query = format!(
                "select count(*) from tasks where parent_id = $1 and workflow = $2{} \
                 and not (id = any($3))",
                filter.state_clause()
            );
            sqlx::query_scalar::<_, i64>(&query)
                .bind(context.task_id)
                .bind(workflow)
                .bind(&created)
                .fetch_one(&mut *conn)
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
            .filter(|child| !created.contains(&child.task_id))
            .count() as i64,
    };
    Ok(stored + created.len() as i64)
}

/// The ids of the children this mutation created that `workflow` and `filter` accept.
///
/// These are the children no table holds yet, so they are narrowed here; a stored child's
/// state in the snapshot is older than the row the same transaction can read, so it is never
/// counted from the aggregate.
pub(super) fn created_children_matching(
    created: &[ChildState],
    workflow: &str,
    filter: ChildFilter,
) -> Vec<Uuid> {
    created
        .iter()
        .filter(|child| child.workflow.as_str() == workflow && filter.accepts(child))
        .map(|child| child.task_id)
        .collect()
}
#[cfg(test)]
mod tests {
    use super::{ChildFilter, created_children_matching};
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
    fn a_count_adds_only_the_children_this_mutation_created() {
        // What this mutation created so far: two running children, one failed, and one of a
        // workflow the count does not ask about.
        let created = [
            child("group", TaskState::Pending, None),
            child("group", TaskState::InProgress, None),
            child("group", TaskState::Failed, None),
            child("other", TaskState::Pending, None),
        ];

        assert_eq!(
            created_children_matching(&created, "group", ChildFilter::Active).len(),
            2
        );
        assert_eq!(
            created_children_matching(&created, "group", ChildFilter::All).len(),
            3
        );
        assert_eq!(
            created_children_matching(&created, "group", ChildFilter::Failed).len(),
            1
        );
        // A created child of another workflow is not part of this count.
        assert_eq!(
            created_children_matching(&created, "other", ChildFilter::All).len(),
            1
        );
        assert!(created_children_matching(&created, "group", ChildFilter::Abandoned).is_empty());
    }

    #[test]
    fn abandoned_children_are_counted_as_what_they_are() {
        let abandoned = child("group", TaskState::Completed, Some("abandoned"));
        let merged = child("group", TaskState::Completed, Some("merged"));
        let abandoned_id = abandoned.task_id;
        assert_eq!(
            created_children_matching(&[abandoned, merged], "group", ChildFilter::Abandoned),
            vec![abandoned_id]
        );
    }
}
