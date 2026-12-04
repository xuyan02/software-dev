//! `SessionRepository`: the login sessions a token resolves to.

use crate::{PostgresStore, backend, map_write_error};
use async_trait::async_trait;
use foundry_app::{RepoError, SessionRepository};
use foundry_domain::Session;
use time::OffsetDateTime;
use uuid::Uuid;

#[async_trait]
impl SessionRepository for PostgresStore {
    async fn insert(&self, session: &Session) -> Result<(), RepoError> {
        sqlx::query(
            "insert into sessions (id, account_id, token_hash, created_at, expires_at, revoked_at) \
             values ($1, $2, $3, $4, $5, $6)",
        )
        .bind(session.id)
        .bind(session.account_id)
        .bind(&session.token_hash)
        .bind(session.created_at)
        .bind(session.expires_at)
        .bind(session.revoked_at)
        .execute(&self.pool)
        .await
        .map_err(map_write_error)?;
        Ok(())
    }

    async fn get_by_token_hash(&self, token_hash: &str) -> Result<Option<Session>, RepoError> {
        let row: Option<(
            Uuid,
            Uuid,
            String,
            OffsetDateTime,
            OffsetDateTime,
            Option<OffsetDateTime>,
        )> = sqlx::query_as(
            "select id, account_id, token_hash, created_at, expires_at, revoked_at \
                 from sessions where token_hash = $1",
        )
        .bind(token_hash)
        .fetch_optional(&self.pool)
        .await
        .map_err(backend)?;
        Ok(row.map(
            |(id, account_id, token_hash, created_at, expires_at, revoked_at)| Session {
                id,
                account_id,
                token_hash,
                created_at,
                expires_at,
                revoked_at,
            },
        ))
    }

    async fn save(&self, session: &Session) -> Result<(), RepoError> {
        let result =
            sqlx::query("update sessions set expires_at = $2, revoked_at = $3 where id = $1")
                .bind(session.id)
                .bind(session.expires_at)
                .bind(session.revoked_at)
                .execute(&self.pool)
                .await
                .map_err(backend)?;
        if result.rows_affected() == 0 {
            return Err(RepoError::NotFound);
        }
        Ok(())
    }
}
