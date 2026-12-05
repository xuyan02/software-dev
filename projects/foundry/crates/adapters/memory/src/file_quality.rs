//! In-memory per-file quality scores.

use crate::InMemoryStore;
use async_trait::async_trait;
use foundry_app::{FileQualityScoreRepository, RepoError};
use foundry_domain::{FILE_QUALITY_AWARD_POINTS, FILE_QUALITY_MAX_POINTS, FileQualityScoreDAO};
use uuid::Uuid;

#[async_trait]
impl FileQualityScoreRepository for InMemoryStore {
    async fn file_quality_scores(
        &self,
        project_id: Uuid,
        level: Option<u8>,
        blob_shas: &[String],
    ) -> Result<Vec<FileQualityScoreDAO>, RepoError> {
        let mut scores: Vec<FileQualityScoreDAO> = self
            .file_quality_scores
            .read()
            .expect("lock poisoned")
            .iter()
            .filter(|((project, blob, score_level), _)| {
                *project == project_id
                    && blob_shas.contains(blob)
                    && level.is_none_or(|level| level == *score_level)
            })
            .map(
                |((project_id, blob_sha, level), score)| FileQualityScoreDAO {
                    project_id: *project_id,
                    blob_sha: blob_sha.clone(),
                    level: *level,
                    score: *score,
                },
            )
            .collect();
        scores.sort_by(|left, right| {
            left.level
                .cmp(&right.level)
                .then_with(|| left.blob_sha.cmp(&right.blob_sha))
        });
        Ok(scores)
    }

    async fn award_file_quality_scores(
        &self,
        project_id: Uuid,
        level: u8,
        blob_shas: &[String],
    ) -> Result<(), RepoError> {
        let mut scores = self.file_quality_scores.write().expect("lock poisoned");
        for blob in blob_shas {
            let score = scores.entry((project_id, blob.clone(), level)).or_insert(0);
            *score = (*score + FILE_QUALITY_AWARD_POINTS).min(FILE_QUALITY_MAX_POINTS);
        }
        Ok(())
    }

    async fn retain_file_quality_scores(
        &self,
        project_id: Uuid,
        blob_shas: &[String],
    ) -> Result<(), RepoError> {
        self.file_quality_scores
            .write()
            .expect("lock poisoned")
            .retain(|(project, blob, _), _| *project != project_id || blob_shas.contains(blob));
        Ok(())
    }
}
