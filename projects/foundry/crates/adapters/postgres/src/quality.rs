//! Project quality level persistence.

use foundry_app::{QualityRepository, RepoError};
use foundry_domain::{MAX_STORED_LEVEL, ProjectQuality, ProjectQualityHistory, QualityStage};
use sqlx::{Postgres, Row, Transaction};
use uuid::Uuid;

use crate::{PostgresStore, backend};

impl PostgresStore {
    pub async fn project_quality(&self, project_id: Uuid) -> Result<ProjectQuality, RepoError> {
        // A read is a read: it must not create the row it is reading (that turned a deleted
        // project into a foreign-key violation), and a project that is not there is `NotFound`
        // (404) - the answer `QualityService::get` documents.
        //
        // Both statements share one transaction and the project row is held `for share`
        // while it is open. Checking on one connection and reading on another let a
        // concurrent `ProjectRepository::delete` (which locks the project `for update`)
        // commit in between: the read then answered the default grade for a project that
        // had just been removed instead of `NotFound`.
        let mut tx = self.pool.begin().await.map_err(backend)?;
        require_project(&mut tx, project_id).await?;
        let row = sqlx::query(
            "select requirement, interaction, visual, architecture, \
                    detail, code, product \
             from project_quality where project_id = $1",
        )
        .bind(project_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(backend)?;
        tx.commit().await.map_err(backend)?;
        let Some(row) = row else {
            // A project that has never had a level written has no row; its grade is the
            // default one, and reading it does not write it.
            return Ok(ProjectQuality::default());
        };
        Ok(ProjectQuality {
            requirement: row.get::<i16, _>("requirement") as u8,
            interaction: row.get::<i16, _>("interaction") as u8,
            visual: row.get::<i16, _>("visual") as u8,
            architecture: row.get::<i16, _>("architecture") as u8,
            detail: row.get::<i16, _>("detail") as u8,
            code: row.get::<i16, _>("code") as u8,
            product: row.get::<i16, _>("product") as u8,
        })
    }

    /// Raise one stage level. Never lowers it.
    pub async fn raise_project_quality(
        &self,
        project_id: Uuid,
        stage: QualityStage,
        level: u8,
        source: &str,
        task_id: Option<Uuid>,
        evidence: &str,
    ) -> Result<ProjectQuality, RepoError> {
        self.apply_project_quality(project_id, stage, level, source, task_id, evidence, true)
            .await
    }

    /// Set one stage level exactly. Product tests use this because they may
    /// downgrade a project after a regression.
    pub async fn set_project_quality(
        &self,
        project_id: Uuid,
        stage: QualityStage,
        level: u8,
        source: &str,
        task_id: Option<Uuid>,
        evidence: &str,
    ) -> Result<ProjectQuality, RepoError> {
        self.apply_project_quality(project_id, stage, level, source, task_id, evidence, false)
            .await
    }

    // The grade, its source and the evidence are one write; the flag says whether a
    // lower grade may replace a higher one. Splitting them into a struct would move the
    // same list to the two call sites.
    #[allow(clippy::too_many_arguments)]
    async fn apply_project_quality(
        &self,
        project_id: Uuid,
        stage: QualityStage,
        level: u8,
        source: &str,
        task_id: Option<Uuid>,
        evidence: &str,
        only_raise: bool,
    ) -> Result<ProjectQuality, RepoError> {
        if level > MAX_STORED_LEVEL {
            return Err(RepoError::Invalid(format!(
                "quality level {level} is outside 0..=4"
            )));
        }
        let mut tx = self.pool.begin().await.map_err(backend)?;
        // The existence check has to hold the project row for as long as the write does.
        // `ProjectRepository::delete` locks the project `for update`, so a check made on
        // another connection could pass and the delete commit before `ensure_row` ran -
        // which is exactly the foreign-key violation the check is here to prevent. Same
        // transaction, same connection, `for share`.
        require_project(&mut tx, project_id).await?;
        ensure_row(&mut tx, project_id).await?;
        let column = stage.column();
        let old: i16 = sqlx::query_scalar(&format!(
            "select {column} from project_quality where project_id = $1 for update"
        ))
        .bind(project_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(backend)?;
        let old = old as u8;
        let new = if only_raise { old.max(level) } else { level };
        if new != old {
            sqlx::query(&format!(
                "update project_quality set {column} = $2, updated_at = now() \
                 where project_id = $1"
            ))
            .bind(project_id)
            .bind(new as i16)
            .execute(&mut *tx)
            .await
            .map_err(backend)?;
            sqlx::query(
                "insert into project_quality_history \
                 (id, project_id, stage, old_level, new_level, source, task_id, evidence) \
                 values ($1, $2, $3, $4, $5, $6, $7, $8)",
            )
            .bind(Uuid::now_v7())
            .bind(project_id)
            .bind(stage.as_str())
            .bind(old as i16)
            .bind(new as i16)
            .bind(source)
            .bind(task_id)
            .bind(evidence)
            .execute(&mut *tx)
            .await
            .map_err(backend)?;
        }
        tx.commit().await.map_err(backend)?;
        self.project_quality(project_id).await
    }

    pub async fn project_quality_history(
        &self,
        project_id: Uuid,
        limit: usize,
    ) -> Result<Vec<ProjectQualityHistory>, RepoError> {
        // The table only grows (each `raise`/`set` appends a row and nothing removes one),
        // so the page size is part of the query instead of a window over the whole history.
        let rows = sqlx::query(
            "select id, stage, old_level, new_level, source, task_id, evidence, created_at \
             from project_quality_history where project_id = $1 \
             order by created_at desc, id desc \
             limit $2",
        )
        .bind(project_id)
        .bind(limit as i64)
        .fetch_all(&self.pool)
        .await
        .map_err(backend)?;
        rows.into_iter()
            .map(|row| {
                let stage: String = row.get("stage");
                let stage = QualityStage::parse(&stage)
                    .ok_or_else(|| RepoError::Backend(format!("unknown quality stage {stage}")))?;
                Ok(ProjectQualityHistory {
                    id: row.get("id"),
                    project_id,
                    stage,
                    old_level: stored_level(&row, "old_level")?,
                    new_level: stored_level(&row, "new_level")?,
                    source: row.get("source"),
                    task_id: row.get("task_id"),
                    evidence: row.get("evidence"),
                    created_at: row.get("created_at"),
                })
            })
            .collect()
    }
}

/// Read a stored level. The column is constrained to `0..=4` by
/// `0082_value_shape_constraints.sql`; a value outside it is a broken row, not a level, so it
/// is reported instead of being wrapped into `255` by a cast.
fn stored_level(row: &sqlx::postgres::PgRow, column: &str) -> Result<u8, RepoError> {
    let value: i16 = row.get(column);
    u8::try_from(value).map_err(|_| {
        RepoError::Backend(format!(
            "project_quality_history.{column} = {value} is outside 0..={MAX_STORED_LEVEL}"
        ))
    })
}

#[async_trait::async_trait]
impl QualityRepository for PostgresStore {
    async fn project_quality(&self, project_id: Uuid) -> Result<ProjectQuality, RepoError> {
        PostgresStore::project_quality(self, project_id).await
    }

    async fn project_quality_history(
        &self,
        project_id: Uuid,
        limit: usize,
    ) -> Result<Vec<ProjectQualityHistory>, RepoError> {
        PostgresStore::project_quality_history(self, project_id, limit).await
    }

    async fn raise_project_quality(
        &self,
        project_id: Uuid,
        stage: QualityStage,
        level: u8,
        source: &str,
        task_id: Option<Uuid>,
        evidence: &str,
    ) -> Result<ProjectQuality, RepoError> {
        PostgresStore::raise_project_quality(
            self, project_id, stage, level, source, task_id, evidence,
        )
        .await
    }

    async fn set_project_quality(
        &self,
        project_id: Uuid,
        stage: QualityStage,
        level: u8,
        source: &str,
        task_id: Option<Uuid>,
        evidence: &str,
    ) -> Result<ProjectQuality, RepoError> {
        PostgresStore::set_project_quality(
            self, project_id, stage, level, source, task_id, evidence,
        )
        .await
    }
}

async fn ensure_row(tx: &mut Transaction<'_, Postgres>, project_id: Uuid) -> Result<(), RepoError> {
    sqlx::query("insert into project_quality (project_id) values ($1) on conflict do nothing")
        .bind(project_id)
        .execute(&mut **tx)
        .await
        .map_err(backend)?;
    Ok(())
}

/// Fail with `NotFound` unless the project exists, holding the project row for the rest of
/// the transaction.
///
/// `project_quality.project_id` references `projects (id)`, so writing the row of a project
/// that does not exist is a foreign key violation. `map_write_error` answers that 23503 as
/// `NotFound` like the caller expects, but only once the write has already failed; checking
/// first answers the same class without relying on a failed statement. `for share` conflicts
/// with the `for update` that `ProjectRepository::delete` takes, so the check cannot pass and
/// the delete commit underneath it.
async fn require_project(
    tx: &mut Transaction<'_, Postgres>,
    project_id: Uuid,
) -> Result<(), RepoError> {
    let exists: Option<i32> = sqlx::query_scalar("select 1 from projects where id = $1 for share")
        .bind(project_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(backend)?;
    if exists.is_none() {
        return Err(RepoError::NotFound);
    }
    Ok(())
}
