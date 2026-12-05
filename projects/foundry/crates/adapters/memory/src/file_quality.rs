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
        // `file_quality_scores.project_id references projects (id) on delete cascade`
        // (`0089_file_quality_scores.sql`): a score names a project that is there. Without this
        // check the call stored the rows anyway - Postgres answered `NotFound` from the foreign
        // key, and the memory rows outlived the project: `delete` had already run its `retain`
        // (or ran before the rows existed) and never runs twice, and the read
        // (`file_quality_scores`) does not check the project either, so the scores of a deleted
        // project stayed readable. The guard is held for the whole write, in the `projects` ->
        // `file_quality_scores` order `ProjectRepository::delete` takes the same two locks in,
        // so a delete either lands before the check (this call writes nothing) or after the
        // rows (the delete takes them with the project).
        //
        // Nothing to award returns before the project row is read, exactly as the Postgres
        // adapter returns before its insert can touch the foreign key: an empty award is `Ok`
        // even for a project that is not there. The `projects.contains_key` check below only
        // guards rows this call would actually write.
        if blob_shas.is_empty() {
            return Ok(());
        }
        let projects = self.projects.read().expect("lock poisoned");
        if !projects.contains_key(&project_id) {
            return Err(RepoError::NotFound);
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
    use foundry_app::{FileQualityScoreRepository, ProjectRepository};
    use foundry_domain::Project;
    use std::sync::Arc;
    use uuid::Uuid;

    fn project() -> Project {
        Project::new(
            "Foundry",
            None,
            "git@example.com:test/repo.git",
            Uuid::now_v7(),
        )
        .unwrap()
    }

    fn blobs(count: usize) -> Vec<String> {
        (0..count)
            // 40 lowercase hex characters, the shape `0089_file_quality_scores.sql` allows
            // for `blob_sha`, at every index (not only the single-digit ones).
            .map(|index| format!("{index:02x}").repeat(20))
            .collect()
    }

    /// `file_quality_scores.project_id references projects (id) on delete cascade`
    /// (`0089_file_quality_scores.sql`): a score names a project that is there, and Postgres
    /// answers `NotFound` from the foreign key when it is not. The memory write stored the rows
    /// regardless, so `award` for a missing project answered `Ok` - and left a score behind
    /// that `file_quality_scores` (which does not check the project) still returned.
    #[tokio::test]
    async fn awarding_a_score_for_a_project_that_is_gone_is_not_found() {
        let store = InMemoryStore::new();
        let project = project();
        ProjectRepository::insert(&store, &project).await.unwrap();
        ProjectRepository::delete(&store, project.id, project.version)
            .await
            .unwrap();

        let blobs = blobs(2);
        for project_id in [project.id, Uuid::now_v7()] {
            assert!(
                matches!(
                    FileQualityScoreRepository::award_file_quality_scores(
                        &store, project_id, 2, &blobs
                    )
                    .await,
                    Err(RepoError::NotFound)
                ),
                "a score was awarded for a project that is not there"
            );
        }
        assert!(
            store
                .file_quality_scores
                .read()
                .expect("lock poisoned")
                .is_empty(),
            "the score of a project that is not there was stored"
        );
        // An empty award writes nothing and answers before the project row is read, exactly as
        // the Postgres adapter answers before its insert can touch the foreign key, so this one
        // stays `Ok` for a project that is not there on both backends.
        for project_id in [project.id, Uuid::now_v7()] {
            assert!(
                FileQualityScoreRepository::award_file_quality_scores(&store, project_id, 2, &[])
                    .await
                    .is_ok(),
                "an empty award of a project that is not there stopped being the no-op Postgres \
                 answers"
            );
        }
    }

    /// The project guard is held for the whole write, in the `projects` -> `file_quality_scores`
    /// order `ProjectRepository::delete` takes the same two locks in, so a delete cannot run its
    /// `retain` between the check and the rows: it either lands before the check (the award
    /// answers `NotFound` and writes nothing) or after the rows (the delete takes them with the
    /// project). Without the guard the delete ran to completion while the award waited, and the
    /// award then stored a score for the project that was gone - `delete` never runs twice and
    /// `file_quality_scores` does not check the project, so the row stayed readable.
    ///
    /// The score rows are held here so the award stops just before writing them; `projects`
    /// answering "busy" from this thread is the state "the award checked the project and is
    /// waiting for the rows" - the window the delete must not enter.
    // The score-row lock is held across the awaits below on purpose: it is what stops the award
    // just before the rows it writes, and the test has to look at `projects` while it waits.
    #[allow(clippy::await_holding_lock)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn awarding_a_score_never_outlives_the_project() {
        let store = Arc::new(InMemoryStore::new());
        let project = project();
        ProjectRepository::insert(&*store, &project).await.unwrap();
        let awarded_blobs = blobs(4);

        let scores = store.file_quality_scores.write().expect("lock poisoned");
        let writer = {
            let store = Arc::clone(&store);
            let blobs = awarded_blobs.clone();
            let project_id = project.id;
            tokio::spawn(async move {
                FileQualityScoreRepository::award_file_quality_scores(
                    &*store, project_id, 2, &blobs,
                )
                .await
            })
        };

        let mut holds_project = false;
        for _ in 0..1_000 {
            if store.projects.try_write().is_err() {
                holds_project = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
        assert!(
            holds_project,
            "the award let go of the project row before it wrote the score"
        );

        let deleter = {
            let store = Arc::clone(&store);
            let project_id = project.id;
            let version = project.version;
            tokio::spawn(
                async move { ProjectRepository::delete(&*store, project_id, version).await },
            )
        };
        drop(scores);

        let awarded = writer.await.expect("the award task panicked");
        assert!(
            matches!(awarded, Ok(())),
            "the award answered {awarded:?} for a project that was there"
        );
        deleter.await.expect("the delete task panicked").unwrap();
        assert!(
            store
                .file_quality_scores
                .read()
                .expect("lock poisoned")
                .is_empty(),
            "a score outlived the project it names"
        );
    }
}
