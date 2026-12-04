//! `AccountRepository`: account rows and the enum projections they store as text.

use crate::{
    PostgresStore, backend, map_write_error, parse_account_kind, parse_account_role,
    parse_account_status,
};
use async_trait::async_trait;
use foundry_app::{AccountFilter, AccountRepository, RepoError};
use foundry_domain::Account;
use time::OffsetDateTime;
use uuid::Uuid;

#[async_trait]
impl AccountRepository for PostgresStore {
    async fn insert(&self, account: &Account) -> Result<(), RepoError> {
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
        .execute(&self.pool)
        .await
        .map_err(map_write_error)?;
        Ok(())
    }

    async fn save(&self, account: &Account, expected_version: u32) -> Result<(), RepoError> {
        let result = sqlx::query(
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
        .execute(&self.pool)
        .await
        .map_err(map_write_error)?;
        if result.rows_affected() == 0 {
            return Err(PostgresStore::cas_error(
                &self.pool,
                "accounts",
                account.id,
                expected_version,
            )
            .await);
        }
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
        row.map(AccountRow::into_account).transpose()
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
        row.map(AccountRow::into_account).transpose()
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
        rows.into_iter().map(AccountRow::into_account).collect()
    }
}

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

trait IntoAccount {
    fn into_account(self) -> Result<Account, RepoError>;
}

impl IntoAccount for AccountRow {
    fn into_account(self) -> Result<Account, RepoError> {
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
        ) = self;
        Ok(Account {
            id,
            handle,
            display_name,
            kind: parse_account_kind(&kind)?,
            role: parse_account_role(&role)?,
            status: parse_account_status(&status)?,
            email,
            password_hash,
            version: version.max(0) as u32,
            created_at,
            updated_at,
        })
    }
}
