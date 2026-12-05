//! Postgres storage for code review comments.

use crate::{PostgresStore, backend, map_write_error};
use async_trait::async_trait;
use foundry_app::{CodeCommentRepository, RepoError};
use foundry_domain::{
    CodeComment, CodeCommentAuthor, CodeCommentDAO, CodeCommentReply, CodeCommentReplyDAO,
    CodeCommentScope, CodeCommentState,
};
use sqlx::Row;
use time::OffsetDateTime;
use uuid::Uuid;

const COMMENT_COLUMNS: &str = "c.id, c.project_id, c.task_id, c.branch, c.path, c.line, c.commit, \
     c.body, c.author_id, c.author_kind, c.state, c.outdated, c.created_at, c.updated_at, \
     c.resolved_by, c.resolved_at, c.closed_by, c.closed_at, \
     a.handle, a.display_name, a.kind";

#[async_trait]
impl CodeCommentRepository for PostgresStore {
    async fn insert_comment(&self, comment: &CodeCommentDAO) -> Result<(), RepoError> {
        sqlx::query(
            "insert into code_comments \
             (id, project_id, task_id, path, line, commit, body, author_id, author_kind, \
              state, created_at, updated_at, resolved_by, resolved_at, closed_by, closed_at, outdated, branch) \
             values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18)",
        )
        .bind(comment.id)
        .bind(comment.project_id)
        .bind(comment.task_id)
        .bind(&comment.path)
        .bind(comment.line as i32)
        .bind(&comment.commit)
        .bind(&comment.body)
        .bind(comment.author_id)
        .bind(&comment.author_kind)
        .bind(comment.state.as_str())
        .bind(comment.created_at)
        .bind(comment.updated_at)
        .bind(comment.resolved_by)
        .bind(comment.resolved_at)
        .bind(comment.closed_by)
        .bind(comment.closed_at)
        .bind(comment.outdated)
        .bind(&comment.branch)
        .execute(self.pool())
        .await
        .map_err(map_write_error)?;
        Ok(())
    }

    async fn insert_reply(&self, reply: &CodeCommentReplyDAO) -> Result<(), RepoError> {
        sqlx::query(
            "insert into code_comment_replies \
             (id, comment_id, author_id, author_kind, body, created_at) \
             values ($1, $2, $3, $4, $5, $6)",
        )
        .bind(reply.id)
        .bind(reply.comment_id)
        .bind(reply.author_id)
        .bind(&reply.author_kind)
        .bind(&reply.body)
        .bind(reply.created_at)
        .execute(self.pool())
        .await
        .map_err(map_write_error)?;
        Ok(())
    }

    async fn get_comment(&self, id: Uuid) -> Result<Option<CodeCommentDAO>, RepoError> {
        let row = sqlx::query(
            "select id, project_id, task_id, branch, path, line, commit, body, author_id, author_kind, \
             state, outdated, created_at, updated_at, resolved_by, resolved_at, closed_by, closed_at \
             from code_comments where id = $1",
        )
        .bind(id)
        .fetch_optional(self.pool())
        .await
        .map_err(backend)?;
        row.map(comment_dao).transpose()
    }

    async fn list_threads(
        &self,
        task_id: Uuid,
        viewer_id: Uuid,
        path: Option<&str>,
        branch: Option<&str>,
        state: Option<CodeCommentState>,
        scope: CodeCommentScope,
    ) -> Result<Vec<CodeComment>, RepoError> {
        let rows = sqlx::query(&format!(
            "select {COMMENT_COLUMNS} from code_comments c \
             join accounts a on a.id = c.author_id \
             where c.task_id = $1 \
               and ($2::text is null or c.path = $2) \
               and ($3::text is null or c.branch = $3) \
               and ($4::text is null or c.state = $4) \
               and ( \
                 $5::text = 'all' \
                 or ($5::text = 'mine' and c.author_id = $6) \
                 or ($5::text = 'related' and ( \
                   c.author_id = $6 or c.resolved_by = $6 or c.closed_by = $6 \
                   or exists (select 1 from code_comment_replies r \
                              where r.comment_id = c.id and r.author_id = $6) \
                 )) \
               ) \
             order by c.created_at"
        ))
        .bind(task_id)
        .bind(path)
        .bind(branch)
        .bind(state.map(|state| state.as_str()))
        .bind(scope.as_str())
        .bind(viewer_id)
        .fetch_all(self.pool())
        .await
        .map_err(backend)?;
        let mut threads = Vec::with_capacity(rows.len());
        for row in rows {
            threads.push(self.thread_from_row(row).await?);
        }
        Ok(threads)
    }

    async fn list_project_threads(
        &self,
        project_id: Uuid,
        branch: &str,
        path: Option<&str>,
        state: Option<CodeCommentState>,
    ) -> Result<Vec<CodeComment>, RepoError> {
        let rows = sqlx::query(&format!(
            "select {COMMENT_COLUMNS} from code_comments c \
             join accounts a on a.id = c.author_id \
             where c.project_id = $1 and c.branch = $2 \
               and ($3::text is null or c.path = $3) \
               and ($4::text is null or c.state = $4) \
             order by c.created_at"
        ))
        .bind(project_id)
        .bind(branch)
        .bind(path)
        .bind(state.map(|state| state.as_str()))
        .fetch_all(self.pool())
        .await
        .map_err(backend)?;
        let mut threads = Vec::with_capacity(rows.len());
        for row in rows {
            threads.push(self.thread_from_row(row).await?);
        }
        Ok(threads)
    }

    async fn get_thread(&self, id: Uuid) -> Result<Option<CodeComment>, RepoError> {
        let row = sqlx::query(&format!(
            "select {COMMENT_COLUMNS} from code_comments c \
             join accounts a on a.id = c.author_id \
             where c.id = $1"
        ))
        .bind(id)
        .fetch_optional(self.pool())
        .await
        .map_err(backend)?;
        match row {
            Some(row) => Ok(Some(self.thread_from_row(row).await?)),
            None => Ok(None),
        }
    }

    async fn update_anchor(
        &self,
        id: Uuid,
        path: &str,
        line: u32,
        commit: &str,
        outdated: bool,
    ) -> Result<bool, RepoError> {
        let result = sqlx::query(
            "update code_comments set path = $2, line = $3, commit = $4, outdated = $5, \
             updated_at = now() where id = $1",
        )
        .bind(id)
        .bind(path)
        .bind(line as i32)
        .bind(commit)
        .bind(outdated)
        .execute(self.pool())
        .await
        .map_err(map_write_error)?;
        Ok(result.rows_affected() > 0)
    }

    async fn save_state(
        &self,
        id: Uuid,
        state: CodeCommentState,
        actor_id: Uuid,
        at: OffsetDateTime,
    ) -> Result<(), RepoError> {
        let result = sqlx::query(
            "update code_comments set \
               state = $2, updated_at = $4, \
               resolved_by = case when $2 = 'resolved' then $3 \
                                  when $2 = 'open' then null else resolved_by end, \
               resolved_at = case when $2 = 'resolved' then $4 \
                                  when $2 = 'open' then null else resolved_at end, \
               closed_by = case when $2 = 'closed' then $3 else closed_by end, \
               closed_at = case when $2 = 'closed' then $4 else closed_at end \
             where id = $1",
        )
        .bind(id)
        .bind(state.as_str())
        .bind(actor_id)
        .bind(at)
        .execute(self.pool())
        .await
        .map_err(map_write_error)?;
        if result.rows_affected() == 0 {
            return Err(RepoError::NotFound);
        }
        Ok(())
    }
}

impl PostgresStore {
    async fn thread_from_row(&self, row: sqlx::postgres::PgRow) -> Result<CodeComment, RepoError> {
        let comment = comment_dao_fields(&row)?;
        let replies = self.replies(comment.id).await?;
        Ok(CodeComment {
            id: comment.id,
            project_id: comment.project_id,
            task_id: comment.task_id,
            branch: comment.branch,
            path: comment.path,
            line: comment.line,
            commit: comment.commit,
            body: comment.body,
            author: author_from_row(&row)?,
            state: comment.state,
            outdated: comment.outdated,
            created_at: comment.created_at,
            updated_at: comment.updated_at,
            replies,
        })
    }

    async fn replies(&self, comment_id: Uuid) -> Result<Vec<CodeCommentReply>, RepoError> {
        let rows = sqlx::query(
            "select r.id, r.comment_id, r.author_id, r.body, r.created_at, \
                    a.handle, a.display_name, a.kind \
             from code_comment_replies r \
             join accounts a on a.id = r.author_id \
             where r.comment_id = $1 order by r.created_at",
        )
        .bind(comment_id)
        .fetch_all(self.pool())
        .await
        .map_err(backend)?;
        rows.iter()
            .map(|row| {
                Ok(CodeCommentReply {
                    id: row.try_get("id").map_err(backend)?,
                    comment_id: row.try_get("comment_id").map_err(backend)?,
                    author: author_from_row(row)?,
                    body: row.try_get("body").map_err(backend)?,
                    created_at: row.try_get("created_at").map_err(backend)?,
                })
            })
            .collect()
    }
}

fn author_from_row(row: &sqlx::postgres::PgRow) -> Result<CodeCommentAuthor, RepoError> {
    Ok(CodeCommentAuthor {
        id: row.try_get("author_id").map_err(backend)?,
        handle: row.try_get("handle").map_err(backend)?,
        display_name: row.try_get("display_name").map_err(backend)?,
        kind: row.try_get("kind").map_err(backend)?,
    })
}

fn comment_dao(row: sqlx::postgres::PgRow) -> Result<CodeCommentDAO, RepoError> {
    comment_dao_fields(&row)
}

fn comment_dao_fields(row: &sqlx::postgres::PgRow) -> Result<CodeCommentDAO, RepoError> {
    let state: String = row.try_get("state").map_err(backend)?;
    Ok(CodeCommentDAO {
        id: row.try_get("id").map_err(backend)?,
        project_id: row.try_get("project_id").map_err(backend)?,
        task_id: row.try_get("task_id").map_err(backend)?,
        branch: row.try_get("branch").map_err(backend)?,
        path: row.try_get("path").map_err(backend)?,
        line: row.try_get::<i32, _>("line").map_err(backend)?.max(1) as u32,
        commit: row.try_get("commit").map_err(backend)?,
        body: row.try_get("body").map_err(backend)?,
        author_id: row.try_get("author_id").map_err(backend)?,
        author_kind: row.try_get("author_kind").map_err(backend)?,
        state: CodeCommentState::parse(&state)
            .ok_or_else(|| RepoError::Backend(format!("unknown code comment state {state}")))?,
        outdated: row.try_get("outdated").map_err(backend)?,
        created_at: row.try_get("created_at").map_err(backend)?,
        updated_at: row.try_get("updated_at").map_err(backend)?,
        resolved_by: row.try_get("resolved_by").map_err(backend)?,
        resolved_at: row.try_get("resolved_at").map_err(backend)?,
        closed_by: row.try_get("closed_by").map_err(backend)?,
        closed_at: row.try_get("closed_at").map_err(backend)?,
    })
}
