//! `QualityRepository` for `InMemoryStore`: the grade and its history.

use crate::InMemoryStore;
use fornax_app::{QualityRepository, RepoError};
use fornax_domain::{MAX_STORED_LEVEL, ProjectQuality, ProjectQualityHistory, QualityStage};
use time::OffsetDateTime;
use uuid::Uuid;

#[async_trait::async_trait]
impl QualityRepository for InMemoryStore {
    async fn project_quality(&self, project_id: Uuid) -> Result<ProjectQuality, RepoError> {
        // The same answer the Postgres adapter gives: a project that is not there is
        // `NotFound` (404), not a default grade that pretends the project has one, and a
        // read does not create the row it reads. The project guard is bound to a local so it
        // covers the grade read too: as a temporary in the `if` it was dropped before the
        // `quality` read, and a `ProjectRepository::delete` landing in between answered a
        // deleted project with a grade of all zeroes. This is the same guard-then-read the
        // write path (`apply_quality`) already takes, in the same `projects` -> `quality`
        // order as `delete`.
        let projects = self.projects.read().expect("lock poisoned");
        if !projects.contains_key(&project_id) {
            return Err(RepoError::NotFound);
        }
        let quality = self.quality.read().expect("lock poisoned");
        Ok(quality.get(&project_id).copied().unwrap_or_default())
    }

    async fn project_quality_history(
        &self,
        project_id: Uuid,
        limit: usize,
    ) -> Result<Vec<ProjectQualityHistory>, RepoError> {
        let mut result = self
            .quality_history
            .read()
            .expect("lock poisoned")
            .iter()
            .filter(|entry| entry.project_id == project_id)
            .cloned()
            .collect::<Vec<_>>();
        result.sort_by_key(|entry| std::cmp::Reverse((entry.created_at, entry.id)));
        Ok(crate::page::window(result, None, Some(limit)))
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
        self.apply_quality(project_id, stage, level, source, task_id, evidence, true)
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
        self.apply_quality(project_id, stage, level, source, task_id, evidence, false)
    }
}

impl InMemoryStore {
    // The grade, its source and the evidence are one write; the flag says whether a
    // lower grade may replace a higher one, as in the Postgres adapter.
    #[allow(clippy::too_many_arguments)]
    fn apply_quality(
        &self,
        project_id: Uuid,
        stage: QualityStage,
        level: u8,
        source: &str,
        task_id: Option<Uuid>,
        evidence: &str,
        only_raise: bool,
    ) -> Result<ProjectQuality, RepoError> {
        // The bound is checked here, before the project guard, so an out-of-range level answers
        // `Invalid` whether or not the project exists - the order the Postgres adapter keeps
        // (`postgres/src/quality.rs` checks the level before it requires the project row). The
        // message takes the bound from `MAX_STORED_LEVEL` rather than spelling `0..=4`, so it
        // cannot go stale when the constant changes.
        if level > MAX_STORED_LEVEL {
            return Err(RepoError::Invalid(format!(
                "quality level {level} is outside 0..={MAX_STORED_LEVEL}"
            )));
        }
        //
        // The project row, the grade and the history entry are one write: the check used to be
        // a temporary read guard that was dropped at the end of the `if`, and `quality` was
        // taken after it, so a `ProjectRepository::delete` landing in between left a grade and
        // a `ProjectQualityHistory` entry behind for a project that no longer existed -
        // Postgres drops both with the project (`project_id ... on delete cascade`,
        // `migrations/0070_project_quality.sql`). The history read does not check the project,
        // so the leftover entry was still returned for the deleted id. The guard is kept for the
        // whole check-and-write now, in the `projects` -> `quality` -> `quality_history` order
        // `delete` takes the same locks in.
        let projects = self.projects.read().expect("lock poisoned");
        if !projects.contains_key(&project_id) {
            return Err(RepoError::NotFound);
        }
        let mut quality = self.quality.write().expect("lock poisoned");
        let value = quality.entry(project_id).or_default();
        let old = value.level(stage);
        let new = if only_raise { old.max(level) } else { level };
        if new != old {
            value.set_level(stage, new).map_err(RepoError::Invalid)?;
            self.quality_history
                .write()
                .expect("lock poisoned")
                .push(ProjectQualityHistory {
                    id: Uuid::now_v7(),
                    project_id,
                    stage,
                    old_level: old,
                    new_level: new,
                    source: source.to_owned(),
                    task_id,
                    evidence: evidence.to_owned(),
                    created_at: OffsetDateTime::now_utc(),
                });
        }
        Ok(*value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::InMemoryStore;
    use fornax_app::ProjectRepository;
    use fornax_domain::{Account, AccountKind, AccountRole, Project};

    fn project() -> Project {
        let owner = Account::new(
            "alice",
            "Alice",
            AccountKind::Human,
            AccountRole::Admin,
            None,
            Some("hash".to_string()),
        )
        .unwrap();
        Project::new("Fornax", None, "git@example.com:test/repo.git", owner.id).unwrap()
    }

    #[tokio::test]
    async fn a_quality_level_is_not_written_for_a_project_that_is_gone() {
        let store = InMemoryStore::new();
        let project = project();
        ProjectRepository::insert(&store, &project).await.unwrap();
        QualityRepository::set_project_quality(
            &store,
            project.id,
            QualityStage::Code,
            2,
            "test",
            None,
            "first",
        )
        .await
        .unwrap();

        ProjectRepository::delete(&store, project.id, project.version)
            .await
            .unwrap();

        for written in [
            QualityRepository::raise_project_quality(
                &store,
                project.id,
                QualityStage::Code,
                4,
                "test",
                None,
                "late",
            )
            .await,
            QualityRepository::set_project_quality(
                &store,
                project.id,
                QualityStage::Product,
                3,
                "test",
                None,
                "late",
            )
            .await,
        ] {
            assert!(matches!(written, Err(RepoError::NotFound)));
        }
        assert!(
            QualityRepository::project_quality_history(&store, project.id, 10)
                .await
                .unwrap()
                .is_empty(),
            "the grade of a deleted project was stored"
        );
    }

    #[tokio::test]
    async fn quality_history_answers_the_newest_page() {
        let store = InMemoryStore::new();
        let project = project();
        ProjectRepository::insert(&store, &project).await.unwrap();
        for level in 1..=3 {
            QualityRepository::raise_project_quality(
                &store,
                project.id,
                QualityStage::Code,
                level,
                "test",
                None,
                "",
            )
            .await
            .unwrap();
        }

        // Newest first, and only the page that was asked for: the table only grows, so the
        // bound has to come from the query.
        let page = QualityRepository::project_quality_history(&store, project.id, 2)
            .await
            .unwrap();
        assert_eq!(page.len(), 2);
        assert_eq!(page[0].new_level, 3);
        assert_eq!(page[1].new_level, 2);
    }
}
