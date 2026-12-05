//! In-memory per-file quality scores.

use crate::InMemoryStore;
use async_trait::async_trait;
use foundry_app::{FileQualityScoreRepository, RepoError};
use foundry_domain::{
    FILE_QUALITY_AWARD_POINTS, FILE_QUALITY_LEVELS, FILE_QUALITY_MAX_POINTS, FileQualityScoreDAO,
};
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
        // `file_quality_scores.level` has `check (level between 1 and 4)` in Postgres
        // (`migrations/0089_file_quality_scores.sql`): a write outside the four levels is
        // refused there and has to be refused here as well, or a caller that bypasses the
        // service (`FileQualityScoreService` checks the level itself) would store a row the
        // other adapter cannot hold.
        if !FILE_QUALITY_LEVELS.contains(&level) {
            return Err(RepoError::Invalid(format!(
                "file quality level {level} is not one of 1..=4"
            )));
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::InMemoryStore;

    /// A level Postgres' `check (level between 1 and 4)` would refuse is refused here too.
    ///
    /// `migrations/0089_file_quality_scores.sql` bounds the level, and the service checks it
    /// before calling, so the write paths that reach the repository directly (`code` awards,
    /// tests of other services) were the ones that could store a row the other adapter cannot
    /// hold.
    #[tokio::test]
    async fn a_level_outside_one_to_four_is_refused() {
        let store = InMemoryStore::new();
        let project_id = Uuid::now_v7();
        let blob = "a".repeat(40);
        for level in [0u8, 5, 255] {
            assert!(
                matches!(
                    store
                        .award_file_quality_scores(project_id, level, std::slice::from_ref(&blob))
                        .await,
                    Err(RepoError::Invalid(_))
                ),
                "level {level} was accepted"
            );
        }
        assert!(store.file_quality_scores.read().unwrap().is_empty());

        store
            .award_file_quality_scores(project_id, 4, std::slice::from_ref(&blob))
            .await
            .unwrap();
        assert_eq!(store.file_quality_scores.read().unwrap().len(), 1);
    }
}
