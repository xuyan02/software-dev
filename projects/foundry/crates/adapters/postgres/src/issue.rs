//! `IssueRepository`: the aggregate snapshot and the `issue_comments` projection.

use crate::{PostgresStore, actor_kind, backend, enum_text, from_json, map_write_error, to_json};
use async_trait::async_trait;
use foundry_app::{IssueFilter, IssueRepository, RepoError};
use foundry_domain::{Actor, Issue};
use serde_json::Value;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

pub(crate) async fn insert_issue_row(
    tx: &mut Transaction<'_, Postgres>,
    issue: &Issue,
) -> Result<(), RepoError> {
    let body = to_json(issue)?;
    sqlx::query(
        "insert into issues \
         (id, project_id, kind, status, pool, title, source_kind, reporter_kind, reporter_id, \
          assignee_kind, assignee_id, severity, area, duplicate_of, version, body, \
          created_at, updated_at) \
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18)",
    )
    .bind(issue.id)
    .bind(issue.project_id)
    .bind(issue.kind.as_str())
    .bind(issue.status.as_str())
    .bind(issue.pool.map(|pool| pool.as_str()))
    .bind(&issue.title)
    .bind(issue.source.kind.as_str())
    .bind(actor_kind(&issue.reporter))
    .bind(issue.reporter.id())
    .bind(issue.assignee.as_ref().map(actor_kind))
    .bind(issue.assignee.as_ref().map(Actor::id))
    .bind(issue.severity.map(|value| enum_text(&value)).transpose()?)
    .bind(&issue.area)
    .bind(issue.duplicate_of)
    .bind(issue.version as i32)
    .bind(body)
    .bind(issue.created_at)
    .bind(issue.updated_at)
    .execute(&mut **tx)
    .await
    .map_err(map_write_error)?;
    sync_comments(tx, issue).await
}

#[async_trait]
impl IssueRepository for PostgresStore {
    async fn insert(&self, issue: &Issue) -> Result<(), RepoError> {
        let mut tx = self.pool.begin().await.map_err(backend)?;
        insert_issue_row(&mut tx, issue).await?;
        tx.commit().await.map_err(backend)?;
        Ok(())
    }

    async fn save(&self, issue: &Issue, expected_version: u32) -> Result<(), RepoError> {
        let body = to_json(issue)?;
        let mut tx = self.pool.begin().await.map_err(backend)?;
        let result = sqlx::query(
            "update issues set kind = $3, status = $4, pool = $5, title = $6, source_kind = $7, \
             reporter_kind = $8, reporter_id = $9, assignee_kind = $10, assignee_id = $11, \
             severity = $12, area = $13, duplicate_of = $14, version = $15, body = $16, \
             updated_at = $17 \
             where id = $1 and version = $2",
        )
        .bind(issue.id)
        .bind(expected_version as i32)
        .bind(issue.kind.as_str())
        .bind(issue.status.as_str())
        .bind(issue.pool.map(|pool| pool.as_str()))
        .bind(&issue.title)
        .bind(issue.source.kind.as_str())
        .bind(actor_kind(&issue.reporter))
        .bind(issue.reporter.id())
        .bind(issue.assignee.as_ref().map(actor_kind))
        .bind(issue.assignee.as_ref().map(Actor::id))
        .bind(issue.severity.map(|value| enum_text(&value)).transpose()?)
        .bind(&issue.area)
        .bind(issue.duplicate_of)
        .bind(issue.version as i32)
        .bind(body)
        .bind(issue.updated_at)
        .execute(&mut *tx)
        .await
        .map_err(map_write_error)?;
        if result.rows_affected() == 0 {
            return Err(
                PostgresStore::cas_error(&mut *tx, "issues", issue.id, expected_version).await,
            );
        }
        sync_comments(&mut tx, issue).await?;
        tx.commit().await.map_err(backend)?;
        Ok(())
    }

    async fn get(&self, id: Uuid) -> Result<Option<Issue>, RepoError> {
        let body: Option<Value> = sqlx::query_scalar("select body from issues where id = $1")
            .bind(id)
            .fetch_optional(&self.pool)
            .await
            .map_err(backend)?;
        body.map(from_json).transpose()
    }

    async fn list(&self, project_id: Uuid, filter: IssueFilter) -> Result<Vec<Issue>, RepoError> {
        let status = filter.status.map(|status| status.as_str().to_string());
        let kind = filter.kind.map(|kind| kind.as_str().to_string());
        let source = filter.source.map(|source| source.as_str().to_string());
        let pool = filter.pool.map(|pool| pool.as_str().to_string());
        let bodies: Vec<Value> = sqlx::query_scalar(
            "select body from issues where project_id = $1 \
             and ($2::text is null or status = $2) \
             and ($3::text is null or kind = $3) \
             and ($4::text is null or source_kind = $4) \
             and ($5::text is null or assignee_id = $5) \
             and ($6::text is null or strpos(lower(title || ' ' || coalesce(body->>'description', '')), lower($6)) > 0) \
             and ($7::text is null or pool = $7) \
             order by created_at desc",
        )
        .bind(project_id)
        .bind(status)
        .bind(kind)
        .bind(source)
        .bind(filter.assignee)
        .bind(filter.text)
        .bind(pool)
        .fetch_all(&self.pool)
        .await
        .map_err(backend)?;
        bodies.into_iter().map(from_json).collect()
    }
}

async fn sync_comments(tx: &mut Transaction<'_, Postgres>, issue: &Issue) -> Result<(), RepoError> {
    sqlx::query("delete from issue_comments where issue_id = $1")
        .bind(issue.id)
        .execute(&mut **tx)
        .await
        .map_err(backend)?;
    for comment in &issue.comments {
        sqlx::query(
            "insert into issue_comments \
             (id, issue_id, author_kind, author_id, body, internal, created_at) \
             values ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(comment.id)
        .bind(issue.id)
        .bind(actor_kind(&comment.author))
        .bind(comment.author.id())
        .bind(&comment.body)
        .bind(comment.internal)
        .bind(comment.created_at)
        .execute(&mut **tx)
        .await
        .map_err(backend)?;
    }
    Ok(())
}
