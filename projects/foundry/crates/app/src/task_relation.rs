//! Which task is currently handling an Issue or a code comment.
//!
//! The relation row is the only ownership: an Issue or comment can be picked
//! up by another task once the previous relation is released. Binding is
//! rejected when another active relation already holds the object, which is
//! also enforced by a partial unique index in Postgres.

use crate::error::{RepoError, ServiceError};
use async_trait::async_trait;
use foundry_domain::{CodeCommentTaskRelation, IssueTaskRelation};
use serde::Serialize;
use std::sync::Arc;
use time::OffsetDateTime;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BindOutcome {
    Bound,
    AlreadyBound,
    NotFound,
}

#[derive(Debug, Clone, Serialize)]
pub struct BindResult {
    pub id: Uuid,
    pub outcome: BindOutcome,
}

#[async_trait]
pub trait TaskRelationRepository: Send + Sync {
    /// Bind an Issue to a task. Returns `Duplicate` when another task holds it
    /// and `NotFound` when the Issue and task are not in the same project.
    async fn bind_issue(
        &self,
        issue_id: Uuid,
        task_id: Uuid,
        at: OffsetDateTime,
    ) -> Result<(), RepoError>;
    async fn unbind_issue(
        &self,
        issue_id: Uuid,
        task_id: Uuid,
        at: OffsetDateTime,
    ) -> Result<(), RepoError>;
    async fn bind_comment(
        &self,
        comment_id: Uuid,
        task_id: Uuid,
        at: OffsetDateTime,
    ) -> Result<(), RepoError>;
    async fn unbind_comment(
        &self,
        comment_id: Uuid,
        task_id: Uuid,
        at: OffsetDateTime,
    ) -> Result<(), RepoError>;
    /// Release every active relation of a task (task completed/failed/deleted).
    async fn release_task(&self, task_id: Uuid, at: OffsetDateTime) -> Result<(), RepoError>;
    /// All issue relations of a task, newest first, active and historical.
    async fn task_issue_relations(
        &self,
        task_id: Uuid,
    ) -> Result<Vec<IssueTaskRelation>, RepoError>;
    async fn task_comment_relations(
        &self,
        task_id: Uuid,
    ) -> Result<Vec<CodeCommentTaskRelation>, RepoError>;
    /// Tasks that handled an Issue, newest first.
    async fn issue_task_relations(
        &self,
        issue_id: Uuid,
    ) -> Result<Vec<IssueTaskRelation>, RepoError>;
    async fn comment_task_relations(
        &self,
        comment_id: Uuid,
    ) -> Result<Vec<CodeCommentTaskRelation>, RepoError>;
    /// Issues of a project currently claimed by a task.
    async fn active_issue_ids(&self, project_id: Uuid) -> Result<Vec<Uuid>, RepoError>;
}

#[async_trait]
pub trait TaskRelationUseCases: Send + Sync {
    async fn bind_issues(
        &self,
        task_id: Uuid,
        issue_ids: &[Uuid],
    ) -> Result<Vec<BindResult>, ServiceError>;
    async fn unbind_issues(&self, task_id: Uuid, issue_ids: &[Uuid]) -> Result<(), ServiceError>;
    async fn bind_comments(
        &self,
        task_id: Uuid,
        comment_ids: &[Uuid],
    ) -> Result<Vec<BindResult>, ServiceError>;
    async fn unbind_comments(
        &self,
        task_id: Uuid,
        comment_ids: &[Uuid],
    ) -> Result<(), ServiceError>;
    async fn release_task(&self, task_id: Uuid) -> Result<(), ServiceError>;
    async fn task_issues(&self, task_id: Uuid) -> Result<Vec<IssueTaskRelation>, ServiceError>;
    async fn task_comments(
        &self,
        task_id: Uuid,
    ) -> Result<Vec<CodeCommentTaskRelation>, ServiceError>;
    async fn issue_tasks(&self, issue_id: Uuid) -> Result<Vec<IssueTaskRelation>, ServiceError>;
    async fn comment_tasks(
        &self,
        comment_id: Uuid,
    ) -> Result<Vec<CodeCommentTaskRelation>, ServiceError>;
    async fn active_issue_ids(&self, project_id: Uuid) -> Result<Vec<Uuid>, ServiceError>;
}

pub struct TaskRelationService<R> {
    relations: Arc<R>,
}

impl<R> TaskRelationService<R>
where
    R: TaskRelationRepository,
{
    pub fn new(relations: Arc<R>) -> Self {
        Self { relations }
    }

    pub async fn bind_issues(
        &self,
        task_id: Uuid,
        issue_ids: &[Uuid],
    ) -> Result<Vec<BindResult>, ServiceError> {
        let now = OffsetDateTime::now_utc();
        let mut results = Vec::with_capacity(issue_ids.len());
        for id in issue_ids {
            let outcome = match self.relations.bind_issue(*id, task_id, now).await {
                Ok(()) => BindOutcome::Bound,
                Err(RepoError::Duplicate(_)) => BindOutcome::AlreadyBound,
                Err(RepoError::NotFound) => BindOutcome::NotFound,
                Err(error) => return Err(ServiceError::from(error)),
            };
            results.push(BindResult { id: *id, outcome });
        }
        Ok(results)
    }

    pub async fn unbind_issues(
        &self,
        task_id: Uuid,
        issue_ids: &[Uuid],
    ) -> Result<(), ServiceError> {
        let now = OffsetDateTime::now_utc();
        for id in issue_ids {
            self.relations.unbind_issue(*id, task_id, now).await?;
        }
        Ok(())
    }

    pub async fn bind_comments(
        &self,
        task_id: Uuid,
        comment_ids: &[Uuid],
    ) -> Result<Vec<BindResult>, ServiceError> {
        let now = OffsetDateTime::now_utc();
        let mut results = Vec::with_capacity(comment_ids.len());
        for id in comment_ids {
            let outcome = match self.relations.bind_comment(*id, task_id, now).await {
                Ok(()) => BindOutcome::Bound,
                Err(RepoError::Duplicate(_)) => BindOutcome::AlreadyBound,
                Err(RepoError::NotFound) => BindOutcome::NotFound,
                Err(error) => return Err(ServiceError::from(error)),
            };
            results.push(BindResult { id: *id, outcome });
        }
        Ok(results)
    }

    pub async fn unbind_comments(
        &self,
        task_id: Uuid,
        comment_ids: &[Uuid],
    ) -> Result<(), ServiceError> {
        let now = OffsetDateTime::now_utc();
        for id in comment_ids {
            self.relations.unbind_comment(*id, task_id, now).await?;
        }
        Ok(())
    }

    /// Release everything a task still holds; used when the task reaches a
    /// terminal state or is deleted.
    pub async fn release_task(&self, task_id: Uuid) -> Result<(), ServiceError> {
        self.relations
            .release_task(task_id, OffsetDateTime::now_utc())
            .await?;
        Ok(())
    }

    pub async fn task_issues(&self, task_id: Uuid) -> Result<Vec<IssueTaskRelation>, ServiceError> {
        Ok(self.relations.task_issue_relations(task_id).await?)
    }

    pub async fn task_comments(
        &self,
        task_id: Uuid,
    ) -> Result<Vec<CodeCommentTaskRelation>, ServiceError> {
        Ok(self.relations.task_comment_relations(task_id).await?)
    }
}

#[async_trait]
impl<R> TaskRelationUseCases for TaskRelationService<R>
where
    R: TaskRelationRepository,
{
    async fn bind_issues(
        &self,
        task_id: Uuid,
        issue_ids: &[Uuid],
    ) -> Result<Vec<BindResult>, ServiceError> {
        TaskRelationService::bind_issues(self, task_id, issue_ids).await
    }

    async fn unbind_issues(&self, task_id: Uuid, issue_ids: &[Uuid]) -> Result<(), ServiceError> {
        TaskRelationService::unbind_issues(self, task_id, issue_ids).await
    }

    async fn bind_comments(
        &self,
        task_id: Uuid,
        comment_ids: &[Uuid],
    ) -> Result<Vec<BindResult>, ServiceError> {
        TaskRelationService::bind_comments(self, task_id, comment_ids).await
    }

    async fn unbind_comments(
        &self,
        task_id: Uuid,
        comment_ids: &[Uuid],
    ) -> Result<(), ServiceError> {
        TaskRelationService::unbind_comments(self, task_id, comment_ids).await
    }

    async fn release_task(&self, task_id: Uuid) -> Result<(), ServiceError> {
        TaskRelationService::release_task(self, task_id).await
    }

    async fn task_issues(&self, task_id: Uuid) -> Result<Vec<IssueTaskRelation>, ServiceError> {
        TaskRelationService::task_issues(self, task_id).await
    }

    async fn task_comments(
        &self,
        task_id: Uuid,
    ) -> Result<Vec<CodeCommentTaskRelation>, ServiceError> {
        TaskRelationService::task_comments(self, task_id).await
    }

    async fn issue_tasks(&self, issue_id: Uuid) -> Result<Vec<IssueTaskRelation>, ServiceError> {
        Ok(self.relations.issue_task_relations(issue_id).await?)
    }

    async fn comment_tasks(
        &self,
        comment_id: Uuid,
    ) -> Result<Vec<CodeCommentTaskRelation>, ServiceError> {
        Ok(self.relations.comment_task_relations(comment_id).await?)
    }

    async fn active_issue_ids(&self, project_id: Uuid) -> Result<Vec<Uuid>, ServiceError> {
        Ok(self.relations.active_issue_ids(project_id).await?)
    }
}
