//! # Jafari Storage Core
//!
//! The domain heart of Jafari Storage. This crate owns:
//!
//! * the **domain model** (tenants, buckets, objects, versions, blobs, uploads),
//! * the **invariants** (naming rules, size limits, versioning semantics),
//! * the **ports** — [`ports::MetadataStore`] and [`ports::BlobStore`] — that
//!   storage adapters implement,
//! * the **services** ([`StorageCore`]) that orchestrate a durable write/read
//!   path on top of those ports.
//!
//! The crate performs no I/O of its own. Physical storage lives in
//! `storage-engine`, metadata persistence in `storage-metadata`, and protocol
//! handling (S3, JTP) in the gateway crates. Dependencies always point
//! *towards* this crate, which keeps the crate graph acyclic.

pub mod admin_users;
pub mod ann;
pub mod audit;
pub mod bucket;
pub mod delivery;
pub mod encryption;
pub mod errors;
pub mod events;
pub mod governor;
pub mod graph;
pub mod integrity;
pub mod intent;
pub mod multipart;
pub mod object;
pub mod ports;
pub mod rbac;
pub mod reconcile;
pub mod restore;
pub mod search;
pub mod storage_class;
pub mod sts;
pub mod transfer;
pub mod types;

mod service;

pub use errors::{Result, StorageError};
pub use service::{CoreLimits, StorageCore};
