//! Code review comments: read, discuss, resolve and close.
//!
//! The `code` tool and the HTTP API both go through this service. Comments are
//! independent of merge requests: reviewers never clone the repository, they
//! read it through the control plane and attach comments to a path/line.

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
    /// Threads for a task with author details and replies, oldest first.
    async fn list_threads(
        &self,
        task_id: Uuid,
        viewer_id: Uuid,
        path: Option<&str>,
        branch: Option<&str>,
        state: Option<CodeCommentState>,
        scope: CodeCommentScope,
    ) -> Result<Vec<CodeComment>, RepoError>;
    /// Threads on one branch of a project, across all tasks.
    async fn list_project_threads(
        &self,
        project_id: Uuid,
        branch: &str,
        path: Option<&str>,
        state: Option<CodeCommentState>,
    ) -> Result<Vec<CodeComment>, RepoError>;
    async fn get_thread(&self, id: Uuid) -> Result<Option<CodeComment>, RepoError>;
    /// Move a comment to a new path/line/commit, or mark it outdated.
    async fn update_anchor(
        &self,
        id: Uuid,
        path: &str,
        line: u32,
        commit: &str,
        outdated: bool,
    ) -> Result<bool, RepoError>;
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
pub trait CodeCommentUseCases: Send + Sync {
    async fn list(
        &self,
        task_id: Uuid,
        viewer_id: Uuid,
        path: Option<String>,
        branch: Option<String>,
        state: Option<CodeCommentState>,
        scope: CodeCommentScope,
    ) -> Result<Vec<CodeComment>, ServiceError>;
    async fn list_project(
        &self,
        project_id: Uuid,
        branch: &str,
        path: Option<String>,
        state: Option<CodeCommentState>,
    ) -> Result<Vec<CodeComment>, ServiceError>;
    #[allow(clippy::too_many_arguments)]
    async fn create(
        &self,
        author_id: Uuid,
        author_kind: &str,
        project_id: Uuid,
        task_id: Uuid,
        branch: String,
        path: String,
        line: u32,
        commit: String,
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
    /// Reopen a resolved comment when the fix is insufficient. Only the author
    /// may reopen it.
    async fn reopen(&self, actor_id: Uuid, comment_id: Uuid) -> Result<CodeComment, ServiceError>;
    /// Re-anchor after a head update; `None` marks the comment outdated.
    async fn reanchor(
        &self,
        comment_id: Uuid,
        anchor: Option<(String, u32, String)>,
    ) -> Result<(), ServiceError>;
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
    async fn list(
        &self,
        task_id: Uuid,
        viewer_id: Uuid,
        path: Option<String>,
        branch: Option<String>,
        state: Option<CodeCommentState>,
        scope: CodeCommentScope,
    ) -> Result<Vec<CodeComment>, ServiceError> {
        let path = path
            .as_deref()
            .map(str::trim)
            .filter(|path| !path.is_empty());
        let branch = branch
            .as_deref()
            .map(str::trim)
            .filter(|branch| !branch.is_empty());
        if let Some(path) = path
            && !valid_path(path)
        {
            return Err(ServiceError::Validation(format!(
                "invalid comment path: {path}"
            )));
        }
        Ok(self
            .comments
            .list_threads(task_id, viewer_id, path, branch, state, scope)
            .await?)
    }

    async fn list_project(
        &self,
        project_id: Uuid,
        branch: &str,
        path: Option<String>,
        state: Option<CodeCommentState>,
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
            .list_project_threads(project_id, branch, path, state)
            .await?)
    }

    async fn create(
        &self,
        author_id: Uuid,
        author_kind: &str,
        project_id: Uuid,
        task_id: Uuid,
        branch: String,
        path: String,
        line: u32,
        commit: String,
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
        if commit.trim().is_empty() {
            return Err(ServiceError::Validation(
                "comment commit is required".to_string(),
            ));
        }
        let now = OffsetDateTime::now_utc();
        let comment = CodeCommentDAO {
            id: Uuid::now_v7(),
            project_id,
            task_id,
            branch,
            path,
            line,
            commit: commit.trim().to_string(),
            body,
            author_id,
            author_kind: author_kind.to_string(),
            state: CodeCommentState::Open,
            outdated: false,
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
        if comment.author_id != actor_id {
            return Err(ServiceError::Forbidden(
                "only the author may close this comment".to_string(),
            ));
        }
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
        if comment.author_id != actor_id {
            return Err(ServiceError::Forbidden(
                "only the author may reopen this comment".to_string(),
            ));
        }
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

    async fn reanchor(
        &self,
        comment_id: Uuid,
        anchor: Option<(String, u32, String)>,
    ) -> Result<(), ServiceError> {
        let comment = self
            .comments
            .get_comment(comment_id)
            .await?
            .ok_or_else(|| ServiceError::not_found("code comment", comment_id))?;
        match anchor {
            Some((path, line, commit)) => {
                if !valid_path(&path) || line == 0 || commit.trim().is_empty() {
                    return Err(ServiceError::Validation(format!(
                        "invalid comment anchor for {comment_id}"
                    )));
                }
                if !self
                    .comments
                    .update_anchor(comment_id, &path, line, commit.trim(), false)
                    .await?
                {
                    return Err(ServiceError::not_found("code comment", comment_id));
                }
            }
            None => {
                // Keep the last known anchor for history but stop treating it
                // as current.
                if !self
                    .comments
                    .update_anchor(
                        comment_id,
                        &comment.path,
                        comment.line,
                        &comment.commit,
                        true,
                    )
                    .await?
                {
                    return Err(ServiceError::not_found("code comment", comment_id));
                }
            }
        }
        Ok(())
    }
}
