//! Postgres storage for Issue/Task and comment/Task relations.

use async_trait::async_trait;
use foundry_app::{RepoError, TaskRelationRepository};
use foundry_domain::{CodeCommentTaskRelation, IssueTaskRelation};
use sqlx::{Postgres, Transaction};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{PostgresStore, backend, map_write_error};

/// Insert an active Issue relation inside a task mutation transaction.
pub(crate) async fn insert_issue_relation_row(
    tx: &mut Transaction<'_, Postgres>,
    issue_id: Uuid,
    task_id: Uuid,
    at: OffsetDateTime,
) -> Result<(), RepoError> {
    sqlx::query(
        "insert into issue_task_relations (id, issue_id, task_id, created_at, released_at) \
         values ($1, $2, $3, $4, null)",
    )
    .bind(Uuid::now_v7())
    .bind(issue_id)
    .bind(task_id)
    .bind(at)
    .execute(&mut **tx)
    .await
    .map_err(|error| match error {
        // `issue_id` and `task_id` are foreign keys on this row
        // (`0094_task_relations.sql`), so a relation written as part of a task
        // mutation can still name an Issue that is not there. Keep the
        // duplicate message the memory adapter gives the same write; every
        // other SQLSTATE goes through the shared mapping, which answers a
        // missing foreign key as `NotFound` rather than `Backend`.
        sqlx::Error::Database(database) if database.is_unique_violation() => RepoError::Duplicate(
            format!("issue {issue_id} is already handled by another task"),
        ),
        other => map_write_error(other),
    })?;
    Ok(())
}

#[async_trait]
impl TaskRelationRepository for PostgresStore {
    async fn bind_issue(
        &self,
        issue_id: Uuid,
        task_id: Uuid,
        at: OffsetDateTime,
    ) -> Result<(), RepoError> {
        let result = sqlx::query(
            "insert into issue_task_relations (id, issue_id, task_id, created_at, released_at) \
             select $1, i.id, t.id, $4, null \
             from issues i join tasks t on t.id = $3 and t.project_id = i.project_id \
             where i.id = $2",
        )
        .bind(Uuid::now_v7())
        .bind(issue_id)
        .bind(task_id)
        .bind(at)
        .execute(self.pool())
        .await
        .map_err(map_write_error)?;
        if result.rows_affected() == 0 {
            return Err(RepoError::NotFound);
        }
        Ok(())
    }

    async fn unbind_issue(
        &self,
        issue_id: Uuid,
        task_id: Uuid,
        at: OffsetDateTime,
    ) -> Result<(), RepoError> {
        sqlx::query(
            "update issue_task_relations set released_at = $3 \
             where issue_id = $1 and task_id = $2 and released_at is null",
        )
        .bind(issue_id)
        .bind(task_id)
        .bind(at)
        .execute(self.pool())
        .await
        .map_err(map_write_error)?;
        Ok(())
    }

    async fn bind_comment(
        &self,
        comment_id: Uuid,
        task_id: Uuid,
        at: OffsetDateTime,
    ) -> Result<(), RepoError> {
        let result = sqlx::query(
            "insert into code_comment_task_relations \
             (id, comment_id, task_id, created_at, released_at) \
             select $1, c.id, t.id, $4, null \
             from code_comments c join tasks t on t.id = $3 and t.project_id = c.project_id \
             where c.id = $2",
        )
        .bind(Uuid::now_v7())
        .bind(comment_id)
        .bind(task_id)
        .bind(at)
        .execute(self.pool())
        .await
        .map_err(map_write_error)?;
        if result.rows_affected() == 0 {
            return Err(RepoError::NotFound);
        }
        Ok(())
    }

    async fn unbind_comment(
        &self,
        comment_id: Uuid,
        task_id: Uuid,
        at: OffsetDateTime,
    ) -> Result<(), RepoError> {
        sqlx::query(
            "update code_comment_task_relations set released_at = $3 \
             where comment_id = $1 and task_id = $2 and released_at is null",
        )
        .bind(comment_id)
        .bind(task_id)
        .bind(at)
        .execute(self.pool())
        .await
        .map_err(map_write_error)?;
        Ok(())
    }

    async fn release_task(&self, task_id: Uuid, at: OffsetDateTime) -> Result<(), RepoError> {
        sqlx::query(
            "update issue_task_relations set released_at = $2 \
             where task_id = $1 and released_at is null",
        )
        .bind(task_id)
        .bind(at)
        .execute(self.pool())
        .await
        .map_err(map_write_error)?;
        sqlx::query(
            "update code_comment_task_relations set released_at = $2 \
             where task_id = $1 and released_at is null",
        )
        .bind(task_id)
        .bind(at)
        .execute(self.pool())
        .await
        .map_err(map_write_error)?;
        Ok(())
    }

    async fn task_issue_relations(
        &self,
        task_id: Uuid,
    ) -> Result<Vec<IssueTaskRelation>, RepoError> {
        let rows: Vec<(Uuid, Uuid, Uuid, OffsetDateTime, Option<OffsetDateTime>)> = sqlx::query_as(
            "select id, issue_id, task_id, created_at, released_at \
             from issue_task_relations where task_id = $1 \
             order by created_at desc, id desc",
        )
        .bind(task_id)
        .fetch_all(self.pool())
        .await
        .map_err(backend)?;
        Ok(rows
            .into_iter()
            .map(
                |(id, issue_id, task_id, created_at, released_at)| IssueTaskRelation {
                    id,
                    issue_id,
                    task_id,
                    created_at,
                    released_at,
                },
            )
            .collect())
    }

    async fn task_comment_relations(
        &self,
        task_id: Uuid,
    ) -> Result<Vec<CodeCommentTaskRelation>, RepoError> {
        let rows: Vec<(Uuid, Uuid, Uuid, OffsetDateTime, Option<OffsetDateTime>)> = sqlx::query_as(
            "select id, comment_id, task_id, created_at, released_at \
             from code_comment_task_relations where task_id = $1 \
             order by created_at desc, id desc",
        )
        .bind(task_id)
        .fetch_all(self.pool())
        .await
        .map_err(backend)?;
        Ok(rows
            .into_iter()
            .map(
                |(id, comment_id, task_id, created_at, released_at)| CodeCommentTaskRelation {
                    id,
                    comment_id,
                    task_id,
                    created_at,
                    released_at,
                },
            )
            .collect())
    }

    async fn issue_task_relations(
        &self,
        issue_id: Uuid,
    ) -> Result<Vec<IssueTaskRelation>, RepoError> {
        let rows: Vec<(Uuid, Uuid, Uuid, OffsetDateTime, Option<OffsetDateTime>)> = sqlx::query_as(
            "select id, issue_id, task_id, created_at, released_at \
             from issue_task_relations where issue_id = $1 \
             order by created_at desc, id desc",
        )
        .bind(issue_id)
        .fetch_all(self.pool())
        .await
        .map_err(backend)?;
        Ok(rows
            .into_iter()
            .map(
                |(id, issue_id, task_id, created_at, released_at)| IssueTaskRelation {
                    id,
                    issue_id,
                    task_id,
                    created_at,
                    released_at,
                },
            )
            .collect())
    }

    async fn comment_task_relations(
        &self,
        comment_id: Uuid,
    ) -> Result<Vec<CodeCommentTaskRelation>, RepoError> {
        let rows: Vec<(Uuid, Uuid, Uuid, OffsetDateTime, Option<OffsetDateTime>)> = sqlx::query_as(
            "select id, comment_id, task_id, created_at, released_at \
             from code_comment_task_relations where comment_id = $1 \
             order by created_at desc, id desc",
        )
        .bind(comment_id)
        .fetch_all(self.pool())
        .await
        .map_err(backend)?;
        Ok(rows
            .into_iter()
            .map(
                |(id, comment_id, task_id, created_at, released_at)| CodeCommentTaskRelation {
                    id,
                    comment_id,
                    task_id,
                    created_at,
                    released_at,
                },
            )
            .collect())
    }

    async fn active_issue_ids(&self, project_id: Uuid) -> Result<Vec<Uuid>, RepoError> {
        let rows: Vec<Uuid> = sqlx::query_scalar(
            "select r.issue_id from issue_task_relations r \
             join issues i on i.id = r.issue_id \
             where i.project_id = $1 and r.released_at is null",
        )
        .bind(project_id)
        .fetch_all(self.pool())
        .await
        .map_err(backend)?;
        Ok(rows)
    }
}
