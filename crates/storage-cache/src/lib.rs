//! # Smart Cache
//!
//! Blobs are immutable, so a blob id is a perfect cache key: entries never
//! need invalidation, only eviction.
//!
//! * [`L1Cache`] keeps small, hot blobs (plaintext, whole) in memory:
//!   avatars, thumbnails, manifests' renditions. A blob is admitted on its
//!   second request within the admission window (a doorkeeper filters
//!   one-hit wonders), and the least recently used entries are evicted to
//!   stay within the byte budget.
//! * [`L2Cache`] keeps copies of *remote* blobs (on other cluster nodes or
//!   external backends) on local disk, in stored form (still compressed and
//!   encrypted), within a byte budget, least recently used first. Concurrent
//!   misses for one blob share a single fetch.
//!
//! Callers decide admission under load (the governor): a cache never
//! refuses to serve a hit.

mod l1;
mod l2;

pub use l1::{L1Cache, L1Config};
pub use l2::{L2Cache, L2Config, L2Entry};

/// Counters of one cache tier.
#[derive(Debug, Clone, Copy, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CacheStats {
    pub hits: u64,
    pub misses: u64,
    pub admissions: u64,
    pub evictions: u64,
    pub entries: u64,
    pub bytes: u64,
    pub capacity_bytes: u64,
}
