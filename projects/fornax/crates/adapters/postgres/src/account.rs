//! `AccountRepository`: account rows and the enum projections they store as text.

use crate::{
    PostgresStore, backend, map_write_error, parse_account_kind, parse_account_role,
    parse_account_status,
};
use async_trait::async_trait;
use fornax_app::{AccountFilter, AccountRepository, RepoError};
use fornax_domain::{Account, DomainEvent};
use time::OffsetDateTime;
use uuid::Uuid;

#[async_trait]
impl AccountRepository for PostgresStore {
    async fn insert(&self, account: &Account, events: &[DomainEvent]) -> Result<(), RepoError> {
        let mut tx = self.pool.begin().await.map_err(backend)?;
        insert_account_row(&mut *tx, account).await?;
        // The account row and the event it produced are one transaction: a caller that reads
        // the row back finds its `AccountCreated`, and a failed event write takes the row with
        // it instead of leaving an account no audit row mentions.
        append_account_events(&mut tx, events).await?;
        tx.commit().await.map_err(map_write_error)?;
        Ok(())
    }

    async fn save_keeping_an_active_admin(
        &self,
        account: &Account,
        expected_version: u32,
        events: &[DomainEvent],
    ) -> Result<(), RepoError> {
        let mut tx = self.pool.begin().await.map_err(backend)?;
        lock_account_invariants(&mut tx).await?;
        let stored: Option<(String, String, i32)> =
            sqlx::query_as("select role, status, version from accounts where id = $1 for update")
                .bind(account.id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(backend)?;
        let Some((role, status, version)) = stored else {
            return Err(RepoError::NotFound);
        };
        let version = version_from_i32(version);
        if version != expected_version {
            return Err(RepoError::Conflict {
                expected: expected_version,
                actual: version,
            });
        }
        // Only a demotion or suspension of an active administrator can break the
        // invariant; another write on an installation that has already lost its
        // administrators (a restored backup, a manual edit) must still go through.
        let was_active_admin = role == "admin" && status == "active";
        let stays_active_admin = account.is_admin() && account.is_active();
        if was_active_admin && !stays_active_admin {
            let others: i64 = sqlx::query_scalar(
                "select count(*) from accounts \
                 where id <> $1 and role = 'admin' and status = 'active'",
            )
            .bind(account.id)
            .fetch_one(&mut *tx)
            .await
            .map_err(backend)?;
            if others == 0 {
                return Err(RepoError::Invalid(
                    "cannot demote or suspend the last active admin".to_string(),
                ));
            }
        }
        sqlx::query(
            "update accounts set handle = $3, display_name = $4, kind = $5, role = $6, \
             status = $7, email = $8, password_hash = $9, version = $10, updated_at = $11 \
             where id = $1 and version = $2",
        )
        .bind(account.id)
        .bind(expected_version as i32)
        .bind(&account.handle)
        .bind(&account.display_name)
        .bind(account.kind.as_str())
        .bind(account.role.as_str())
        .bind(account.status.as_str())
        .bind(&account.email)
        .bind(&account.password_hash)
        .bind(account.version as i32)
        .bind(account.updated_at)
        .execute(&mut *tx)
        .await
        .map_err(map_write_error)?;
        append_account_events(&mut tx, events).await?;
        tx.commit().await.map_err(map_write_error)?;
        Ok(())
    }

    async fn insert_first_admin(
        &self,
        account: &Account,
        events: &[DomainEvent],
    ) -> Result<(), RepoError> {
        let mut tx = self.pool.begin().await.map_err(backend)?;
        lock_account_invariants(&mut tx).await?;
        let existing: i64 = sqlx::query_scalar("select count(*) from accounts")
            .fetch_one(&mut *tx)
            .await
            .map_err(backend)?;
        if existing > 0 {
            return Err(RepoError::Duplicate(
                "setup is already complete".to_string(),
            ));
        }
        insert_account_row(&mut *tx, account).await?;
        append_account_events(&mut tx, events).await?;
        tx.commit().await.map_err(map_write_error)?;
        Ok(())
    }

    async fn get(&self, id: Uuid) -> Result<Option<Account>, RepoError> {
        let row = sqlx::query_as::<_, AccountRow>(
            "select id, handle, display_name, kind, role, status, email, password_hash, \
             version, created_at, updated_at from accounts where id = $1",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await
        .map_err(backend)?;
        row.map(account_from_row).transpose()
    }

    async fn get_by_handle(&self, handle: &str) -> Result<Option<Account>, RepoError> {
        let row = sqlx::query_as::<_, AccountRow>(
            "select id, handle, display_name, kind, role, status, email, password_hash, \
             version, created_at, updated_at from accounts where handle = lower(trim($1))",
        )
        .bind(handle)
        .fetch_optional(&self.pool)
        .await
        .map_err(backend)?;
        row.map(account_from_row).transpose()
    }

    async fn get_many(&self, ids: &[Uuid]) -> Result<Vec<Account>, RepoError> {
        let rows = sqlx::query_as::<_, AccountRow>(
            "select id, handle, display_name, kind, role, status, email, password_hash, \
             version, created_at, updated_at from accounts where id = any($1)",
        )
        .bind(ids)
        .fetch_all(&self.pool)
        .await
        .map_err(backend)?;
        rows.into_iter().map(account_from_row).collect()
    }

    async fn list(&self, filter: AccountFilter) -> Result<Vec<Account>, RepoError> {
        let kind = filter.kind.map(|kind| kind.as_str().to_string());
        let status = filter.status.map(|status| status.as_str().to_string());
        let rows = sqlx::query_as::<_, AccountRow>(
            "select id, handle, display_name, kind, role, status, email, password_hash, \
             version, created_at, updated_at from accounts \
             where ($1::text is null or kind = $1) \
             and ($2::text is null or status = $2) \
             and ($3::text is null or strpos(lower(handle || ' ' || display_name), lower($3)) > 0) \
             order by handle",
        )
        .bind(kind)
        .bind(status)
        .bind(filter.text)
        .fetch_all(&self.pool)
        .await
        .map_err(backend)?;
        rows.into_iter().map(account_from_row).collect()
    }
}

/// Insert one `accounts` row through `executor` - the pool, or a transaction that has to
/// write the account together with rows in other tables.
pub(crate) async fn insert_account_row<'e, E>(
    executor: E,
    account: &Account,
) -> Result<(), RepoError>
where
    E: sqlx::Executor<'e, Database = sqlx::Postgres>,
{
    sqlx::query(
        "insert into accounts \
         (id, handle, display_name, kind, role, status, email, password_hash, version, \
          created_at, updated_at) \
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
    )
    .bind(account.id)
    .bind(&account.handle)
    .bind(&account.display_name)
    .bind(account.kind.as_str())
    .bind(account.role.as_str())
    .bind(account.status.as_str())
    .bind(&account.email)
    .bind(&account.password_hash)
    .bind(account.version as i32)
    .bind(account.created_at)
    .bind(account.updated_at)
    .execute(executor)
    .await
    .map_err(map_write_error)?;
    Ok(())
}

/// Append the events of an account write in the write's own transaction.
///
/// Account events are not project-scoped (`events.project_id` stays null), so this cannot use
/// the task helper, which takes a project to key the row by.
async fn append_account_events(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    events: &[DomainEvent],
) -> Result<(), RepoError> {
    for event in events {
        let kind = crate::enum_text(&event.kind)?;
        let actor = serde_json::to_value(&event.actor)
            .map_err(|error| RepoError::Backend(error.to_string()))?;
        sqlx::query(
            "insert into events (id, project_id, aggregate_id, kind, actor, payload, occurred_at) \
             values ($1, null, $2, $3, $4, $5, $6)",
        )
        .bind(event.id)
        .bind(event.aggregate_id)
        .bind(kind)
        .bind(actor)
        .bind(&event.payload)
        .bind(event.occurred_at)
        .execute(&mut **tx)
        .await
        .map_err(map_write_error)?;
    }
    Ok(())
}

/// Serialize the account writes that have to look at the whole table.
///
/// `insert_first_admin` asks "is the table empty" and `save_keeping_an_active_admin` asks
/// "is another active administrator left"; both then write. A transaction-scoped advisory
/// lock makes those two pairs of read-and-write one step, so two requests that arrive
/// together cannot both answer the question from the same snapshot.
async fn lock_account_invariants(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
) -> Result<(), RepoError> {
    sqlx::query("select pg_advisory_xact_lock(hashtext('fornax.accounts.invariants'))")
        .execute(&mut **tx)
        .await
        .map_err(backend)?;
    Ok(())
}

/// The row of one account, in the order of the `select` list above: `id`, `handle`,
/// `display_name`, `kind`, `role`, `status`, `email`, `password_hash`, `version`,
/// `created_at`, `updated_at`.
///
/// `kind`, `role` and `status` are the text projections the schema stores; `account_from_row`
/// parses them, so this tuple is not a `sqlx::FromRow` of the `Account` aggregate.
type AccountRow = (
    Uuid,
    String,
    String,
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    i32,
    OffsetDateTime,
    OffsetDateTime,
);

/// `accounts.version` is an `i32` column while `Account::version` is a `u32`.
///
/// A negative value is not representable in the domain and can only come from a migration or a
/// manual edit; it is clamped to 0 rather than cast, so a read and a version comparison answer
/// the same value instead of `u32::MAX` for `-1` (which `expected_version` could never match).
fn version_from_i32(version: i32) -> u32 {
    version.max(0) as u32
}

fn account_from_row(row: AccountRow) -> Result<Account, RepoError> {
    let (
        id,
        handle,
        display_name,
        kind,
        role,
        status,
        email,
        password_hash,
        version,
        created_at,
        updated_at,
    ) = row;
    Ok(Account {
        id,
        handle,
        display_name,
        kind: parse_account_kind(&kind)?,
        role: parse_account_role(&role)?,
        status: parse_account_status(&status)?,
        email,
        password_hash,
        version: version_from_i32(version),
        created_at,
        updated_at,
    })
}
