//! # Jafari Storage Engine
//!
//! A local file-system implementation of [`storage_core::ports::BlobStore`].
//!
//! ## On-disk layout
//!
//! ```text
//! <root>/
//! ├── blobs/ab/cd/abcd…   immutable placed blobs, sharded by id (65 536 dirs max)
//! ├── staging/<id>.tmp    in-flight writes (wiped on start-up recovery)
//! ├── shards/ab/cd/<id>.<n>  shards of erasure-coded blobs (see [`shards`])
//! └── quarantine/         blobs and shards that failed verification
//! ```
//!
//! User-controlled strings (bucket names, object keys) **never** reach the
//! file system: paths are derived only from validated random blob ids, which
//! rules out path traversal and name collisions by construction.
//!
//! ## Durability
//!
//! In [`Durability::Strict`] mode a write is acknowledged only after the file
//! contents *and* the directory entry created by the atomic rename have been
//! flushed (`fsync`). [`Durability::Relaxed`] skips the flushes and trades
//! crash safety of the last writes for throughput.

pub mod files;
mod layout;
mod reader;
mod store;
mod writer;

pub mod framed;
pub mod shards;
pub use layout::Layout;
pub use store::{Durability, FsBlobStore, FsBlobStoreConfig};
