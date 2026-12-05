//! `ProjectRepository`: project rows, their members and their events.

use crate::{PostgresStore, backend, map_write_error, parse_enum};
use async_trait::async_trait;
use foundry_app::{ProjectFilter, ProjectRepository, RepoError};
use foundry_domain::{DomainEvent, Project, ProjectMember};
use time::OffsetDateTime;
use uuid::Uuid;

#[async_trait]
impl ProjectRepository for PostgresStore {
    async fn insert(&self, project: &Project) -> Result<(), RepoError> {
        let mut tx = self.pool.begin().await.map_err(backend)?;
        PostgresStore::insert_project_row(&mut tx, project).await?;
        PostgresStore::insert_members(&mut tx, project).await?;
        tx.commit().await.map_err(backend)?;
        Ok(())
    }

    async fn insert_with_root(
        &self,
        project: &Project,
        root: &foundry_domain::TaskDAO,
        events: &[DomainEvent],
    ) -> Result<(), RepoError> {
        let mut tx = self.pool.begin().await.map_err(backend)?;
        PostgresStore::insert_project_row(&mut tx, project).await?;
        PostgresStore::insert_members(&mut tx, project).await?;
        // The root task is a task row like any other, and this call stores one: ask the same
        // question `TaskRepository::insert` asks, after the project row it names is written
        // (memory's `insert_with_root` inserts the project row and then calls `write_task`,
        // which checks it in that order). Left to the keys, a missing parent and a parent of
        // another project would share one `foreign_key_violation` and the answer would depend
        // on which constraint fired first.
        crate::task::check_task_references(&mut tx, root, &[]).await?;
        crate::task::insert_task(&mut tx, root).await?;
        crate::task::append_events(&mut tx, project.id, events).await?;
        tx.commit().await.map_err(backend)?;
        Ok(())
    }

    async fn save(&self, project: &Project, expected_version: u32) -> Result<(), RepoError> {
        let mut tx = self.pool.begin().await.map_err(backend)?;
        let result = sqlx::query(
            "update projects set name = $3, description = $4, git_repository = $5, git_branch = $6, \
             arche_url = $7, arche_branch = $8, skip_human_review = $9, test_capsule = $10, status = $11, version = $12, updated_at = $13, git_upstream = $14 \
             where id = $1 and version = $2",
        )
        .bind(project.id)
        .bind(expected_version as i32)
        .bind(&project.name)
        .bind(&project.description)
        .bind(&project.git_repository)
        .bind(&project.git_branch)
        .bind(&project.arche_url)
        .bind(&project.arche_branch)
        .bind(project.skip_human_review)
        .bind(project.test_capsule.as_str())
        .bind(project.status.as_str())
        .bind(project.version as i32)
        .bind(project.updated_at)
        .bind(&project.git_upstream)
        .execute(&mut *tx)
        .await
        .map_err(map_write_error)?;
        if result.rows_affected() == 0 {
            return Err(PostgresStore::cas_error(
                &mut *tx,
                "projects",
                project.id,
                expected_version,
            )
            .await);
        }
        sqlx::query("delete from project_members where project_id = $1")
            .bind(project.id)
            .execute(&mut *tx)
            .await
            .map_err(backend)?;
        PostgresStore::insert_members(&mut tx, project).await?;
        tx.commit().await.map_err(backend)?;
        Ok(())
    }

    async fn get(&self, id: Uuid) -> Result<Option<Project>, RepoError> {
        let row = sqlx::query_as::<_, ProjectRow>(
            "select id, name, description, git_repository, git_upstream, git_branch, arche_url, arche_branch, skip_human_review, test_capsule, status, root_task_id, version, created_at, updated_at \
             from projects where id = $1",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await
        .map_err(backend)?;
        let Some(row) = row else {
            return Ok(None);
        };
        let members = self.project_members(id).await?;
        row.into_project(members).map(Some)
    }

    async fn delete(&self, id: Uuid, expected_version: u32) -> Result<(), RepoError> {
        let mut tx = self.pool.begin().await.map_err(backend)?;
        let current: Option<i32> =
            sqlx::query_scalar("select version from projects where id = $1 for update")
                .bind(id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(backend)?;
        let Some(current) = current else {
            return Err(RepoError::NotFound);
        };
        let current = current.max(0) as u32;
        if current != expected_version {
            return Err(RepoError::Conflict {
                expected: expected_version,
                actual: current,
            });
        }

        // Events are keyed by project for Task events and by aggregate for
        // project-scoped aggregates. Remove both before their rows disappear.
        sqlx::query(
            "delete from events \
             where project_id = $1 \
                or aggregate_id = $1 \
                or aggregate_id in (select id from issues where project_id = $1) \
                or aggregate_id in (select id from tasks where project_id = $1)",
        )
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(backend)?;
        sqlx::query(
            "delete from event_consumer_cursors \
             where partition_key in (select id::text from tasks where project_id = $1)",
        )
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(backend)?;

        // The remaining task tables cascade from tasks, including `task_dependencies` and
        // `tasks.parent_id` since 0086: a parent and a dependency are tasks of the same project,
        // so nothing outside this project can point at the rows deleted here, and nothing inside
        // it survives the cascade. There used to be two statements before this one - a manual
        // `delete from task_dependencies` and an `update tasks set parent_id = null where
        // project_id <> $1` - and the second rewrote another project's rows because the schema
        // allowed a cross-project parent in the first place.
        sqlx::query("delete from tasks where project_id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(backend)?;

        // An issue in another project may still point at one being removed.
        // Cross-project references are not supported, but the foreign key
        // would otherwise block the delete.
        sqlx::query(
            "update issues set duplicate_of = null \
             where duplicate_of in (select id from issues where project_id = $1) \
               and project_id <> $1",
        )
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(backend)?;
        sqlx::query("delete from issues where project_id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(backend)?;
        sqlx::query("delete from documents where project_id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(backend)?;
        // Every table that referenced a project has been dropped (project_briefs by 0029,
        // links and decisions by 0075, the anchor/requirements/project document tables by
        // 0067) or cascades, so `projects` is the last row to go. Deleting from a table that
        // no longer exists would abort the whole transaction with `undefined_table`.
        sqlx::query("delete from projects where id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(backend)?;

        tx.commit().await.map_err(backend)?;
        Ok(())
    }

    async fn list(&self, filter: ProjectFilter) -> Result<Vec<Project>, RepoError> {
        let status = filter.status.map(|status| status.as_str().to_string());
        // Membership and paging are part of the query: `list_visible` used to read every
        // project (with every member row) and then `retain` on membership, so a member's
        // project list was paid for by the whole table.
        let rows = sqlx::query_as::<_, ProjectRow>(
            "select id, name, description, git_repository, git_upstream, git_branch, arche_url, arche_branch, skip_human_review, test_capsule, status, root_task_id, version, created_at, updated_at \
             from projects \
             where ($1::text is null or status = $1) \
             and ($2::text is null or strpos(lower(name), lower($2)) > 0) \
             and ($3::uuid is null or exists (select 1 from project_members m where m.project_id = projects.id and m.account_id = $3)) \
             order by created_at \
             limit $4 offset $5",
        )
        .bind(status)
        .bind(filter.text)
        .bind(filter.member)
        .bind(filter.limit.map(|limit| limit as i64))
        .bind(filter.offset.unwrap_or(0) as i64)
        .fetch_all(&self.pool)
        .await
        .map_err(backend)?;
        let ids: Vec<Uuid> = rows.iter().map(|row| row.0).collect();
        let mut members = self.members_for(&ids).await?;
        rows.into_iter()
            .map(|row| {
                let project_members = members.remove(&row.0).unwrap_or_default();
                row.into_project(project_members)
            })
            .collect()
    }
}

type ProjectRow = (
    Uuid,
    String,
    Option<String>,
    String,
    String,
    String,
    String,
    String,
    bool,
    String,
    String,
    Option<Uuid>,
    i32,
    OffsetDateTime,
    OffsetDateTime,
);

trait IntoProject {
    fn into_project(self, members: Vec<ProjectMember>) -> Result<Project, RepoError>;
}

impl IntoProject for ProjectRow {
    fn into_project(self, members: Vec<ProjectMember>) -> Result<Project, RepoError> {
        let (
            id,
            name,
            description,
            git_repository,
            git_upstream,
            git_branch,
            arche_url,
            arche_branch,
            skip_human_review,
            test_capsule,
            status,
            root_task_id,
            version,
            created_at,
            updated_at,
        ) = self;
        Ok(Project {
            id,
            name,
            description,
            git_repository,
            git_upstream,
            git_branch,
            arche_url,
            arche_branch,
            skip_human_review,
            test_capsule: test_capsule.parse().map_err(|_| {
                RepoError::Backend(format!("unknown project capsule profile {test_capsule}"))
            })?,
            status: parse_enum(&status)?,
            root_task_id,
            members,
            version: version.max(0) as u32,
            created_at,
            updated_at,
        })
    }
}
