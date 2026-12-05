//! Code review comments: read, discuss, resolve and close.
//!
//! The `code` tool and the HTTP API both go through this service. Comments are
//! independent of merge requests and of tasks: a comment is attached to a
//! branch, a path and a line. Which task is handling a comment is recorded in
//! `code_comment_task_relations`, not on the comment itself.

use crate::error::{RepoError, ServiceError};
use foundry_domain::{
    CodeComment, CodeCommentDAO, CodeCommentReplyDAO, CodeCommentScope, CodeCommentState,
    valid_path,
};
use std::sync::Arc;
use time::OffsetDateTime;
use uuid::Uuid;

#[async_trait::async_trait]
pub trait CodeCommentRepository: Send + Sync {
    async fn insert_comment(&self, comment: &CodeCommentDAO) -> Result<(), RepoError>;
    async fn insert_reply(&self, reply: &CodeCommentReplyDAO) -> Result<(), RepoError>;
    async fn get_comment(&self, id: Uuid) -> Result<Option<CodeCommentDAO>, RepoError>;
    /// Threads on one branch of a project with author details and replies,
    /// oldest first. Comments currently claimed by a task are left out: they
    /// are already being worked on.
    async fn list_threads(
        &self,
        project_id: Uuid,
        viewer_id: Uuid,
        branch: &str,
        path: Option<&str>,
        state: Option<CodeCommentState>,
        scope: CodeCommentScope,
    ) -> Result<Vec<CodeComment>, RepoError>;
    async fn get_thread(&self, id: Uuid) -> Result<Option<CodeComment>, RepoError>;
    /// Persist a state change and its audit columns.
    async fn save_state(
        &self,
        id: Uuid,
        state: CodeCommentState,
        actor_id: Uuid,
        at: OffsetDateTime,
    ) -> Result<(), RepoError>;
}

#[async_trait::async_trait]
#[allow(clippy::too_many_arguments)]
pub trait CodeCommentUseCases: Send + Sync {
    async fn list(
        &self,
        project_id: Uuid,
        viewer_id: Uuid,
        branch: &str,
        path: Option<String>,
        state: Option<CodeCommentState>,
        scope: CodeCommentScope,
    ) -> Result<Vec<CodeComment>, ServiceError>;
    async fn get(&self, comment_id: Uuid) -> Result<CodeComment, ServiceError>;
    async fn create(
        &self,
        author_id: Uuid,
        author_kind: &str,
        project_id: Uuid,
        branch: String,
        path: String,
        line: u32,
        body: String,
    ) -> Result<CodeComment, ServiceError>;
    async fn reply(
        &self,
        author_id: Uuid,
        author_kind: &str,
        comment_id: Uuid,
        body: String,
    ) -> Result<CodeComment, ServiceError>;
    async fn resolve(&self, actor_id: Uuid, comment_id: Uuid) -> Result<CodeComment, ServiceError>;
    async fn close(&self, actor_id: Uuid, comment_id: Uuid) -> Result<CodeComment, ServiceError>;
    /// Reopen a resolved comment when the fix is insufficient.
    async fn reopen(&self, actor_id: Uuid, comment_id: Uuid) -> Result<CodeComment, ServiceError>;
}

pub struct CodeCommentService<R> {
    comments: Arc<R>,
}

impl<R> CodeCommentService<R>
where
    R: CodeCommentRepository,
{
    pub fn new(comments: Arc<R>) -> Self {
        Self { comments }
    }

    async fn thread(&self, id: Uuid) -> Result<CodeComment, ServiceError> {
        self.comments
            .get_thread(id)
            .await?
            .ok_or_else(|| ServiceError::not_found("code comment", id))
    }
}

#[async_trait::async_trait]
impl<R> CodeCommentUseCases for CodeCommentService<R>
where
    R: CodeCommentRepository,
{
    #[allow(clippy::too_many_arguments)]
    async fn list(
        &self,
        project_id: Uuid,
        viewer_id: Uuid,
        branch: &str,
        path: Option<String>,
        state: Option<CodeCommentState>,
        scope: CodeCommentScope,
    ) -> Result<Vec<CodeComment>, ServiceError> {
        let branch = branch.trim();
        if branch.is_empty() {
            return Err(ServiceError::Validation(
                "comment branch is required".to_string(),
            ));
        }
        let path = path
            .as_deref()
            .map(str::trim)
            .filter(|path| !path.is_empty());
        if let Some(path) = path
            && !valid_path(path)
        {
            return Err(ServiceError::Validation(format!(
                "invalid comment path: {path}"
            )));
        }
        Ok(self
            .comments
            .list_threads(project_id, viewer_id, branch, path, state, scope)
            .await?)
    }

    async fn get(&self, comment_id: Uuid) -> Result<CodeComment, ServiceError> {
        self.thread(comment_id).await
    }

    async fn create(
        &self,
        author_id: Uuid,
        author_kind: &str,
        project_id: Uuid,
        branch: String,
        path: String,
        line: u32,
        body: String,
    ) -> Result<CodeComment, ServiceError> {
        let branch = branch.trim().to_string();
        if branch.is_empty() {
            return Err(ServiceError::Validation(
                "comment branch is required".to_string(),
            ));
        }
        let path = path.trim().to_string();
        let body = body.trim().to_string();
        if !valid_path(&path) {
            return Err(ServiceError::Validation(format!(
                "invalid comment path: {path}"
            )));
        }
        if line == 0 {
            return Err(ServiceError::Validation(
                "comment line must be at least 1".to_string(),
            ));
        }
        if body.is_empty() {
            return Err(ServiceError::Validation(
                "comment body is required".to_string(),
            ));
        }
        let now = OffsetDateTime::now_utc();
        let comment = CodeCommentDAO {
            id: Uuid::now_v7(),
            project_id,
            branch,
            path,
            line,
            body,
            author_id,
            author_kind: author_kind.to_string(),
            state: CodeCommentState::Open,
            created_at: now,
            updated_at: now,
            resolved_by: None,
            resolved_at: None,
            closed_by: None,
            closed_at: None,
        };
        self.comments.insert_comment(&comment).await?;
        self.thread(comment.id).await
    }

    async fn reply(
        &self,
        author_id: Uuid,
        author_kind: &str,
        comment_id: Uuid,
        body: String,
    ) -> Result<CodeComment, ServiceError> {
        let body = body.trim().to_string();
        if body.is_empty() {
            return Err(ServiceError::Validation(
                "reply body is required".to_string(),
            ));
        }
        let comment = self
            .comments
            .get_comment(comment_id)
            .await?
            .ok_or_else(|| ServiceError::not_found("code comment", comment_id))?;
        if comment.state == CodeCommentState::Closed {
            return Err(ServiceError::Validation(
                "cannot reply to a closed comment".to_string(),
            ));
        }
        let now = OffsetDateTime::now_utc();
        self.comments
            .insert_reply(&CodeCommentReplyDAO {
                id: Uuid::now_v7(),
                comment_id,
                author_id,
                author_kind: author_kind.to_string(),
                body,
                created_at: now,
            })
            .await?;
        self.thread(comment_id).await
    }

    async fn resolve(&self, actor_id: Uuid, comment_id: Uuid) -> Result<CodeComment, ServiceError> {
        let comment = self
            .comments
            .get_comment(comment_id)
            .await?
            .ok_or_else(|| ServiceError::not_found("code comment", comment_id))?;
        if comment.state == CodeCommentState::Closed {
            return Err(ServiceError::Validation(
                "comment is already closed".to_string(),
            ));
        }
        self.comments
            .save_state(
                comment_id,
                CodeCommentState::Resolved,
                actor_id,
                OffsetDateTime::now_utc(),
            )
            .await?;
        self.thread(comment_id).await
    }

    async fn close(&self, actor_id: Uuid, comment_id: Uuid) -> Result<CodeComment, ServiceError> {
        let comment = self
            .comments
            .get_comment(comment_id)
            .await?
            .ok_or_else(|| ServiceError::not_found("code comment", comment_id))?;
        if comment.state != CodeCommentState::Resolved {
            return Err(ServiceError::Validation(
                "the comment must be resolved before it can be closed".to_string(),
            ));
        }
        self.comments
            .save_state(
                comment_id,
                CodeCommentState::Closed,
                actor_id,
                OffsetDateTime::now_utc(),
            )
            .await?;
        self.thread(comment_id).await
    }

    async fn reopen(&self, actor_id: Uuid, comment_id: Uuid) -> Result<CodeComment, ServiceError> {
        let comment = self
            .comments
            .get_comment(comment_id)
            .await?
            .ok_or_else(|| ServiceError::not_found("code comment", comment_id))?;
        if comment.state != CodeCommentState::Resolved {
            return Err(ServiceError::Validation(
                "only a resolved comment can be reopened".to_string(),
            ));
        }
        self.comments
            .save_state(
                comment_id,
                CodeCommentState::Open,
                actor_id,
                OffsetDateTime::now_utc(),
            )
            .await?;
        self.thread(comment_id).await
    }
}
