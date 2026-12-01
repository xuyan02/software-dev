//! Postgres persistence for Git merge requests and anchored review threads.

use foundry_app::{GitMergeRequestRepository, RepoError};
use foundry_domain::{
    GitMergeRequestCheckDAO, GitMergeRequestDAO, GitMergeRequestDiffDAO,
    GitMergeRequestRevisionDAO, GitMergeRequestStatus, GitReviewAnchor, GitReviewCommentDAO,
    GitReviewThreadDAO, GitReviewThreadStatus,
};
use sqlx::Row;
use sqlx::types::Json;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::PostgresStore;

fn backend(error: sqlx::Error) -> RepoError {
    RepoError::Backend(error.to_string())
}

fn map_write_error(error: sqlx::Error) -> RepoError {
    match &error {
        sqlx::Error::Database(database) if database.code().as_deref() == Some("23505") => {
            RepoError::Duplicate(error.to_string())
        }
        _ => RepoError::Backend(error.to_string()),
    }
}

#[derive(sqlx::FromRow)]
struct MergeRequestRow {
    id: Uuid,
    project_id: Uuid,
    task_id: Option<Uuid>,
    title: String,
    description: String,
    source_branch: String,
    target_branch: String,
    base_commit: String,
    head_commit: String,
    status: String,
    created_by: Uuid,
    created_at: OffsetDateTime,
    updated_at: OffsetDateTime,
    approved_by: Option<Uuid>,
    approved_at: Option<OffsetDateTime>,
    merge_commit: Option<String>,
}

fn merge_request(row: MergeRequestRow) -> Result<GitMergeRequestDAO, RepoError> {
    let status = GitMergeRequestStatus::parse(&row.status)
        .ok_or_else(|| RepoError::Invalid(format!("unknown git MR status {}", row.status)))?;
    Ok(GitMergeRequestDAO {
        id: row.id,
        project_id: row.project_id,
        task_id: row.task_id,
        title: row.title,
        description: row.description,
        source_branch: row.source_branch,
        target_branch: row.target_branch,
        base_commit: row.base_commit,
        head_commit: row.head_commit,
        status,
        created_by: row.created_by,
        created_at: row.created_at,
        updated_at: row.updated_at,
        approved_by: row.approved_by,
        approved_at: row.approved_at,
        merge_commit: row.merge_commit,
    })
}

#[derive(sqlx::FromRow)]
struct ThreadRow {
    id: Uuid,
    project_id: Uuid,
    merge_request_id: Uuid,
    anchor_commit: String,
    anchor: Json<GitReviewAnchor>,
    status: String,
    author_kind: String,
    author_id: Uuid,
    blocking: bool,
    created_at: OffsetDateTime,
    resolved_by: Option<Uuid>,
    resolved_at: Option<OffsetDateTime>,
    resolution: Option<String>,
}

fn thread(row: ThreadRow) -> Result<GitReviewThreadDAO, RepoError> {
    let status = GitReviewThreadStatus::parse(&row.status).ok_or_else(|| {
        RepoError::Invalid(format!("unknown review thread status {}", row.status))
    })?;
    Ok(GitReviewThreadDAO {
        id: row.id,
        project_id: row.project_id,
        merge_request_id: row.merge_request_id,
        anchor_commit: row.anchor_commit,
        anchor: row.anchor.0,
        status,
        author_kind: row.author_kind,
        author_id: row.author_id,
        blocking: row.blocking,
        created_at: row.created_at,
        resolved_by: row.resolved_by,
        resolved_at: row.resolved_at,
        resolution: row.resolution,
    })
}

#[derive(sqlx::FromRow)]
struct CommentRow {
    id: Uuid,
    project_id: Uuid,
    merge_request_id: Uuid,
    thread_id: Uuid,
    author_kind: String,
    author_id: Uuid,
    body: String,
    created_at: OffsetDateTime,
}

fn comment(row: CommentRow) -> GitReviewCommentDAO {
    GitReviewCommentDAO {
        id: row.id,
        project_id: row.project_id,
        merge_request_id: row.merge_request_id,
        thread_id: row.thread_id,
        author_kind: row.author_kind,
        author_id: row.author_id,
        body: row.body,
        created_at: row.created_at,
    }
}

#[derive(sqlx::FromRow)]
struct CheckRow {
    id: Uuid,
    project_id: Uuid,
    merge_request_id: Uuid,
    kind: String,
    command: String,
    exit_code: Option<i32>,
    summary: String,
    log: String,
    commit: String,
    created_at: OffsetDateTime,
}

impl From<CheckRow> for GitMergeRequestCheckDAO {
    fn from(row: CheckRow) -> Self {
        Self {
            id: row.id,
            project_id: row.project_id,
            merge_request_id: row.merge_request_id,
            kind: row.kind,
            command: row.command,
            exit_code: row.exit_code,
            summary: row.summary,
            log: row.log,
            commit: row.commit,
            created_at: row.created_at,
        }
    }
}

#[derive(sqlx::FromRow)]
struct DiffRow {
    id: Uuid,
    project_id: Uuid,
    merge_request_id: Uuid,
    base_commit: String,
    head_commit: String,
    patch: String,
    created_at: OffsetDateTime,
}

impl From<DiffRow> for GitMergeRequestDiffDAO {
    fn from(row: DiffRow) -> Self {
        Self {
            id: row.id,
            project_id: row.project_id,
            merge_request_id: row.merge_request_id,
            base_commit: row.base_commit,
            head_commit: row.head_commit,
            patch: row.patch,
            created_at: row.created_at,
        }
    }
}

#[async_trait::async_trait]
impl GitMergeRequestRepository for PostgresStore {
    async fn insert(&self, merge_request: &GitMergeRequestDAO) -> Result<(), RepoError> {
        sqlx::query(
            "insert into git_merge_requests \
             (id, project_id, task_id, title, description, source_branch, target_branch, \
              base_commit, head_commit, status, created_by, created_at, updated_at) \
             values ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13)",
        )
        .bind(merge_request.id)
        .bind(merge_request.project_id)
        .bind(merge_request.task_id)
        .bind(&merge_request.title)
        .bind(&merge_request.description)
        .bind(&merge_request.source_branch)
        .bind(&merge_request.target_branch)
        .bind(&merge_request.base_commit)
        .bind(&merge_request.head_commit)
        .bind(merge_request.status.as_str())
        .bind(merge_request.created_by)
        .bind(merge_request.created_at)
        .bind(merge_request.updated_at)
        .execute(self.pool())
        .await
        .map_err(map_write_error)?;
        Ok(())
    }

    async fn get(
        &self,
        project_id: Uuid,
        id: Uuid,
    ) -> Result<Option<GitMergeRequestDAO>, RepoError> {
        let row = sqlx::query_as::<_, MergeRequestRow>(
            "select id, project_id, task_id, title, description, source_branch, target_branch, \
             base_commit, head_commit, status, created_by, created_at, updated_at, \
             approved_by, approved_at, merge_commit \
             from git_merge_requests where project_id = $1 and id = $2",
        )
        .bind(project_id)
        .bind(id)
        .fetch_optional(self.pool())
        .await
        .map_err(backend)?;
        row.map(merge_request).transpose()
    }

    async fn find_for_task(
        &self,
        project_id: Uuid,
        task_id: Uuid,
    ) -> Result<Option<GitMergeRequestDAO>, RepoError> {
        let row = sqlx::query_as::<_, MergeRequestRow>(
            "select id, project_id, task_id, title, description, source_branch, target_branch, \
             base_commit, head_commit, status, created_by, created_at, updated_at, \
             approved_by, approved_at, merge_commit \
             from git_merge_requests where project_id = $1 and task_id = $2 \
             order by created_at desc limit 1",
        )
        .bind(project_id)
        .bind(task_id)
        .fetch_optional(self.pool())
        .await
        .map_err(backend)?;
        row.map(merge_request).transpose()
    }

    async fn list(&self, project_id: Uuid) -> Result<Vec<GitMergeRequestDAO>, RepoError> {
        let rows = sqlx::query_as::<_, MergeRequestRow>(
            "select id, project_id, task_id, title, description, source_branch, target_branch, \
             base_commit, head_commit, status, created_by, created_at, updated_at, \
             approved_by, approved_at, merge_commit \
             from git_merge_requests where project_id = $1 order by created_at desc",
        )
        .bind(project_id)
        .fetch_all(self.pool())
        .await
        .map_err(backend)?;
        rows.into_iter().map(merge_request).collect()
    }

    async fn delete(&self, project_id: Uuid, id: Uuid) -> Result<bool, RepoError> {
        let result =
            sqlx::query("delete from git_merge_requests where project_id = $1 and id = $2")
                .bind(project_id)
                .bind(id)
                .execute(self.pool())
                .await
                .map_err(map_write_error)?;
        Ok(result.rows_affected() > 0)
    }

    async fn append_revision(
        &self,
        project_id: Uuid,
        id: Uuid,
        base_commit: &str,
        head_commit: &str,
        patch: &str,
        now: OffsetDateTime,
    ) -> Result<GitMergeRequestRevisionDAO, RepoError> {
        let revision_id = Uuid::now_v7();
        let revision: i32 = sqlx::query_scalar(
            "insert into git_merge_request_revisions \
             (id, project_id, merge_request_id, revision, base_commit, head_commit, patch, created_at) \
             values ($1, $2, $3, \
               (select coalesce(max(revision), 0) + 1 from git_merge_request_revisions \
                where merge_request_id = $3), \
               $4, $5, $6, $7) \
             returning revision",
        )
        .bind(revision_id)
        .bind(project_id)
        .bind(id)
        .bind(base_commit)
        .bind(head_commit)
        .bind(patch)
        .bind(now)
        .fetch_one(self.pool())
        .await
        .map_err(map_write_error)?;
        Ok(GitMergeRequestRevisionDAO {
            id: revision_id,
            project_id,
            merge_request_id: id,
            revision: revision.max(1) as u32,
            base_commit: base_commit.to_string(),
            head_commit: head_commit.to_string(),
            patch: patch.to_string(),
            created_at: now,
        })
    }

    async fn list_revisions(
        &self,
        project_id: Uuid,
        id: Uuid,
    ) -> Result<Vec<GitMergeRequestRevisionDAO>, RepoError> {
        let rows = sqlx::query(
            "select id, revision, base_commit, head_commit, patch, created_at \
             from git_merge_request_revisions \
             where project_id = $1 and merge_request_id = $2 order by revision",
        )
        .bind(project_id)
        .bind(id)
        .fetch_all(self.pool())
        .await
        .map_err(backend)?;
        rows.iter()
            .map(|row| {
                Ok(GitMergeRequestRevisionDAO {
                    id: row.try_get("id").map_err(backend)?,
                    project_id,
                    merge_request_id: id,
                    revision: row.try_get::<i32, _>("revision").map_err(backend)?.max(1) as u32,
                    base_commit: row.try_get("base_commit").map_err(backend)?,
                    head_commit: row.try_get("head_commit").map_err(backend)?,
                    patch: row.try_get("patch").map_err(backend)?,
                    created_at: row.try_get("created_at").map_err(backend)?,
                })
            })
            .collect()
    }

    async fn revision(
        &self,
        project_id: Uuid,
        id: Uuid,
        revision: u32,
    ) -> Result<Option<GitMergeRequestRevisionDAO>, RepoError> {
        let row = sqlx::query(
            "select id, base_commit, head_commit, patch, created_at \
             from git_merge_request_revisions \
             where project_id = $1 and merge_request_id = $2 and revision = $3",
        )
        .bind(project_id)
        .bind(id)
        .bind(revision as i32)
        .fetch_optional(self.pool())
        .await
        .map_err(backend)?;
        row.map(|row| {
            Ok(GitMergeRequestRevisionDAO {
                id: row.try_get("id").map_err(backend)?,
                project_id,
                merge_request_id: id,
                revision,
                base_commit: row.try_get("base_commit").map_err(backend)?,
                head_commit: row.try_get("head_commit").map_err(backend)?,
                patch: row.try_get("patch").map_err(backend)?,
                created_at: row.try_get("created_at").map_err(backend)?,
            })
        })
        .transpose()
    }

    async fn set_revision_patch(
        &self,
        project_id: Uuid,
        id: Uuid,
        head_commit: &str,
        patch: &str,
    ) -> Result<bool, RepoError> {
        let result = sqlx::query(
            "update git_merge_request_revisions set patch = $4 \
             where project_id = $1 and merge_request_id = $2 and head_commit = $3",
        )
        .bind(project_id)
        .bind(id)
        .bind(head_commit)
        .bind(patch)
        .execute(self.pool())
        .await
        .map_err(map_write_error)?;
        Ok(result.rows_affected() > 0)
    }

    async fn update_head(
        &self,
        project_id: Uuid,
        id: Uuid,
        base_commit: &str,
        head_commit: &str,
        now: OffsetDateTime,
    ) -> Result<bool, RepoError> {
        let result = sqlx::query(
            "update git_merge_requests set base_commit = $3, head_commit = $4, updated_at = $5 \
             where project_id = $1 and id = $2 and status = 'open'",
        )
        .bind(project_id)
        .bind(id)
        .bind(base_commit)
        .bind(head_commit)
        .bind(now)
        .execute(self.pool())
        .await
        .map_err(map_write_error)?;
        Ok(result.rows_affected() == 1)
    }

    async fn outdate_threads(
        &self,
        project_id: Uuid,
        id: Uuid,
        head_commit: &str,
    ) -> Result<u64, RepoError> {
        let result = sqlx::query(
            "update git_review_threads set status = 'outdated' \
             where project_id = $1 and merge_request_id = $2 and status = 'open' \
               and anchor_commit <> $3 and anchor->>'kind' = 'file_line'",
        )
        .bind(project_id)
        .bind(id)
        .bind(head_commit)
        .execute(self.pool())
        .await
        .map_err(map_write_error)?;
        Ok(result.rows_affected())
    }

    async fn save_approval(
        &self,
        project_id: Uuid,
        id: Uuid,
        approved_by: Uuid,
        now: OffsetDateTime,
    ) -> Result<bool, RepoError> {
        let result = sqlx::query(
            "update git_merge_requests set approved_by = $3, approved_at = $4, updated_at = $4 \
             where project_id = $1 and id = $2 and status = 'open'",
        )
        .bind(project_id)
        .bind(id)
        .bind(approved_by)
        .bind(now)
        .execute(self.pool())
        .await
        .map_err(map_write_error)?;
        Ok(result.rows_affected() == 1)
    }

    async fn save_merge_commit(
        &self,
        project_id: Uuid,
        id: Uuid,
        merge_commit: &str,
        now: OffsetDateTime,
    ) -> Result<bool, RepoError> {
        let result = sqlx::query(
            "update git_merge_requests set merge_commit = $3, status = 'merged', updated_at = $4 \
             where project_id = $1 and id = $2 and status = 'open'",
        )
        .bind(project_id)
        .bind(id)
        .bind(merge_commit)
        .bind(now)
        .execute(self.pool())
        .await
        .map_err(map_write_error)?;
        Ok(result.rows_affected() == 1)
    }

    async fn insert_thread(
        &self,
        thread: &GitReviewThreadDAO,
        comment: &GitReviewCommentDAO,
    ) -> Result<(), RepoError> {
        let mut tx = self.pool().begin().await.map_err(backend)?;
        sqlx::query(
            "insert into git_review_threads \
             (id, project_id, merge_request_id, anchor_commit, anchor, status, author_kind, \
              author_id, blocking, created_at) \
             values ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)",
        )
        .bind(thread.id)
        .bind(thread.project_id)
        .bind(thread.merge_request_id)
        .bind(&thread.anchor_commit)
        .bind(Json(&thread.anchor))
        .bind(thread.status.as_str())
        .bind(&thread.author_kind)
        .bind(thread.author_id)
        .bind(thread.blocking)
        .bind(thread.created_at)
        .execute(&mut *tx)
        .await
        .map_err(map_write_error)?;
        sqlx::query(
            "insert into git_review_comments \
             (id, project_id, merge_request_id, thread_id, author_kind, author_id, body, created_at) \
             values ($1,$2,$3,$4,$5,$6,$7,$8)",
        )
        .bind(comment.id)
        .bind(comment.project_id)
        .bind(comment.merge_request_id)
        .bind(comment.thread_id)
        .bind(&comment.author_kind)
        .bind(comment.author_id)
        .bind(&comment.body)
        .bind(comment.created_at)
        .execute(&mut *tx)
        .await
        .map_err(map_write_error)?;
        tx.commit().await.map_err(backend)?;
        Ok(())
    }

    async fn add_comment(&self, comment: &GitReviewCommentDAO) -> Result<bool, RepoError> {
        let result = sqlx::query(
            "insert into git_review_comments \
             (id, project_id, merge_request_id, thread_id, author_kind, author_id, body, created_at) \
             select $1,$2,$3,$4,$5,$6,$7,$8 \
             where exists (select 1 from git_review_threads \
                           where id = $4 and project_id = $2 and merge_request_id = $3 \
                             and status = 'open')",
        )
        .bind(comment.id)
        .bind(comment.project_id)
        .bind(comment.merge_request_id)
        .bind(comment.thread_id)
        .bind(&comment.author_kind)
        .bind(comment.author_id)
        .bind(&comment.body)
        .bind(comment.created_at)
        .execute(self.pool())
        .await
        .map_err(map_write_error)?;
        Ok(result.rows_affected() == 1)
    }

    async fn threads(
        &self,
        project_id: Uuid,
        merge_request_id: Uuid,
    ) -> Result<Vec<GitReviewThreadDAO>, RepoError> {
        let rows = sqlx::query_as::<_, ThreadRow>(
            "select id, project_id, merge_request_id, anchor_commit, anchor, status, author_kind, \
             author_id, blocking, created_at, resolved_by, resolved_at, resolution \
             from git_review_threads where project_id = $1 and merge_request_id = $2 \
             order by created_at",
        )
        .bind(project_id)
        .bind(merge_request_id)
        .fetch_all(self.pool())
        .await
        .map_err(backend)?;
        rows.into_iter().map(thread).collect()
    }

    async fn comments(
        &self,
        project_id: Uuid,
        merge_request_id: Uuid,
    ) -> Result<Vec<GitReviewCommentDAO>, RepoError> {
        let rows = sqlx::query_as::<_, CommentRow>(
            "select id, project_id, merge_request_id, thread_id, author_kind, author_id, body, created_at \
             from git_review_comments where project_id = $1 and merge_request_id = $2 \
             order by created_at",
        )
        .bind(project_id)
        .bind(merge_request_id)
        .fetch_all(self.pool())
        .await
        .map_err(backend)?;
        Ok(rows.into_iter().map(comment).collect())
    }

    async fn thread(
        &self,
        project_id: Uuid,
        merge_request_id: Uuid,
        thread_id: Uuid,
    ) -> Result<Option<GitReviewThreadDAO>, RepoError> {
        let row = sqlx::query_as::<_, ThreadRow>(
            "select id, project_id, merge_request_id, anchor_commit, anchor, status, author_kind, \
             author_id, blocking, created_at, resolved_by, resolved_at, resolution \
             from git_review_threads \
             where project_id = $1 and merge_request_id = $2 and id = $3",
        )
        .bind(project_id)
        .bind(merge_request_id)
        .bind(thread_id)
        .fetch_optional(self.pool())
        .await
        .map_err(backend)?;
        row.map(thread).transpose()
    }

    async fn resolve_thread(
        &self,
        project_id: Uuid,
        merge_request_id: Uuid,
        thread_id: Uuid,
        resolved_by: Uuid,
        resolution: &str,
        now: OffsetDateTime,
    ) -> Result<bool, RepoError> {
        let result = sqlx::query(
            "update git_review_threads \
             set status = 'resolved', resolved_by = $4, resolved_at = $5, resolution = $6 \
             where project_id = $1 and merge_request_id = $2 and id = $3 and status = 'open'",
        )
        .bind(project_id)
        .bind(merge_request_id)
        .bind(thread_id)
        .bind(resolved_by)
        .bind(now)
        .bind(resolution)
        .execute(self.pool())
        .await
        .map_err(map_write_error)?;
        Ok(result.rows_affected() == 1)
    }

    async fn insert_check(&self, check: &GitMergeRequestCheckDAO) -> Result<(), RepoError> {
        sqlx::query(
            "insert into git_merge_request_checks \
             (id, project_id, merge_request_id, kind, command, exit_code, summary, log, commit, created_at) \
             values ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)",
        )
        .bind(check.id)
        .bind(check.project_id)
        .bind(check.merge_request_id)
        .bind(&check.kind)
        .bind(&check.command)
        .bind(check.exit_code)
        .bind(&check.summary)
        .bind(&check.log)
        .bind(&check.commit)
        .bind(check.created_at)
        .execute(self.pool())
        .await
        .map_err(map_write_error)?;
        Ok(())
    }

    async fn checks(
        &self,
        project_id: Uuid,
        merge_request_id: Uuid,
    ) -> Result<Vec<GitMergeRequestCheckDAO>, RepoError> {
        let rows = sqlx::query_as::<_, CheckRow>(
            "select id, project_id, merge_request_id, kind, command, exit_code, summary, log, \
             commit, created_at from git_merge_request_checks \
             where project_id = $1 and merge_request_id = $2 order by created_at",
        )
        .bind(project_id)
        .bind(merge_request_id)
        .fetch_all(self.pool())
        .await
        .map_err(backend)?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    async fn save_diff(&self, diff: &GitMergeRequestDiffDAO) -> Result<(), RepoError> {
        sqlx::query(
            "insert into git_merge_request_diffs \
             (id, project_id, merge_request_id, base_commit, head_commit, patch, created_at) \
             values ($1,$2,$3,$4,$5,$6,$7)",
        )
        .bind(diff.id)
        .bind(diff.project_id)
        .bind(diff.merge_request_id)
        .bind(&diff.base_commit)
        .bind(&diff.head_commit)
        .bind(&diff.patch)
        .bind(diff.created_at)
        .execute(self.pool())
        .await
        .map_err(map_write_error)?;
        Ok(())
    }

    async fn latest_diff(
        &self,
        project_id: Uuid,
        merge_request_id: Uuid,
    ) -> Result<Option<GitMergeRequestDiffDAO>, RepoError> {
        let row = sqlx::query_as::<_, DiffRow>(
            "select id, project_id, merge_request_id, base_commit, head_commit, patch, created_at \
             from git_merge_request_diffs \
             where project_id = $1 and merge_request_id = $2 \
             order by created_at desc limit 1",
        )
        .bind(project_id)
        .bind(merge_request_id)
        .fetch_optional(self.pool())
        .await
        .map_err(backend)?;
        Ok(row.map(Into::into))
    }
}
