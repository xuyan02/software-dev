//! Scans for approved work that the control plane must accept.
//!
//! Both scans run once a second in `run_task_dispatcher` and each row costs the caller two
//! more queries (`ProjectRepository::get` and `MergeRequestService::for_task_review`), so
//! neither may return an unbounded result: `human_review` is a state the system expects tasks
//! to sit in for hours (the loop has a 20-attempt fast retry and a 300 s backoff), which means
//! the result set grows with the backlog, not with the work this tick has to do. The queries
//! therefore take `limit` and order by a stable key - the oldest rows first, so a backlog is
//! worked through in order instead of a fresh slice of an unordered result each tick - and the
//! `where` clauses carry the parts of "does this need an action" that the database can answer.

use fornax_app::RepoError;
use uuid::Uuid;

use crate::{PostgresStore, backend};

/// How many rows one scan may return. Calls a second apart with at least two queries per row
/// stay well inside the pool (`PostgresStore::connect` defaults to 10 connections).
pub const REVIEW_SCAN_LIMIT: i64 = 200;

impl PostgresStore {
    /// Arche-writing tasks waiting for human approval without an MR.
    ///
    /// Returns `(task_id, project_id, workflow, acceptor_id)`. `limit` is clamped to
    /// `1..=REVIEW_SCAN_LIMIT`, so `0` answers one row and a larger value answers at most
    /// `REVIEW_SCAN_LIMIT` rows.
    pub async fn arche_human_review_tasks(
        &self,
        limit: i64,
    ) -> Result<Vec<(Uuid, Uuid, String, Uuid)>, RepoError> {
        sqlx::query_as(
            "select t.id, t.project_id, t.workflow, \
                    (array_agg(a.account_id order by a.account_id))[1] \
             from tasks t \
             join task_actors a on a.task_id = t.id and a.active and a.role_key = 'acceptor' \
             where t.state = 'in_progress' \
               and t.stage = 'human_review' \
             group by t.id, t.project_id, t.workflow \
             order by min(t.updated_at), t.id \
             limit $1",
        )
        .bind(limit.clamp(1, REVIEW_SCAN_LIMIT))
        .fetch_all(&self.pool)
        .await
        .map_err(backend)
    }

    /// Pending arche merge requests whose project skips approvals.
    ///
    /// Returns `(project_id, merge_request_id, reviewer_account_id)`, where the reviewer is the
    /// project owner that stands in for a human approval. `limit` is clamped to
    /// `1..=REVIEW_SCAN_LIMIT`, so `0` answers one row and a larger value answers at most
    /// `REVIEW_SCAN_LIMIT` rows.
    pub async fn pending_auto_design_merges(
        &self,
        limit: i64,
    ) -> Result<Vec<(Uuid, Uuid, Uuid)>, RepoError> {
        sqlx::query_as(
            "select mr.project_id, mr.id, owner.account_id \
             from arche_merge_requests mr \
             join tasks t on t.id = mr.task_id \
             join projects p on p.id = mr.project_id \
             join lateral ( \
                 select pm.account_id \
                 from project_members pm \
                 join accounts a on a.id = pm.account_id \
                 where pm.project_id = mr.project_id \
                   and pm.role = 'owner' \
                   and a.kind = 'human' \
                   and a.status = 'active' \
                 order by pm.added_at, pm.account_id \
                 limit 1 \
             ) owner on true \
             where p.skip_human_review \
               and mr.merge_commit is null \
               and t.state = 'in_progress' \
               and t.stage in ('review', 'merge', 'human_review') \
             order by mr.created_at, mr.id \
             limit $1",
        )
        .bind(limit.clamp(1, REVIEW_SCAN_LIMIT))
        .fetch_all(&self.pool)
        .await
        .map_err(backend)
    }
}
