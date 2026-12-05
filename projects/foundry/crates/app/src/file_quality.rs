//! Per-file quality scores for code review candidate rotation.

use crate::error::{RepoError, ServiceError};
use foundry_domain::{
    FILE_QUALITY_AWARD_POINTS, FILE_QUALITY_LEVELS, FILE_QUALITY_MAX_POINTS, FileQualityScoreDAO,
    valid_blob_sha,
};
use std::collections::BTreeSet;
use std::sync::Arc;
use uuid::Uuid;

#[async_trait::async_trait]
pub trait FileQualityScoreRepository: Send + Sync {
    /// Scores for the given blobs. `level` filters to one review level when set.
    async fn file_quality_scores(
        &self,
        project_id: Uuid,
        level: Option<u8>,
        blob_shas: &[String],
    ) -> Result<Vec<FileQualityScoreDAO>, RepoError>;

    /// Add the fixed award to every blob, capped at the maximum.
    async fn award_file_quality_scores(
        &self,
        project_id: Uuid,
        level: u8,
        blob_shas: &[String],
    ) -> Result<(), RepoError>;

    /// Delete scores whose blob is no longer present in the current tree.
    async fn retain_file_quality_scores(
        &self,
        project_id: Uuid,
        blob_shas: &[String],
    ) -> Result<(), RepoError>;
}

#[async_trait::async_trait]
pub trait FileQualityScoreUseCases: Send + Sync {
    async fn scores(
        &self,
        project_id: Uuid,
        level: Option<u8>,
        blob_shas: &[String],
    ) -> Result<Vec<FileQualityScoreDAO>, ServiceError>;

    /// Award every valid blob at one level and return the updated scores.
    async fn award(
        &self,
        project_id: Uuid,
        level: u8,
        blob_shas: &[String],
    ) -> Result<Vec<FileQualityScoreDAO>, ServiceError>;

    /// Drop scores for blobs that are no longer in the repository tree.
    async fn prune(&self, project_id: Uuid, blob_shas: &[String]) -> Result<(), ServiceError>;
}

pub struct FileQualityScoreService<R> {
    scores: Arc<R>,
}

impl<R> FileQualityScoreService<R>
where
    R: FileQualityScoreRepository,
{
    pub fn new(scores: Arc<R>) -> Self {
        Self { scores }
    }
}

#[async_trait::async_trait]
impl<R> FileQualityScoreUseCases for FileQualityScoreService<R>
where
    R: FileQualityScoreRepository,
{
    async fn scores(
        &self,
        project_id: Uuid,
        level: Option<u8>,
        blob_shas: &[String],
    ) -> Result<Vec<FileQualityScoreDAO>, ServiceError> {
        if let Some(level) = level
            && !FILE_QUALITY_LEVELS.contains(&level)
        {
            return Err(ServiceError::Validation(format!(
                "file quality level {level} is outside 1..=4"
            )));
        }
        self.scores
            .file_quality_scores(project_id, level, blob_shas)
            .await
            .map_err(|error| ServiceError::Internal(error.to_string()))
    }

    async fn award(
        &self,
        project_id: Uuid,
        level: u8,
        blob_shas: &[String],
    ) -> Result<Vec<FileQualityScoreDAO>, ServiceError> {
        if !FILE_QUALITY_LEVELS.contains(&level) {
            return Err(ServiceError::Validation(format!(
                "file quality level {level} is outside 1..=4"
            )));
        }
        let blobs: Vec<String> = blob_shas
            .iter()
            .map(String::as_str)
            .map(str::trim)
            .filter(|blob| valid_blob_sha(blob))
            .map(str::to_string)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if blobs.is_empty() {
            return Ok(Vec::new());
        }
        self.scores
            .award_file_quality_scores(project_id, level, &blobs)
            .await
            .map_err(|error| ServiceError::Internal(error.to_string()))?;
        self.scores
            .file_quality_scores(project_id, Some(level), &blobs)
            .await
            .map_err(|error| ServiceError::Internal(error.to_string()))
    }

    async fn prune(&self, project_id: Uuid, blob_shas: &[String]) -> Result<(), ServiceError> {
        self.scores
            .retain_file_quality_scores(project_id, blob_shas)
            .await
            .map_err(|error| ServiceError::Internal(error.to_string()))
    }
}

/// The fixed review award, exposed for callers that display progress.
pub fn file_quality_award_points() -> u8 {
    FILE_QUALITY_AWARD_POINTS
}

/// The per-level maximum, exposed for callers that display progress.
pub fn file_quality_max_points() -> u8 {
    FILE_QUALITY_MAX_POINTS
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex;

    #[derive(Default)]
    struct MemoryScores {
        scores: Mutex<HashMap<(Uuid, String, u8), u8>>,
    }

    #[async_trait::async_trait]
    impl FileQualityScoreRepository for MemoryScores {
        async fn file_quality_scores(
            &self,
            project_id: Uuid,
            level: Option<u8>,
            blob_shas: &[String],
        ) -> Result<Vec<FileQualityScoreDAO>, RepoError> {
            let scores = self.scores.lock().expect("lock poisoned");
            Ok(scores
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
                .collect())
        }

        async fn award_file_quality_scores(
            &self,
            project_id: Uuid,
            level: u8,
            blob_shas: &[String],
        ) -> Result<(), RepoError> {
            let mut scores = self.scores.lock().expect("lock poisoned");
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
            self.scores
                .lock()
                .expect("lock poisoned")
                .retain(|(project, blob, _), _| *project != project_id || blob_shas.contains(blob));
            Ok(())
        }
    }

    #[tokio::test]
    async fn awards_are_capped_and_invalid_blobs_are_ignored() {
        let store = Arc::new(MemoryScores::default());
        let service = FileQualityScoreService::new(store);
        let blob = "a".repeat(40);
        for _ in 0..10 {
            service
                .award(Uuid::nil(), 2, &[blob.clone(), "not-a-blob".to_string()])
                .await
                .unwrap();
        }
        let scores = service.scores(Uuid::nil(), Some(2), &[blob]).await.unwrap();
        assert_eq!(scores.len(), 1);
        assert_eq!(scores[0].score, FILE_QUALITY_MAX_POINTS);
    }
}
