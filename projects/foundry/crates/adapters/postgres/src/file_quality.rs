//! Per-file quality score persistence.

use crate::{PostgresStore, backend, map_write_error};
use async_trait::async_trait;
use foundry_app::{FileQualityScoreRepository, RepoError};
use foundry_domain::{FILE_QUALITY_AWARD_POINTS, FILE_QUALITY_MAX_POINTS, FileQualityScoreDAO};
use uuid::Uuid;

#[async_trait]
impl FileQualityScoreRepository for PostgresStore {
    async fn file_quality_scores(
        &self,
        project_id: Uuid,
        level: Option<u8>,
        blob_shas: &[String],
    ) -> Result<Vec<FileQualityScoreDAO>, RepoError> {
        if blob_shas.is_empty() {
            return Ok(Vec::new());
        }
        let rows = sqlx::query_as::<_, (Uuid, String, i16, i16)>(
            "select project_id, blob_sha, level, score \
             from file_quality_scores \
             where project_id = $1 and blob_sha = any($2) \
               and ($3::smallint is null or level = $3) \
             order by level, blob_sha",
        )
        .bind(project_id)
        .bind(blob_shas)
        .bind(level.map(i16::from))
        .fetch_all(self.pool())
        .await
        .map_err(backend)?;
        Ok(rows
            .into_iter()
            .map(|(project_id, blob_sha, level, score)| FileQualityScoreDAO {
                project_id,
                blob_sha,
                level: level.max(0) as u8,
                score: score.max(0) as u8,
            })
            .collect())
    }

    async fn award_file_quality_scores(
        &self,
        project_id: Uuid,
        level: u8,
        blob_shas: &[String],
    ) -> Result<(), RepoError> {
        if blob_shas.is_empty() {
            return Ok(());
        }
        sqlx::query(
            "insert into file_quality_scores (project_id, blob_sha, level, score) \
             select $1, blob_sha, $3, $4 from unnest($2::text[]) as blob_sha \
             on conflict (project_id, blob_sha, level) do update \
             set score = least(file_quality_scores.score + $4, $5)",
        )
        .bind(project_id)
        .bind(blob_shas)
        .bind(i16::from(level))
        .bind(i16::from(FILE_QUALITY_AWARD_POINTS))
        .bind(i16::from(FILE_QUALITY_MAX_POINTS))
        .execute(self.pool())
        .await
        .map_err(map_write_error)?;
        Ok(())
    }

    async fn retain_file_quality_scores(
        &self,
        project_id: Uuid,
        blob_shas: &[String],
    ) -> Result<(), RepoError> {
        sqlx::query(
            "delete from file_quality_scores \
             where project_id = $1 and not (blob_sha = any($2))",
        )
        .bind(project_id)
        .bind(blob_shas)
        .execute(self.pool())
        .await
        .map_err(map_write_error)?;
        Ok(())
    }
}
