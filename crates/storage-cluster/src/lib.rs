//! # Placement: cluster, Portable Objects and the tiered blob store
//!
//! * [`placement`] — where copies should live (weighted rendezvous hashing
//!   spread across zones);
//! * [`tiered::TieredBlobStore`] — the blob store every node serves from:
//!   Smart Cache L1, the local disk, other nodes, external backends;
//! * [`server`] / [`client`] — the authenticated internal API between nodes;
//! * [`backends`] — the registry of external backends;
//! * [`erasure`] / [`ec`] — erasure coding: durability policies, stripe
//!   layout and codec; writing, reading and rebuilding shards;
//! * [`tiering`] — moving data to the backends of storage classes
//!   (lifecycle transitions);
//! * [`transcode`] — changing the layout of existing blobs when the
//!   durability policy of their storage classes changes;
//! * [`restore`] — restores of archived versions (S3 RestoreObject) and
//!   their expiry;
//! * [`workers`] — heartbeats, replication, rebalancing, self-healing,
//!   orphan sweeps and migrations.

pub mod auth;
pub mod backends;
pub mod client;
pub mod ec;
mod ec_workers;
pub mod erasure;
pub mod migrate;
pub mod placement;
pub mod residency;
pub mod restore;
pub mod server;
pub mod tiered;
pub mod tiering;
pub mod transcode;
pub mod view;
pub mod workers;

pub use backends::BackendRegistry;
pub use client::PeerClient;
pub use tiered::{TieredBlobStore, TieredConfig};
pub use view::{ClusterView, NodeIdentity};
