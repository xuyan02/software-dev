//! Postgres adapter.
//!
//! The schema lives in `migrations/` and is applied by [`PostgresStore::migrate`]
//! at startup. Operational state is stored transactionally: aggregates keep a
//! JSONB snapshot in `body` (so a row rebuilds without replaying events) while
//! scalar columns are projections used for filtering and indexing.
//!
//! Design constraints:
//!
//! * `save` is `UPDATE ... WHERE id = $1 AND version = $2`; a zero-row result is
//!   mapped to [`RepoError::Conflict`] (or `NotFound` when the row is absent).
//! * events are written in one transaction. They are not yet atomic with the
//!   aggregate write, because the repository and event sink are separate ports;
//!   the aggregate change commits first.
//! * the project-domain aggregates (issue, task, project, quality, trigger, code comment,
//!   arche merge request) have project-scoped list/get paths. Agent- and account-level lists
//!   are intentionally global queries: `agents.rs` answers `list_agent_definitions`,
//!   `list_agent_bindings`, `list_agent_processes` and `dispatcher_agent` across projects,
//!   because the management plane and the dispatcher work on the whole installation.

use fornax_app::RepoError;
use fornax_domain::{AccountKind, AccountRole, AccountStatus, Actor, Project, ProjectMember};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use sqlx::postgres::{PgPool, PgPoolOptions};
use sqlx::{Postgres, Transaction};
use std::collections::HashMap;
use time::OffsetDateTime;
use uuid::Uuid;

mod account;
mod agent_runs;
mod agents;
mod code_comment;
mod event_sink;
mod file_quality;
mod git_merge_request;
mod issue;
mod merge_request;
mod project;
mod quality;
mod session;
mod task;
mod task_relation;
mod trigger;
mod workflow;

pub use task::PostgresTaskDispatcher;
pub use workflow::PostgresWorkflowCatalog;

pub use agent_runs::REVIEW_SCAN_LIMIT;
pub use agents::{
    AssignedTask, FornaxChange, listen_fornax_changes, listen_issue_changes, listen_task_changes,
};
pub use event_sink::PostgresEventSink;

pub(crate) use issue::insert_issue_row;
pub(crate) use task_relation::insert_issue_relation_row;

#[derive(Clone)]
pub struct PostgresStore {
    pool: PgPool,
}

impl PostgresStore {
    pub async fn connect(database_url: &str) -> Result<Self, sqlx::Error> {
        Self::connect_with_max_connections(database_url, 10).await
    }

    pub async fn connect_with_max_connections(
        database_url: &str,
        max_connections: u32,
    ) -> Result<Self, sqlx::Error> {
        let pool = PgPoolOptions::new()
            .max_connections(max_connections)
            .connect(database_url)
            .await?;
        Ok(Self { pool })
    }

    pub fn from_pool(pool: PgPool) -> Self {
        Self { pool }
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// Capsule profile configured for the project's final-artifact tests.
    pub async fn project_test_capsule(&self, project_id: Uuid) -> Result<String, sqlx::Error> {
        Ok(
            sqlx::query_scalar("select test_capsule from projects where id = $1")
                .bind(project_id)
                .fetch_optional(&self.pool)
                .await?
                .unwrap_or_else(|| "cli".to_string()),
        )
    }

    /// Apply every migration embedded from `migrations/`. Idempotent: sqlx
    /// records applied versions in `_sqlx_migrations`.
    pub async fn migrate(&self) -> Result<(), sqlx::migrate::MigrateError> {
        sqlx::migrate!("../../../migrations").run(&self.pool).await
    }

    /// Turn a zero-row CAS update into the error the caller can act on.
    ///
    /// The version is read through the caller's own connection: every call site is either
    /// inside a transaction that already holds the row lock (the aggregate `save`s) or on a
    /// standalone write (`TriggerRepository::save`/`delete`, `AccountRepository::save`).
    /// Reading it from the pool while the transaction is still open would take a second
    /// connection from a pool this store caps at 10, so a burst of optimistic conflicts -
    /// which is the normal path, not an error path - could exhaust the pool and answer
    /// `500 Backend` instead of `409 Conflict`; on the transactional call sites it could
    /// also report a version another transaction had already replaced.
    async fn cas_error<'e, E>(executor: E, table: &str, id: Uuid, expected: u32) -> RepoError
    where
        E: sqlx::Executor<'e, Database = Postgres>,
    {
        let sql = format!("select version from {table} where id = $1");
        match sqlx::query_scalar::<_, i32>(&sql)
            .bind(id)
            .fetch_optional(executor)
            .await
        {
            Ok(Some(actual)) => RepoError::Conflict {
                expected,
                actual: actual.max(0) as u32,
            },
            Ok(None) => RepoError::NotFound,
            Err(error) => RepoError::Backend(error.to_string()),
        }
    }

    async fn project_members(&self, project_id: Uuid) -> Result<Vec<ProjectMember>, RepoError> {
        let rows: Vec<(Uuid, String, Vec<String>, OffsetDateTime)> = sqlx::query_as(
            "select account_id, role, revoked_identities, added_at from project_members \
             where project_id = $1 order by added_at",
        )
        .bind(project_id)
        .fetch_all(&self.pool)
        .await
        .map_err(backend)?;
        rows.into_iter()
            .map(|(account_id, role, revoked_identities, added_at)| {
                Ok(ProjectMember {
                    account_id,
                    role: parse_enum(&role)?,
                    revoked_identities,
                    added_at,
                })
            })
            .collect()
    }

    async fn members_for(
        &self,
        project_ids: &[Uuid],
    ) -> Result<HashMap<Uuid, Vec<ProjectMember>>, RepoError> {
        if project_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let rows: Vec<(Uuid, Uuid, String, Vec<String>, OffsetDateTime)> = sqlx::query_as(
            "select project_id, account_id, role, revoked_identities, added_at from project_members \
             where project_id = any($1) order by added_at",
        )
        .bind(project_ids)
        .fetch_all(&self.pool)
        .await
        .map_err(backend)?;
        let mut grouped: HashMap<Uuid, Vec<ProjectMember>> = HashMap::new();
        for (project_id, account_id, role, revoked_identities, added_at) in rows {
            grouped.entry(project_id).or_default().push(ProjectMember {
                account_id,
                role: parse_enum(&role)?,
                revoked_identities,
                added_at,
            });
        }
        Ok(grouped)
    }

    /// The single `insert into projects` statement: `insert` and
    /// `insert_with_root` only differ in the rows they append afterwards, so the
    /// column list and bind order have exactly one definition.
    async fn insert_project_row(
        tx: &mut Transaction<'_, Postgres>,
        project: &Project,
    ) -> Result<(), RepoError> {
        sqlx::query(
            "insert into projects \
             (id, name, description, git_repository, git_branch, arche_url, arche_branch, skip_human_review, test_capsule, status, root_task_id, version, created_at, updated_at, git_upstream, development_concurrency) \
             values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16)",
        )
        .bind(project.id)
        .bind(&project.name)
        .bind(&project.description)
        .bind(&project.git_repository)
        .bind(&project.git_branch)
        .bind(&project.arche_url)
        .bind(&project.arche_branch)
        .bind(project.skip_human_review)
        .bind(project.test_capsule.as_str())
        .bind(project.status.as_str())
        .bind(project.root_task_id)
        .bind(project.version as i32)
        .bind(project.created_at)
        .bind(project.updated_at)
        .bind(&project.git_upstream)
        .bind(project.development_concurrency as i32)
        .execute(&mut **tx)
        .await
        .map_err(map_write_error)?;
        Ok(())
    }

    /// Stores the members the aggregate carries.
    ///
    /// `project_members.account_id` references `accounts (id)`, but the memory adapter keeps a
    /// project's members inside the project row and refuses nothing when one of them names a
    /// missing account, so this write is outside the cross-adapter error contract: it keeps
    /// `backend()` rather than answering `NotFound` for a class the other adapter never
    /// produces. The service layer resolves the members it writes, so the violation only
    /// happens when an account is deleted between that read and this insert.
    async fn insert_members(
        tx: &mut Transaction<'_, Postgres>,
        project: &Project,
    ) -> Result<(), RepoError> {
        for member in &project.members {
            sqlx::query(
                "insert into project_members \
                 (project_id, account_id, role, revoked_identities, added_at) \
                 values ($1, $2, $3, $4, $5)",
            )
            .bind(project.id)
            .bind(member.account_id)
            .bind(enum_text(&member.role)?)
            .bind(&member.revoked_identities)
            .bind(member.added_at)
            .execute(&mut **tx)
            .await
            .map_err(backend)?;
        }
        Ok(())
    }
}

fn actor_kind(actor: &Actor) -> &'static str {
    match actor {
        Actor::Human { .. } => "human",
        Actor::Agent { .. } => "agent",
        Actor::System => "system",
    }
}

fn enum_text<T: Serialize>(value: &T) -> Result<String, RepoError> {
    match serde_json::to_value(value).map_err(|error| RepoError::Backend(error.to_string()))? {
        Value::String(text) => Ok(text),
        other => Err(RepoError::Backend(format!(
            "expected a string enum value, got {other}"
        ))),
    }
}

fn parse_enum<T: DeserializeOwned>(value: &str) -> Result<T, RepoError> {
    serde_json::from_value(Value::String(value.to_string()))
        .map_err(|error| RepoError::Backend(format!("unknown enum value {value:?}: {error}")))
}

fn parse_account_kind(value: &str) -> Result<AccountKind, RepoError> {
    parse_enum(value)
}

fn parse_account_role(value: &str) -> Result<AccountRole, RepoError> {
    parse_enum(value)
}

fn parse_account_status(value: &str) -> Result<AccountStatus, RepoError> {
    parse_enum(value)
}

fn to_json<T: Serialize>(value: &T) -> Result<Value, RepoError> {
    serde_json::to_value(value).map_err(|error| RepoError::Backend(error.to_string()))
}

fn from_json<T: DeserializeOwned>(value: Value) -> Result<T, RepoError> {
    serde_json::from_value(value).map_err(|error| RepoError::Backend(error.to_string()))
}

fn backend(error: sqlx::Error) -> RepoError {
    match error {
        sqlx::Error::RowNotFound => RepoError::NotFound,
        other => RepoError::Backend(other.to_string()),
    }
}

/// Turns a failed write into the error class the callers above the ports reason with.
///
/// Every write path that maps its errors through this function - accounts, agents, issues,
/// tasks, projects, code comments, review rows, task relations and file quality scores -
/// classifies the three SQLSTATEs the schema uses to refuse a write, instead of each one reading
/// the code itself. The memory adapter answers the same writes the same way wherever it
/// re-checks the reference, so the two backends agree where the crate's contract says they do:
///
/// - 23505 (unique violation) -> `RepoError::Duplicate`, the memory adapter's answer for a
///   repeated key; the service layer answers 409.
/// - 23503 (foreign key violation) -> `RepoError::NotFound`, the memory adapter's answer for a
///   write that names a row that is not there (a project, task, comment or author). A `Backend`
///   here would have been a 500 for a request the other adapter rejects as a 404. The memory
///   adapter re-checks the keys these writes name (`code_comments.resolved_by`/`closed_by`
///   included, see its `save_state`), so both answer the same class. The one exception is
///   `project_members.account_id`, which is outside this mapping altogether: `insert_members`
///   keeps `backend()` on purpose (see its note).
/// - 23514 (check violation) -> `RepoError::Invalid`, the memory adapter's answer for a value the
///   schema refuses: `file_quality_scores.level` outside 1..=4, `code_comments.line` below 1,
///   an `author_kind` outside its table's allowed set (`code_comments`, `code_comment_replies`,
///   `git_review_threads`, `git_review_comments`) and `arche_merge_requests` whose source and
///   target branch are the same. The constraint name travels in the message when Postgres
///   reports one, the way `Duplicate` already carries it.
///
/// One rule both adapters answer `Ok(())` to rather than a refusal: a replay of the same
/// `(task_id, idempotency_key)` on `task_operations`, which each dispatcher pre-checks before the
/// insert, so the unique key is only the guard against two writers racing (see the memory
/// adapter's `task::partition`).
///
/// Anything else stays a `Backend` error: a lost connection or a malformed statement is not a
/// request the memory adapter could answer, and must keep reaching the caller as a 500.
fn map_write_error(error: sqlx::Error) -> RepoError {
    if let sqlx::Error::Database(database) = &error {
        if database.is_unique_violation() {
            let detail = database
                .constraint()
                .map(str::to_string)
                .unwrap_or_else(|| "unique value".to_string());
            return RepoError::Duplicate(detail);
        }
        if database.is_foreign_key_violation() {
            return RepoError::NotFound;
        }
        if database.is_check_violation() {
            let detail = database
                .constraint()
                .map(str::to_string)
                .unwrap_or_else(|| "check constraint".to_string());
            return RepoError::Invalid(detail);
        }
    }
    backend(error)
}
