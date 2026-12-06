//! `IssueRepository`: the aggregate snapshot and the `issue_comments` projection.

use crate::{PostgresStore, actor_kind, backend, enum_text, from_json, map_write_error, to_json};
use async_trait::async_trait;
use fornax_app::{IssueFilter, IssueRepository, RepoError};
use fornax_domain::{Actor, Issue, IssueComment};
use serde_json::Value;
use sqlx::{Postgres, Transaction};
use time::OffsetDateTime;
use uuid::Uuid;

/// Build the aggregate from its stored body, with the version and timestamp
/// columns as the authority.
///
/// The comment append updates `version`/`updated_at` columns and only the
/// `comments` key in the body, without rewriting the whole snapshot. Reading
/// the body alone therefore answered a stale `version`, and every transition
/// issued from that read failed its compare-and-swap with
/// `version_conflict: expected 2, current is 3` — which is why a verified issue
/// could never reach `resolved`/`closed`.
fn issue_from_row(
    body: Value,
    version: i32,
    updated_at: OffsetDateTime,
) -> Result<Issue, RepoError> {
    let mut issue: Issue = from_json(body)?;
    issue.version = u32::try_from(version)
        .map_err(|_| RepoError::Backend(format!("negative issue version {version}")))?;
    issue.updated_at = updated_at;
    Ok(issue)
}

/// Write the Issue aggregate snapshot and replace the issue's `issue_comments` projection.
///
/// The insert of the `issues` row is followed by `sync_comments`, which deletes every existing
/// `issue_comments` row of this issue and inserts the snapshot's comments again. A caller that
/// only wants to append a comment uses `IssueRepository::add_comment` (one row); callers of this
/// function pass the whole aggregate and get the same project-on-write as Postgres does inside
/// one transaction.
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
        let row: Option<(Value, i32, OffsetDateTime)> =
            sqlx::query_as("select body, version, updated_at from issues where id = $1")
                .bind(id)
                .fetch_optional(&self.pool)
                .await
                .map_err(backend)?;
        row.map(|(body, version, updated_at)| issue_from_row(body, version, updated_at))
            .transpose()
    }

    async fn add_comment(
        &self,
        issue_id: Uuid,
        comment: &IssueComment,
        expected_version: u32,
        events: &[fornax_domain::DomainEvent],
    ) -> Result<(), RepoError> {
        let mut tx = self.pool.begin().await.map_err(backend)?;
        // One update: bump the version and append to the snapshot's comment list. The comment
        // rows of the earlier comments are untouched - appending through `save` deleted and
        // re-inserted all of them, so the Nth comment cost N inserts.
        let comment_value =
            serde_json::to_value(comment).map_err(|error| RepoError::Backend(error.to_string()))?;
        let project_id: Option<Uuid> = sqlx::query_scalar(
            "update issues \
             set version = version + 1, updated_at = $3, \
                 body = jsonb_set(body, '{comments}', \
                                  coalesce(body -> 'comments', '[]'::jsonb) || jsonb_build_array($4::jsonb)) \
             where id = $1 and version = $2 \
             returning project_id",
        )
        .bind(issue_id)
        .bind(expected_version as i32)
        .bind(comment.created_at)
        .bind(comment_value)
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_write_error)?;
        let Some(project_id) = project_id else {
            return Err(
                PostgresStore::cas_error(&mut *tx, "issues", issue_id, expected_version).await,
            );
        };
        insert_comment_row(&mut tx, issue_id, comment).await?;
        // The comment row and the `IssueCommented` event of that one comment are written in
        // the same transaction, so a caller that sees success also knows the event exists.
        crate::task::append_events(&mut tx, project_id, events).await?;
        tx.commit().await.map_err(backend)?;
        Ok(())
    }

    async fn list(&self, project_id: Uuid, filter: IssueFilter) -> Result<Vec<Issue>, RepoError> {
        let status = filter.status.map(|status| status.as_str().to_string());
        let kind = filter.kind.map(|kind| kind.as_str().to_string());
        let source = filter.source.map(|source| source.as_str().to_string());
        let pool = filter.pool.map(|pool| pool.as_str().to_string());
        // `limit`/`offset` are part of the query, not a window applied to the answer: the
        // issue inbox of a long-lived project only grows, so "read every match and keep the
        // first fifty" was sized by the project's history rather than by the page.
        let rows: Vec<(Value, i32, OffsetDateTime)> = sqlx::query_as(
            "select body, version, updated_at from issues where project_id = $1 \
             and ($2::text is null or status = $2) \
             and ($3::text is null or kind = $3) \
             and ($4::text is null or source_kind = $4) \
             and ($5::text is null or assignee_id = $5) \
             and ($6::text is null or strpos(lower(title || ' ' || coalesce(body->>'description', '')), lower($6)) > 0) \
             and ($7::text is null or pool = $7) \
             order by created_at desc \
             limit $8 offset $9",
        )
        .bind(project_id)
        .bind(status)
        .bind(kind)
        .bind(source)
        .bind(filter.assignee)
        .bind(filter.text)
        .bind(pool)
        .bind(filter.limit.map(|limit| limit as i64))
        .bind(filter.offset.unwrap_or(0) as i64)
        .fetch_all(&self.pool)
        .await
        .map_err(backend)?;
        rows.into_iter()
            .map(|(body, version, updated_at)| issue_from_row(body, version, updated_at))
            .collect()
    }
}

async fn sync_comments(tx: &mut Transaction<'_, Postgres>, issue: &Issue) -> Result<(), RepoError> {
    sqlx::query("delete from issue_comments where issue_id = $1")
        .bind(issue.id)
        .execute(&mut **tx)
        .await
        .map_err(backend)?;
    for comment in &issue.comments {
        insert_comment_row(tx, issue.id, comment).await?;
    }
    Ok(())
}

/// Append one `issue_comments` row - the projection `IssueRepository::add_comment` grows by one
/// row per comment instead of rewriting the discussion.
async fn insert_comment_row(
    tx: &mut Transaction<'_, Postgres>,
    issue_id: Uuid,
    comment: &IssueComment,
) -> Result<(), RepoError> {
    sqlx::query(
        "insert into issue_comments \
         (id, issue_id, author_kind, author_id, body, internal, created_at) \
         values ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(comment.id)
    .bind(issue_id)
    .bind(actor_kind(&comment.author))
    .bind(comment.author.id())
    .bind(&comment.body)
    .bind(comment.internal)
    .bind(comment.created_at)
    .execute(&mut **tx)
    .await
    .map_err(backend)?;
    Ok(())
}
