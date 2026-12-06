//! Postgres storage for task links.

use async_trait::async_trait;
use foundry_app::{RepoError, TaskLinkRepository};
use foundry_domain::{Actor, TaskLink, TaskLinkKind, TaskLinkRelation};
use serde_json::Value;
use sqlx::{Postgres, Transaction};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{PostgresStore, map_write_error};

pub(crate) async fn insert_task_link_row(
    tx: &mut Transaction<'_, Postgres>,
    link: &TaskLink,
) -> Result<(), RepoError> {
    sqlx::query(
        "insert into task_links \
         (id, task_id, kind, target_id, url, title, relation, created_by, created_at, metadata, active) \
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
    )
    .bind(link.id)
    .bind(link.task_id)
    .bind(link.kind.as_str())
    .bind(link.target_id)
    .bind(link.url.clone())
    .bind(link.title.clone())
    .bind(link.relation.as_str())
    .bind(serde_json::to_value(&link.created_by).map_err(backend)?)
    .bind(link.created_at)
    .bind(link.metadata.clone())
    .bind(link.active)
    .execute(&mut **tx)
    .await
    .map_err(|error| match error {
        // Keep the message the memory adapter gives the same write; every other SQLSTATE goes
        // through the shared mapping. `task_id` is the only foreign key on this row
        // (`0013_task_links.sql`): `target_id` is a plain column, so a link to a deleted issue
        // is refused by no constraint and only cleaned up by `deactivate_issue_links`. The
        // memory adapter does not re-check `task_id` yet (Issue
        // 01a247b4-5c1d-755e-987d-f5f91b8018d3), so this mapping keeps the write from being a
        // 500 there while the two backends still differ on it until that check lands.
        sqlx::Error::Database(database) if database.is_unique_violation() => {
            RepoError::Duplicate(format!("task link on {}", link.task_id))
        }
        other => map_write_error(other),
    })?;
    Ok(())
}

type TaskLinkRow = (
    Uuid,
    Uuid,
    String,
    Option<Uuid>,
    Option<String>,
    String,
    String,
    Value,
    OffsetDateTime,
    Value,
    bool,
);

#[async_trait]
impl TaskLinkRepository for PostgresStore {
    async fn list(&self, task_id: Uuid) -> Result<Vec<TaskLink>, RepoError> {
        let rows: Vec<TaskLinkRow> = sqlx::query_as(
            "select id, task_id, kind, target_id, url, title, relation, created_by, created_at, metadata, active \
             from task_links where task_id = $1 order by created_at, id",
        )
        .bind(task_id)
        .fetch_all(&self.pool)
        .await
        .map_err(backend)?;
        rows.into_iter().map(link_from_row).collect()
    }

    async fn list_by_target(
        &self,
        kind: TaskLinkKind,
        target_id: Uuid,
    ) -> Result<Vec<TaskLink>, RepoError> {
        let rows: Vec<TaskLinkRow> = sqlx::query_as(
            "select id, task_id, kind, target_id, url, title, relation, created_by, created_at, metadata, active \
             from task_links where kind = $1 and target_id = $2 order by created_at, id",
        )
        .bind(kind.as_str())
        .bind(target_id)
        .fetch_all(&self.pool)
        .await
        .map_err(backend)?;
        rows.into_iter().map(link_from_row).collect()
    }

    async fn get(&self, task_id: Uuid, link_id: Uuid) -> Result<Option<TaskLink>, RepoError> {
        let row: Option<TaskLinkRow> = sqlx::query_as(
            "select id, task_id, kind, target_id, url, title, relation, created_by, created_at, metadata, active \
             from task_links where task_id = $1 and id = $2",
        )
        .bind(task_id)
        .bind(link_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(backend)?;
        row.map(link_from_row).transpose()
    }

    async fn insert(&self, link: &TaskLink) -> Result<(), RepoError> {
        let mut tx = self.pool.begin().await.map_err(backend)?;
        insert_task_link_row(&mut tx, link).await?;
        tx.commit().await.map_err(backend)?;
        Ok(())
    }

    async fn delete(&self, task_id: Uuid, link_id: Uuid) -> Result<(), RepoError> {
        let affected = sqlx::query("delete from task_links where task_id = $1 and id = $2")
            .bind(task_id)
            .bind(link_id)
            .execute(&self.pool)
            .await
            .map_err(backend)?
            .rows_affected();
        if affected == 0 {
            return Err(RepoError::NotFound);
        }
        Ok(())
    }

    async fn deactivate_issue_links(&self, target_id: Uuid) -> Result<(), RepoError> {
        sqlx::query(
            "update task_links set active = false \
             where kind = 'issue' and target_id = $1 and active",
        )
        .bind(target_id)
        .execute(&self.pool)
        .await
        .map_err(backend)?;
        Ok(())
    }

    async fn insert_replacing_issue_handler(&self, link: &TaskLink) -> Result<(), RepoError> {
        let mut tx = self.pool.begin().await.map_err(backend)?;
        if let Some(target_id) = link.target_id {
            sqlx::query(
                "update task_links set active = false \
                 where kind = 'issue' and target_id = $1 and active",
            )
            .bind(target_id)
            .execute(&mut *tx)
            .await
            .map_err(backend)?;
        }
        insert_task_link_row(&mut tx, link).await?;
        tx.commit().await.map_err(backend)?;
        Ok(())
    }

    async fn activate_task_issue_links(&self, task_id: Uuid) -> Result<(), RepoError> {
        // A task may link the same issue through several relations (0013's
        // `task_links_target_uidx` allows that), but only one row per issue may
        // be active (`task_links_issue_active_uidx`, 0057); activating every row
        // for the issue made `start` fail with a unique violation.
        let issue_ids: Vec<Uuid> = sqlx::query_scalar(
            "select distinct target_id from task_links \
             where task_id = $1 and kind = 'issue' and target_id is not null",
        )
        .bind(task_id)
        .fetch_all(&self.pool)
        .await
        .map_err(backend)?;
        if issue_ids.is_empty() {
            return Ok(());
        }
        let mut tx = self.pool.begin().await.map_err(backend)?;
        for issue_id in issue_ids {
            sqlx::query(
                "update task_links set active = false \
                 where kind = 'issue' and target_id = $1 and active",
            )
            .bind(issue_id)
            .execute(&mut *tx)
            .await
            .map_err(backend)?;
            sqlx::query(
                "update task_links set active = true \
                 where id = ( \
                     select id from task_links \
                     where task_id = $1 and kind = 'issue' and target_id = $2 \
                     order by created_at desc, id desc \
                     limit 1 \
                 )",
            )
            .bind(task_id)
            .bind(issue_id)
            .execute(&mut *tx)
            .await
            .map_err(backend)?;
        }
        tx.commit().await.map_err(backend)?;
        Ok(())
    }
}

fn link_from_row(row: TaskLinkRow) -> Result<TaskLink, RepoError> {
    Ok(TaskLink {
        id: row.0,
        task_id: row.1,
        kind: TaskLinkKind::parse(&row.2)
            .ok_or_else(|| RepoError::Backend(format!("unknown task link kind {}", row.2)))?,
        target_id: row.3,
        url: row.4,
        title: row.5,
        relation: TaskLinkRelation::parse(&row.6)
            .ok_or_else(|| RepoError::Backend(format!("unknown task link relation {}", row.6)))?,
        active: row.10,
        created_by: serde_json::from_value::<Actor>(row.7).map_err(backend)?,
        created_at: row.8,
        metadata: row.9,
    })
}

fn backend(error: impl std::fmt::Display) -> RepoError {
    RepoError::Backend(error.to_string())
}
