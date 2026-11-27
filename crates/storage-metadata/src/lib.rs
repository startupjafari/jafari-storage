//! # Jafari Storage Metadata
//!
//! Implementations of [`storage_core::ports::MetadataStore`].
//!
//! * [`SqliteMetadataStore`] — standalone mode. WAL journal, one serialized
//!   writer connection (the "controlled write queue") and a pool of concurrent
//!   readers.
//! * [`PgMetadataStore`] — PostgreSQL, for several nodes sharing one
//!   database. Same contract and schema (migrations are paired one-to-one);
//!   writes are `SERIALIZABLE` transactions retried on conflicts.
//!
//! The trait itself lives in `storage-core` (ports & adapters) so that this
//! crate depends on the core and never the reverse.

mod postgres;
mod sqlite;

pub use postgres::{PgConfig, PgMetadataStore};
pub use sqlite::{SqliteConfig, SqliteMetadataStore, SqliteSync};

#[cfg(test)]
mod contract_tests;
