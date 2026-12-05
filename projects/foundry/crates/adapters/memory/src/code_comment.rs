//! In-memory code review comments.

use crate::InMemoryStore;
use async_trait::async_trait;
use foundry_app::CodeCommentRepository;
use foundry_app::RepoError;
use foundry_domain::{
    CodeComment, CodeCommentAuthor, CodeCommentDAO, CodeCommentReply, CodeCommentReplyDAO,
    CodeCommentScope, CodeCommentState,
};
use time::OffsetDateTime;
use uuid::Uuid;

#[async_trait]
impl CodeCommentRepository for InMemoryStore {
    async fn insert_comment(&self, comment: &CodeCommentDAO) -> Result<(), RepoError> {
        self.code_comments
            .write()
            .expect("lock poisoned")
            .insert(comment.id, comment.clone());
        Ok(())
    }

    async fn insert_reply(&self, reply: &CodeCommentReplyDAO) -> Result<(), RepoError> {
        self.code_comment_replies
            .write()
            .expect("lock poisoned")
            .insert(reply.id, reply.clone());
        Ok(())
    }

    async fn get_comment(&self, id: Uuid) -> Result<Option<CodeCommentDAO>, RepoError> {
        Ok(self
            .code_comments
            .read()
            .expect("lock poisoned")
            .get(&id)
            .cloned())
    }

    async fn list_threads(
        &self,
        project_id: Uuid,
        viewer_id: Uuid,
        branch: &str,
        path: Option<&str>,
        state: Option<CodeCommentState>,
        scope: CodeCommentScope,
    ) -> Result<Vec<CodeComment>, RepoError> {
        let replies: Vec<CodeCommentReplyDAO> = self
            .code_comment_replies
            .read()
            .expect("lock poisoned")
            .values()
            .cloned()
            .collect();
        let bound: Vec<Uuid> = self
            .code_comment_task_relations
            .read()
            .expect("lock poisoned")
            .iter()
            .filter(|relation| relation.released_at.is_none())
            .map(|relation| relation.comment_id)
            .collect();
        let mut comments: Vec<CodeCommentDAO> = self
            .code_comments
            .read()
            .expect("lock poisoned")
            .values()
            .filter(|comment| comment.project_id == project_id && comment.branch == branch)
            .filter(|comment| !bound.contains(&comment.id))
            .filter(|comment| path.is_none_or(|path| comment.path == path))
            .filter(|comment| state.is_none_or(|state| comment.state == state))
            .filter(|comment| match scope {
                CodeCommentScope::All => true,
                CodeCommentScope::Mine => comment.author_id == viewer_id,
                CodeCommentScope::Related => {
                    comment.author_id == viewer_id
                        || comment.resolved_by == Some(viewer_id)
                        || comment.closed_by == Some(viewer_id)
                        || replies.iter().any(|reply| {
                            reply.comment_id == comment.id && reply.author_id == viewer_id
                        })
                }
            })
            .cloned()
            .collect();
        comments.sort_by_key(|comment| comment.created_at);
        comments
            .into_iter()
            .map(|comment| self.thread_view(comment))
            .collect()
    }

    async fn get_thread(&self, id: Uuid) -> Result<Option<CodeComment>, RepoError> {
        let Some(comment) = self
            .code_comments
            .read()
            .expect("lock poisoned")
            .get(&id)
            .cloned()
        else {
            return Ok(None);
        };
        self.thread_view(comment).map(Some)
    }

    async fn save_state(
        &self,
        id: Uuid,
        state: CodeCommentState,
        actor_id: Uuid,
        at: OffsetDateTime,
    ) -> Result<(), RepoError> {
        let mut comments = self.code_comments.write().expect("lock poisoned");
        let comment = comments.get_mut(&id).ok_or(RepoError::NotFound)?;
        comment.state = state;
        comment.updated_at = at;
        match state {
            CodeCommentState::Resolved => {
                comment.resolved_by = Some(actor_id);
                comment.resolved_at = Some(at);
            }
            CodeCommentState::Closed => {
                comment.closed_by = Some(actor_id);
                comment.closed_at = Some(at);
            }
            CodeCommentState::Open => {
                comment.resolved_by = None;
                comment.resolved_at = None;
            }
        }
        Ok(())
    }
}

impl InMemoryStore {
    fn thread_view(&self, comment: CodeCommentDAO) -> Result<CodeComment, RepoError> {
        let author = self.comment_author(comment.author_id)?;
        let mut replies: Vec<CodeCommentReply> = self
            .code_comment_replies
            .read()
            .expect("lock poisoned")
            .values()
            .filter(|reply| reply.comment_id == comment.id)
            .map(|reply| {
                Ok(CodeCommentReply {
                    id: reply.id,
                    comment_id: reply.comment_id,
                    author: self.comment_author(reply.author_id)?,
                    body: reply.body.clone(),
                    created_at: reply.created_at,
                })
            })
            .collect::<Result<_, RepoError>>()?;
        replies.sort_by_key(|reply| reply.created_at);
        Ok(CodeComment {
            id: comment.id,
            project_id: comment.project_id,
            branch: comment.branch,
            path: comment.path,
            line: comment.line,
            body: comment.body,
            author,
            state: comment.state,
            created_at: comment.created_at,
            updated_at: comment.updated_at,
            replies,
        })
    }

    fn comment_author(&self, id: Uuid) -> Result<CodeCommentAuthor, RepoError> {
        let account = self.account_by_id(id).ok_or_else(|| {
            RepoError::Backend(format!("comment author account {id} does not exist"))
        })?;
        Ok(CodeCommentAuthor {
            id: account.id,
            handle: account.handle,
            display_name: account.display_name,
            kind: account.kind.as_str().to_string(),
        })
    }
}
