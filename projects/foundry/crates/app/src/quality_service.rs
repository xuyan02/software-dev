use crate::error::ServiceError;
use crate::ports::QualityRepository;
use foundry_domain::{ProjectQuality, ProjectQualityHistory, QualityStage};
use std::sync::Arc;
use uuid::Uuid;

#[async_trait::async_trait]
pub trait QualityUseCases: Send + Sync {
    async fn get(&self, project_id: Uuid) -> Result<ProjectQuality, ServiceError>;
    async fn history(&self, project_id: Uuid) -> Result<Vec<ProjectQualityHistory>, ServiceError>;
    async fn raise(
        &self,
        project_id: Uuid,
        stage: QualityStage,
        level: u8,
        source: &str,
        evidence: &str,
    ) -> Result<ProjectQuality, ServiceError>;
    async fn set(
        &self,
        project_id: Uuid,
        stage: QualityStage,
        level: u8,
        source: &str,
        evidence: &str,
    ) -> Result<ProjectQuality, ServiceError>;
}

pub struct QualityService<Q> {
    quality: Arc<Q>,
}

impl<Q> QualityService<Q>
where
    Q: QualityRepository,
{
    pub fn new(quality: Arc<Q>) -> Self {
        Self { quality }
    }
}

#[async_trait::async_trait]
impl<Q> QualityUseCases for QualityService<Q>
where
    Q: QualityRepository,
{
    async fn get(&self, project_id: Uuid) -> Result<ProjectQuality, ServiceError> {
        // The repository's answer is kept as it is: a level outside `0..=4` is `Invalid`
        // (422) and a missing row is `NotFound` (404), while `Internal` turned both into
        // `500 internal_error` - the same mistake looked like a server fault, and the client
        // could neither correct its input nor retry safely.
        Ok(self.quality.project_quality(project_id).await?)
    }

    async fn history(&self, project_id: Uuid) -> Result<Vec<ProjectQualityHistory>, ServiceError> {
        Ok(self.quality.project_quality_history(project_id).await?)
    }

    async fn raise(
        &self,
        project_id: Uuid,
        stage: QualityStage,
        level: u8,
        source: &str,
        evidence: &str,
    ) -> Result<ProjectQuality, ServiceError> {
        Ok(self
            .quality
            .raise_project_quality(project_id, stage, level, source, None, evidence)
            .await?)
    }

    async fn set(
        &self,
        project_id: Uuid,
        stage: QualityStage,
        level: u8,
        source: &str,
        evidence: &str,
    ) -> Result<ProjectQuality, ServiceError> {
        Ok(self
            .quality
            .set_project_quality(project_id, stage, level, source, None, evidence)
            .await?)
    }
}
