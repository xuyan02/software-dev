//! `EventSink`: the append-only `events` table.

use crate::enum_text;
use async_trait::async_trait;
use foundry_app::{EventError, EventSink};
use foundry_domain::DomainEvent;
use sqlx::postgres::PgPool;

/// Append-only event sink. Events are the durable record of accepted inputs
/// and effects; nothing consumes them beyond reads.
#[derive(Clone)]
pub struct PostgresEventSink {
    pool: PgPool,
}

impl PostgresEventSink {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl EventSink for PostgresEventSink {
    async fn publish(&self, events: &[DomainEvent]) -> Result<(), EventError> {
        if events.is_empty() {
            return Ok(());
        }
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|error| EventError::Backend(error.to_string()))?;
        for event in events {
            let kind =
                enum_text(&event.kind).map_err(|error| EventError::Backend(error.to_string()))?;
            let actor = serde_json::to_value(&event.actor)
                .map_err(|error| EventError::Backend(error.to_string()))?;
            sqlx::query(
                "insert into events \
                 (id, project_id, aggregate_id, kind, actor, payload, occurred_at) \
                 values ($1, null, $2, $3, $4, $5, $6)",
            )
            .bind(event.id)
            .bind(event.aggregate_id)
            .bind(kind)
            .bind(actor)
            .bind(&event.payload)
            .bind(event.occurred_at)
            .execute(&mut *tx)
            .await
            .map_err(|error| EventError::Backend(error.to_string()))?;
        }
        tx.commit()
            .await
            .map_err(|error| EventError::Backend(error.to_string()))?;
        Ok(())
    }
}
