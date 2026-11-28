//! Stage 5 configuration: cluster, Smart Cache, search, Portable Objects.

use std::collections::{BTreeMap, HashMap};
use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};
use storage_cluster::erasure::{ErasureSettings, Policy};

use super::{Secret, TlsConfig};

/// This node's identity and, with `enabled`, membership of a cluster of
/// nodes sharing a PostgreSQL metadata store.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ClusterConfig {
    pub enabled: bool,
    /// Stable id of this node (also used standalone, in the placement
    /// registry). Set it before the first start; do not change it later.
    pub node_id: String,
    /// Failure domain (rack, room, availability zone).
    pub zone: String,
    /// Residency label of where this node stores data (`kz`, `eu`, …).
    pub jurisdiction: String,
    /// Relative share of new copies (e.g. proportional to capacity).
    pub weight: u32,
    /// Internal API listener (cluster mode).
    pub listen: String,
    /// URL other nodes reach the internal API at, e.g. `http://10.0.0.5:9100`.
    pub advertise_url: String,
    /// Shared secret authenticating nodes to each other (32+ characters).
    pub secret: Option<Secret>,
    /// Native TLS for the internal listener.
    pub tls: TlsConfig,
    /// Extra CA certificate (PEM) trusted for other nodes' internal API.
    pub ca_file: Option<PathBuf>,
    /// Copies of every blob across nodes.
    pub replicas: usize,
    /// Copies that must exist before a write is acknowledged (1 = only the
    /// local one; replicas follow within a replication pass).
    pub write_quorum: usize,
    pub heartbeat_secs: u64,
    /// A node without a heartbeat for this long is considered down.
    pub node_timeout_secs: u64,
    pub replication_interval_secs: u64,
    /// Blobs examined per replication pass.
    pub replication_batch: u32,
    /// Bytes copied per replication pass at most.
    pub replication_bytes_per_pass: u64,
    /// How often local copies are verified (cluster mode replaces the
    /// standalone scrubber with per-copy verification and self-healing).
    pub verify_interval_secs: u64,
    pub verify_batch: u32,
    /// Re-verify a copy after this long.
    pub verify_max_age_hours: u64,
    pub orphan_sweep_hours: u64,
    /// Files younger than this are never treated as orphans.
    pub orphan_grace_secs: u64,
    /// Durability policy of storage classes not in `storage_classes`:
    /// `replicas` or `ec:K+M`.
    pub durability: String,
    /// Durability policy per S3 storage class.
    pub storage_classes: BTreeMap<String, String>,
    /// Blobs smaller than this (stored bytes) stay replicated.
    pub erasure_min_bytes: u64,
    /// Bytes per erasure-coding cell, in KiB.
    pub erasure_cell_kib: u32,
    /// Shards beyond K written before an erasure-coded write is
    /// acknowledged (capped at M).
    pub erasure_write_extra: u16,
    /// How often existing blobs are checked against the durability policy
    /// of their storage classes and transcoded (0 = never).
    pub transcode_interval_secs: u64,
    /// Count blobs whose layout differs from their policy, change none
    /// (a dry run; the counts are on `GET /admin/v1/cluster/transcoding`).
    pub transcode_paused: bool,
    /// Blobs examined per transcoding pass.
    pub transcode_batch: u32,
    /// Shard and copy bytes one transcoding pass may write.
    pub transcode_bytes_per_pass: u64,
}

impl ClusterConfig {
    /// The durability policies, validated.
    pub fn erasure_settings(&self) -> anyhow::Result<ErasureSettings> {
        let parse = |raw: &str| Policy::parse(raw, self.replicas).map_err(anyhow::Error::msg);
        let mut classes = HashMap::new();
        for (class, policy) in &self.storage_classes {
            if class.is_empty()
                || class.len() > 64
                || !class.bytes().all(|b| b.is_ascii_uppercase() || b == b'_')
            {
                bail!("cluster.storage_classes: invalid storage class {class:?}");
            }
            classes.insert(
                class.clone(),
                parse(policy).with_context(|| format!("cluster.storage_classes.{class}"))?,
            );
        }
        if !(4..=4096).contains(&self.erasure_cell_kib) {
            bail!("cluster.erasure_cell_kib must be between 4 and 4096");
        }
        Ok(ErasureSettings {
            default: parse(&self.durability).context("cluster.durability")?,
            classes,
            min_bytes: self.erasure_min_bytes,
            cell_size: self.erasure_cell_kib * 1024,
            write_extra: self.erasure_write_extra,
        })
    }
}

impl Default for ClusterConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            node_id: "node-1".into(),
            zone: "default".into(),
            jurisdiction: "local".into(),
            weight: 100,
            listen: "0.0.0.0:9100".into(),
            advertise_url: String::new(),
            secret: None,
            tls: TlsConfig::default(),
            ca_file: None,
            replicas: 2,
            write_quorum: 1,
            heartbeat_secs: 5,
            node_timeout_secs: 30,
            replication_interval_secs: 60,
            replication_batch: 1000,
            replication_bytes_per_pass: 1024 * 1024 * 1024,
            verify_interval_secs: 300,
            verify_batch: 200,
            verify_max_age_hours: 168,
            orphan_sweep_hours: 6,
            orphan_grace_secs: 3600,
            durability: "replicas".into(),
            storage_classes: BTreeMap::new(),
            erasure_min_bytes: 1024 * 1024,
            erasure_cell_kib: 256,
            erasure_write_extra: 1,
            transcode_interval_secs: 300,
            transcode_paused: false,
            transcode_batch: 500,
            transcode_bytes_per_pass: 1024 * 1024 * 1024,
        }
    }
}

/// Smart Cache sizes.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CacheConfig {
    /// L1 (memory) budget; 0 disables L1.
    pub l1_bytes: u64,
    /// Largest blob kept in L1.
    pub l1_max_item_bytes: u64,
    /// L2 (disk) budget for copies of remote blobs.
    pub l2_bytes: u64,
    /// Defaults to `<data_dir>/cache`.
    pub l2_dir: Option<PathBuf>,
    /// Remote blobs up to this size are read through L2.
    pub l2_max_item_bytes: u64,
}

impl Default for CacheConfig {
    fn default() -> Self {
        Self {
            l1_bytes: 64 * 1024 * 1024,
            l1_max_item_bytes: 256 * 1024,
            l2_bytes: 10 * 1024 * 1024 * 1024,
            l2_dir: None,
            l2_max_item_bytes: 64 * 1024 * 1024,
        }
    }
}

/// Search (§20).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SearchSection {
    pub enabled: bool,
    /// `hashing` (built in), `http` (a local embedding server with an
    /// OpenAI-compatible `/v1/embeddings`: Ollama, TEI, llama.cpp, vLLM) or
    /// `none` (full-text only).
    pub embedder: String,
    /// Dimensions of the hashing embedder.
    pub dims: usize,
    /// `http://127.0.0.1:11434/v1/embeddings`
    pub http_url: String,
    pub http_model: String,
    pub http_api_key: Option<Secret>,
    pub http_timeout_secs: u64,
    /// Text content is read from objects up to this size.
    pub max_content_bytes: u64,
    /// Index existing objects at start-up (skips unchanged entries).
    pub reindex_on_start: bool,
    /// Approximate nearest-neighbour graphs for large vector sets.
    pub ann: AnnSection,
}

/// HNSW graphs for semantic search (`[search.ann]`). They live in memory
/// and are rebuilt from the stored vectors at start-up.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AnnSection {
    pub enabled: bool,
    /// A tenant's graph is built from this many vectors, and a query uses
    /// it when its buckets hold at least this many (exact search below).
    pub threshold: u64,
    /// Memory for all graphs together (including one being rebuilt).
    pub max_bytes: u64,
    /// Links per node (layer 0 keeps twice as many).
    pub m: usize,
    pub ef_construction: usize,
    pub ef_search: usize,
    /// Full rebuild period (purges deletions no query has come across).
    pub rebuild_interval_secs: u64,
}

impl Default for AnnSection {
    fn default() -> Self {
        let core = storage_core::ann::AnnConfig::default();
        Self {
            enabled: true,
            threshold: core.threshold,
            max_bytes: core.max_bytes,
            m: core.m,
            ef_construction: core.ef_construction,
            ef_search: core.ef_search,
            rebuild_interval_secs: core.rebuild_interval.as_secs(),
        }
    }
}

impl AnnSection {
    pub fn to_core(&self) -> storage_core::ann::AnnConfig {
        storage_core::ann::AnnConfig {
            threshold: self.threshold,
            max_bytes: self.max_bytes,
            m: self.m,
            ef_construction: self.ef_construction,
            ef_search: self.ef_search,
            rebuild_interval: std::time::Duration::from_secs(self.rebuild_interval_secs),
            ..storage_core::ann::AnnConfig::default()
        }
    }
}

impl Default for SearchSection {
    fn default() -> Self {
        Self {
            enabled: true,
            embedder: "hashing".into(),
            dims: 384,
            http_url: "http://127.0.0.1:11434/v1/embeddings".into(),
            http_model: "nomic-embed-text".into(),
            http_api_key: None,
            http_timeout_secs: 30,
            max_content_bytes: 1024 * 1024,
            reindex_on_start: true,
            ann: AnnSection::default(),
        }
    }
}

/// Portable Objects workers.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PortableConfig {
    pub migration_interval_secs: u64,
    /// Wall time one migration pass may take.
    pub migration_budget_secs: u64,
    /// Remove backend objects no copy record accounts for (0 = never).
    pub backend_sweep_hours: u64,
    /// How often queued tier moves (data of objects in storage classes
    /// kept on a backend) are worked on (0 = never).
    pub tiering_interval_secs: u64,
    /// Queued tier moves looked at per pass.
    pub tiering_batch: u32,
    /// Bytes one tiering pass may copy before it yields.
    pub tiering_bytes_per_pass: u64,
}

impl Default for PortableConfig {
    fn default() -> Self {
        Self {
            migration_interval_secs: 10,
            migration_budget_secs: 30,
            backend_sweep_hours: 24,
            tiering_interval_secs: 60,
            tiering_batch: 200,
            tiering_bytes_per_pass: 1024 * 1024 * 1024,
        }
    }
}

/// S3 RestoreObject: archive behaviour per class and the restore worker.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RestoreConfig {
    /// Archive classes (`GLACIER`, `DEEP_ARCHIVE`) whose objects can be
    /// read only while a RestoreObject restore is valid, as in Amazon S3.
    /// Empty (default): every class reads instantly and restores complete
    /// at once.
    pub required_classes: Vec<String>,
    /// How often running restores are worked on and expired ones cleaned
    /// up (0 = never).
    pub interval_secs: u64,
    /// Restores looked at (and expired ones cleaned up) per pass.
    pub batch: u32,
    /// Bytes one pass may recall from backends before it yields.
    pub bytes_per_pass: u64,
}

impl Default for RestoreConfig {
    fn default() -> Self {
        Self {
            required_classes: Vec::new(),
            interval_secs: 60,
            batch: 100,
            bytes_per_pass: 1024 * 1024 * 1024,
        }
    }
}

/// Every storage class Jafari knows, local: classes stay labels until an
/// operator points them at a backend.
pub(super) fn default_storage_classes() -> std::collections::BTreeMap<String, String> {
    storage_core::storage_class::KNOWN
        .iter()
        .filter(|c| c.name != storage_core::storage_class::STANDARD)
        .map(|c| (c.name.to_owned(), "local".to_owned()))
        .collect()
}

impl super::Config {
    /// The configured storage classes (validated by `Config::validate`).
    pub fn storage_classes(&self) -> anyhow::Result<storage_core::storage_class::StorageClasses> {
        storage_core::storage_class::StorageClasses::from_config(
            self.storage_classes
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str())),
        )
        .map_err(|e| anyhow::anyhow!("storage_classes: {e}"))?
        .with_restore_required(self.restore.required_classes.iter().map(String::as_str))
        .map_err(|e| anyhow::anyhow!("restore.required_classes: {e}"))
    }
}

pub(super) fn validate(config: &super::Config) -> anyhow::Result<()> {
    let classes = config.storage_classes()?;
    let c = &config.cluster;
    // A durability policy for a class nobody may write in would be dead
    // configuration (usually a typo or a class turned "off" later).
    for class in c.storage_classes.keys() {
        if !classes.accepts(class) {
            bail!(
                "cluster.storage_classes.{class}: the class is not accepted by [storage_classes] \
                 (unknown or \"off\")"
            );
        }
    }
    if !storage_cluster::residency::valid_label(&c.jurisdiction) {
        bail!("cluster.jurisdiction must be 1-32 of [a-z0-9-]");
    }
    if c.node_id.is_empty()
        || c.node_id.len() > 64
        || !c
            .node_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
    {
        bail!("cluster.node_id must be 1-64 of [A-Za-z0-9._-]");
    }
    if c.weight == 0 {
        bail!("cluster.weight must be positive");
    }
    if c.enabled {
        if config.metadata.backend != "postgres" {
            bail!("cluster.enabled needs metadata.backend = \"postgres\" (shared by every node)");
        }
        c.listen
            .parse::<SocketAddr>()
            .with_context(|| format!("cluster.listen '{}' is not a socket address", c.listen))?;
        if !(c.advertise_url.starts_with("http://") || c.advertise_url.starts_with("https://")) {
            bail!("cluster.advertise_url must be the http(s) URL other nodes reach this node at");
        }
        if c.secret.as_ref().is_none_or(|s| s.expose().len() < 32) {
            bail!("cluster.secret must be set (at least 32 characters)");
        }
        if c.replicas == 0 || c.write_quorum == 0 || c.write_quorum > c.replicas {
            bail!("cluster: 1 <= write_quorum <= replicas");
        }
        if config.encryption.enabled && config.encryption.provider == "local" {
            tracing::warn!(
                "cluster with encryption.provider = local: every node needs the same master key \
                 and keys/kek directory; prefer provider = vault, aws or gcp"
            );
        }
    }
    let erasure = c.erasure_settings()?;
    if !c.enabled
        && std::iter::once(&erasure.default)
            .chain(erasure.classes.values())
            .any(|p| *p != Policy::Replicas)
    {
        tracing::warn!("erasure-coding policies only apply in a cluster (cluster.enabled = true)");
    }
    let s = &config.search;
    match s.embedder.as_str() {
        "none" | "hashing" => {}
        "http" => {
            if !(s.http_url.starts_with("http://") || s.http_url.starts_with("https://")) {
                bail!("search.http_url must be an http(s) URL");
            }
        }
        other => bail!("search.embedder '{other}' is not one of none, hashing, http"),
    }
    if !(16..=4096).contains(&s.dims) {
        bail!("search.dims must be between 16 and 4096");
    }
    let a = &s.ann;
    if !(1..=100_000).contains(&a.threshold) {
        // Below the threshold queries are scored exactly over every vector
        // of their buckets, so it also bounds the work of an exact query.
        bail!("search.ann.threshold must be between 1 and 100000");
    }
    if !(4..=64).contains(&a.m) {
        bail!("search.ann.m must be between 4 and 64");
    }
    if !(a.m..=2000).contains(&a.ef_construction) || !(10..=2000).contains(&a.ef_search) {
        bail!("search.ann: m <= ef_construction <= 2000 and 10 <= ef_search <= 2000");
    }
    if a.rebuild_interval_secs < 60 {
        bail!("search.ann.rebuild_interval_secs must be at least 60");
    }
    Ok(())
}
