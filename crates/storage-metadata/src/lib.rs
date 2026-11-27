//! # Jafari Storage Metadata
//!
//! Implementations of [`storage_core::ports::MetadataStore`].
//!
//! * [`SqliteMetadataStore`] — standalone mode. WAL journal, one serialized
//!   writer connection (the "controlled write queue") and a pool of concurrent
//!   readers.
//! * PostgreSQL — distributed mode (planned; the schema and the trait are
//!   designed to port 1:1).
//!
//! The trait itself lives in `storage-core` (ports & adapters) so that this
//! crate depends on the core and never the reverse.

mod sqlite;

pub use sqlite::{SqliteConfig, SqliteMetadataStore, SqliteSync};
