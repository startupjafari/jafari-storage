//! Domain events and the transactional outbox contract.
//!
//! Events are written to the `outbox_events` table **in the same transaction**
//! as the metadata change that produced them, so an event can never be lost
//! between "metadata committed" and "background job scheduled". A dispatcher
//! later delivers them to subscribers (intent engine, indexers, webhooks, …).
//! Delivery is at-least-once, so subscribers must be idempotent.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::errors::Result;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "PascalCase")]
pub enum StorageEvent {
    BucketCreated {
        tenant_id: String,
        bucket: String,
    },
    BucketDeleted {
        tenant_id: String,
        bucket: String,
    },
    ObjectCreated {
        tenant_id: String,
        bucket: String,
        key: String,
        object_id: String,
        version_id: String,
        size: u64,
        etag: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        intent: Option<String>,
    },
    ObjectDeleted {
        tenant_id: String,
        bucket: String,
        key: String,
        version_id: String,
    },
    DeleteMarkerCreated {
        tenant_id: String,
        bucket: String,
        key: String,
        version_id: String,
    },
}

impl StorageEvent {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::BucketCreated { .. } => "BucketCreated",
            Self::BucketDeleted { .. } => "BucketDeleted",
            Self::ObjectCreated { .. } => "ObjectCreated",
            Self::ObjectDeleted { .. } => "ObjectDeleted",
            Self::DeleteMarkerCreated { .. } => "DeleteMarkerCreated",
        }
    }
}

/// An event as persisted in the outbox.
#[derive(Debug, Clone)]
pub struct OutboxEvent {
    pub id: i64,
    pub event: StorageEvent,
    pub created_at: DateTime<Utc>,
    pub attempts: u32,
}

/// A consumer of outbox events. Must be idempotent: an event may be delivered
/// more than once after a crash.
#[async_trait]
pub trait EventSubscriber: Send + Sync {
    fn name(&self) -> &'static str;
    async fn handle(&self, event: &OutboxEvent) -> Result<()>;
}

/// Subscriber that records events in the structured log (useful default and
/// a reference implementation).
pub struct LoggingSubscriber;

#[async_trait]
impl EventSubscriber for LoggingSubscriber {
    fn name(&self) -> &'static str {
        "log"
    }

    async fn handle(&self, event: &OutboxEvent) -> Result<()> {
        tracing::debug!(
            event_id = event.id,
            kind = event.event.kind(),
            "storage event"
        );
        Ok(())
    }
}
