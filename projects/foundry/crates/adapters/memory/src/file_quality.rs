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
        // Postgres returns before it touches the table when there is nothing to award
        // (`postgres/src/file_quality.rs`: `if blob_shas.is_empty() { return Ok(()) }`), so a
        // call with no blob has to be a no-op here as well - a level or a project this adapter
        // refuses must not turn that same call into an error.
        if blob_shas.is_empty() {
            return Ok(());
        }
        // `file_quality_scores.level` has `check (level between 1 and 4)` in Postgres
        // (`migrations/0089_file_quality_scores.sql`): a write outside the four levels is
        // refused by both adapters, but not with the same error class. The check violation is
        // SQLSTATE 23514 there, which `map_write_error` does not map, so Postgres answers
        // `Backend` (500) while this adapter answers `Invalid` (409). Issue
        // 01a247c8-589d-75f5-aa88-10d6c829d5b4 tracks the 23503/23514 mapping that would make
        // the two agree; until it lands, this note is the honest contract.
        if !FILE_QUALITY_LEVELS.contains(&level) {
            return Err(RepoError::Invalid(format!(
                "file quality level {level} is not one of 1..=4"
            )));
        }
        // `file_quality_scores.project_id` is a foreign key in Postgres
        // (`migrations/0089_file_quality_scores.sql`: `project_id uuid not null references
        // projects (id) on delete cascade`), so a write that names a project that is not there
        // stores nothing there. Written without the check, the in-memory adapter kept a row
        // under a project a `ProjectRepository::delete` had already removed, and no read
        // reaches it again: `file_quality_scores` and `retain_file_quality_scores` are both
        // called with the project id, and the delete does not run a second time for an id that
        // is gone. Postgres does not pre-check the project either: its `insert ... on conflict`
        // fails with 23503, which `map_write_error` answers with `Backend` (500) today, while
        // this adapter answers `NotFound` (404); the same Issue tracks that difference. The
        // project row is read under the same critical section that stores the scores, in the
        // `projects` -> `file_quality_scores` order `ProjectRepository::delete` takes its locks
        // in.
        let projects = self.projects.read().expect("lock poisoned");
        let mut scores = self.file_quality_scores.write().expect("lock poisoned");
        if !projects.contains_key(&project_id) {
            return Err(RepoError::NotFound);
        }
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
    use foundry_app::ProjectRepository;
    use foundry_domain::Project;

    fn project() -> Project {
        Project::new(
            "Foundry",
            None,
            "git@example.com:test/repo.git",
            Uuid::now_v7(),
        )
        .unwrap()
    }

    /// A level Postgres' `check (level between 1 and 4)` would refuse is refused here too.
    ///
    /// `migrations/0089_file_quality_scores.sql` bounds the level, and the service checks it
    /// before calling, so the write paths that reach the repository directly (`code` awards,
    /// tests of other services) were the ones that could store a row the other adapter cannot
    /// hold.
    #[tokio::test]
    async fn a_level_outside_one_to_four_is_refused() {
        let store = InMemoryStore::new();
        let project = project();
        ProjectRepository::insert(&store, &project).await.unwrap();
        let blob = "a".repeat(40);
        for level in [0u8, 5, 255] {
            assert!(
                matches!(
                    store
                        .award_file_quality_scores(project.id, level, std::slice::from_ref(&blob))
                        .await,
                    Err(RepoError::Invalid(_))
                ),
                "level {level} was accepted"
            );
        }
        assert!(store.file_quality_scores.read().unwrap().is_empty());

        store
            .award_file_quality_scores(project.id, 4, std::slice::from_ref(&blob))
            .await
            .unwrap();
        assert_eq!(store.file_quality_scores.read().unwrap().len(), 1);
    }

    /// A call with no blob is a no-op before any check, as in Postgres.
    ///
    /// `postgres/src/file_quality.rs` returns `Ok(())` on an empty `blob_shas` before it
    /// touches the table, so the same call must not become an error here because of a level or
    /// a project this adapter would refuse if it had a row to write.
    #[tokio::test]
    async fn an_award_with_no_blobs_is_a_no_op() {
        let store = InMemoryStore::new();
        for project_id in [Uuid::now_v7(), uuid_for_a_stored_project(&store).await] {
            for level in [0u8, 1, 5] {
                store
                    .award_file_quality_scores(project_id, level, &[])
                    .await
                    .expect("an award with no blob failed although Postgres answers Ok(())");
            }
        }
        assert!(store.file_quality_scores.read().unwrap().is_empty());
    }

    async fn uuid_for_a_stored_project(store: &InMemoryStore) -> Uuid {
        let project = project();
        let id = project.id;
        ProjectRepository::insert(store, &project).await.unwrap();
        id
    }

    /// `project_id` is a foreign key in Postgres, so a score cannot outlive its project.
    ///
    /// The in-memory write refused nothing: an award that named a project a delete had already
    /// removed stored the row and returned `Ok(())`, and the row outlived the project it
    /// belonged to with no read path left to reach it.
    #[tokio::test]
    async fn an_award_for_a_project_that_is_not_there_is_refused() {
        let store = InMemoryStore::new();
        let blob = "b".repeat(40);
        let missing = Uuid::now_v7();
        for level in [1u8, 4] {
            assert!(
                matches!(
                    store
                        .award_file_quality_scores(missing, level, std::slice::from_ref(&blob))
                        .await,
                    Err(RepoError::NotFound)
                ),
                "level {level} for a missing project was accepted"
            );
        }
        assert!(store.file_quality_scores.read().unwrap().is_empty());

        let project = project();
        ProjectRepository::insert(&store, &project).await.unwrap();
        store
            .award_file_quality_scores(project.id, 1, std::slice::from_ref(&blob))
            .await
            .unwrap();
        assert_eq!(store.file_quality_scores.read().unwrap().len(), 1);
    }
}
