//! `InMemoryEventSink`: the published domain events, in the order they were published.

use foundry_app::{EventError, EventSink};
use foundry_domain::DomainEvent;
use std::sync::RwLock;

#[derive(Default)]
pub struct InMemoryEventSink {
    events: RwLock<Vec<DomainEvent>>,
}

impl InMemoryEventSink {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn events(&self) -> Vec<DomainEvent> {
        self.events.read().expect("lock poisoned").clone()
    }
}

#[async_trait::async_trait]
impl EventSink for InMemoryEventSink {
    async fn publish(&self, events: &[DomainEvent]) -> Result<(), EventError> {
        self.events
            .write()
            .expect("lock poisoned")
            .extend_from_slice(events);
        Ok(())
    }
}
