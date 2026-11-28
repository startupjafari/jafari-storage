//! Placement registry: cluster nodes, where every copy of a blob lives
//! (nodes and external backends), external backends, migrations, and
//! leases for work that only one node may do at a time.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::Serialize;

use crate::errors::Result;
use crate::types::{BlobId, BlobRecord, BucketId, TenantId};

/// Administrative state of a node (liveness is the heartbeat).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum NodeState {
    /// Holds and receives data.
    Active,
    /// Serves reads but receives no new copies; its data moves elsewhere.
    Draining,
    /// Left the cluster.
    Removed,
}

impl NodeState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Draining => "draining",
            Self::Removed => "removed",
        }
    }
    pub fn parse(raw: &str) -> Option<Self> {
        Some(match raw {
            "active" => Self::Active,
            "draining" => Self::Draining,
            "removed" => Self::Removed,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeInfo {
    pub id: String,
    /// Base URL of the node's internal (cluster) API.
    pub url: String,
    /// Failure domain; copies of a blob are spread across zones.
    pub zone: String,
    /// Residency label of the node's location (e.g. `kz`, `eu`).
    pub jurisdiction: String,
    /// Relative capacity share in placement.
    pub weight: u32,
    pub state: NodeState,
    pub capacity_total: Option<u64>,
    pub capacity_available: Option<u64>,
    pub version: String,
    pub started_at: DateTime<Utc>,
    pub heartbeat_at: DateTime<Utc>,
}

/// Where a copy lives: `node:<id>` or `backend:<id>`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(into = "String")]
pub enum Location {
    Node(String),
    Backend(String),
}

impl From<Location> for String {
    fn from(l: Location) -> String {
        l.to_string()
    }
}

impl std::fmt::Display for Location {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Node(id) => write!(f, "node:{id}"),
            Self::Backend(id) => write!(f, "backend:{id}"),
        }
    }
}

impl Location {
    pub fn parse(raw: &str) -> Option<Self> {
        if let Some(id) = raw.strip_prefix("node:") {
            return Some(Self::Node(id.to_owned()));
        }
        raw.strip_prefix("backend:")
            .map(|id| Self::Backend(id.to_owned()))
    }
    pub fn is_node(&self) -> bool {
        matches!(self, Self::Node(_))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LocationState {
    Ok,
    /// The copy failed verification (or vanished); it is not read and is
    /// replaced by the healer.
    Damaged,
}

impl LocationState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Damaged => "damaged",
        }
    }
    pub fn parse(raw: &str) -> Option<Self> {
        Some(match raw {
            "ok" => Self::Ok,
            "damaged" => Self::Damaged,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BlobLocation {
    pub blob_id: BlobId,
    pub location: Location,
    pub state: LocationState,
    pub verified_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

/// A blob with all its copies.
#[derive(Debug, Clone)]
pub struct LocatedBlob {
    pub blob: BlobRecord,
    pub locations: Vec<BlobLocation>,
}

/// How an erasure-coded blob is cut into shards: its stored bytes are
/// split into stripes of `data_shards × cell_size` bytes (the last one
/// zero-padded); every stripe adds `parity_shards` Reed–Solomon parity
/// cells. Shard `i` holds cell `i` of every stripe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ErasureLayout {
    pub data_shards: u16,
    pub parity_shards: u16,
    /// Bytes per cell (even).
    pub cell_size: u32,
    /// Length of the stored (framed or raw) bytes that were encoded.
    pub stored_size: u64,
}

impl ErasureLayout {
    pub fn total_shards(&self) -> u16 {
        self.data_shards + self.parity_shards
    }
    /// Stored bytes covered by one stripe.
    pub fn stripe_bytes(&self) -> u64 {
        u64::from(self.data_shards) * u64::from(self.cell_size)
    }
    pub fn stripes(&self) -> u64 {
        self.stored_size.div_ceil(self.stripe_bytes()).max(1)
    }
}

/// Where one shard of an erasure-coded blob lives (a shard can briefly
/// live on two nodes while it moves).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShardLocation {
    pub blob_id: BlobId,
    pub shard: u16,
    pub location: Location,
    pub state: LocationState,
    pub verified_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

/// An erasure-coded blob with its layout and every recorded shard.
#[derive(Debug, Clone)]
pub struct ErasureBlob {
    pub blob: BlobRecord,
    pub layout: ErasureLayout,
    pub shards: Vec<ShardLocation>,
}

/// What decides the durability layout a blob should have (the
/// transcoder's view of one blob).
#[derive(Debug, Clone)]
pub struct LayoutCandidate {
    pub blob: BlobRecord,
    /// Bytes as stored (after compression and encryption).
    pub stored_size: u64,
    /// The recorded erasure layout (`None`: full copies only).
    pub layout: Option<ErasureLayout>,
    /// Copies recorded on nodes, in any state.
    pub node_copies: u32,
    /// Distinct storage classes of the object versions and multipart
    /// uploads using the blob (an upload without a class is `STANDARD`),
    /// sorted.
    pub classes: Vec<String>,
    /// Renditions use it (they are written without a storage class).
    pub renditions: bool,
}

/// A shard due for verification at a location.
#[derive(Debug, Clone)]
pub struct ShardCandidate {
    pub blob: BlobRecord,
    pub layout: ErasureLayout,
    pub shard: u16,
}

/// Integrity facts of one object version's segments, aggregated in the
/// store so that a health passport costs a constant number of queries
/// however many segments the version has.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VersionHealthFacts {
    /// Distinct blobs the version's segments use.
    pub blobs: u64,
    /// Blobs the scrubber has not re-read since they were written.
    pub never_verified: u64,
    /// Oldest scrubber verification among the blobs that have one.
    pub oldest_verified: Option<DateTime<Utc>>,
    /// Fewest `ok` copies any of the blobs has (0 when no copy is recorded).
    pub min_ok_copies: u64,
    /// Most copies (in any state) any of the blobs has.
    pub max_copies: u64,
    /// Where the copies live, by location (bounded; ordered by location).
    pub locations: Vec<LocationHealth>,
}

/// The copies of one version's blobs at one location.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocationHealth {
    pub location: Location,
    /// Blobs of the version with a copy here.
    pub blobs: u64,
    /// Of those, copies marked damaged.
    pub damaged: u64,
    /// Copies here never verified in place.
    pub never_verified: u64,
    /// Oldest in-place verification among the copies that have one.
    pub oldest_verified: Option<DateTime<Utc>>,
}

/// Locations reported per version health query.
pub const MAX_HEALTH_LOCATIONS: u32 = 64;

/// Copies per location (for dashboards and draining).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocationUsage {
    pub location: String,
    pub blobs: u64,
    pub bytes: u64,
    pub damaged: u64,
}

/// An external backend (S3-compatible bucket).
#[derive(Debug, Clone)]
pub struct BackendRecord {
    pub id: String,
    pub name: String,
    /// `s3`, `r2`, `minio` or `jafari`.
    pub kind: String,
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    pub prefix: String,
    pub path_style: bool,
    pub access_key: String,
    /// Secret key sealed with the master key.
    pub sealed_secret: Vec<u8>,
    /// Residency label of where the backend stores data.
    pub jurisdiction: String,
    pub enabled: bool,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum MigrationMode {
    /// Copy to the target; the source copies stay.
    Copy,
    /// Copy to the target, then remove the copies on this cluster's nodes.
    Move,
    /// Bring copies back from backends to the nodes (and drop the
    /// backend copies).
    Recall,
}

impl MigrationMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Copy => "copy",
            Self::Move => "move",
            Self::Recall => "recall",
        }
    }
    pub fn parse(raw: &str) -> Option<Self> {
        Some(match raw {
            "copy" => Self::Copy,
            "move" => Self::Move,
            "recall" => Self::Recall,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum MigrationState {
    Running,
    Paused,
    Completed,
    Failed,
    RollingBack,
    RolledBack,
    Cancelled,
}

impl MigrationState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Paused => "paused",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::RollingBack => "rolling-back",
            Self::RolledBack => "rolled-back",
            Self::Cancelled => "cancelled",
        }
    }
    pub fn parse(raw: &str) -> Option<Self> {
        Some(match raw {
            "running" => Self::Running,
            "paused" => Self::Paused,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            "rolling-back" => Self::RollingBack,
            "rolled-back" => Self::RolledBack,
            "cancelled" => Self::Cancelled,
            _ => return None,
        })
    }
    /// The worker has something to do.
    pub fn is_active(self) -> bool {
        matches!(self, Self::Running | Self::RollingBack)
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MigrationRecord {
    pub id: String,
    pub tenant_id: TenantId,
    pub bucket_id: BucketId,
    pub bucket: String,
    pub prefix: String,
    /// Backend id (copy/move: destination; recall: source).
    pub backend_id: String,
    pub mode: MigrationMode,
    pub state: MigrationState,
    /// Last object-version sequence processed (resume point).
    pub cursor: i64,
    pub objects: u64,
    pub blobs: u64,
    pub bytes: u64,
    pub skipped: u64,
    pub error: Option<String>,
    pub created_by: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Progress to record after a batch (added to the counters).
#[derive(Debug, Clone, Default)]
pub struct MigrationProgress {
    pub cursor: i64,
    pub objects: u64,
    pub blobs: u64,
    pub bytes: u64,
    pub skipped: u64,
}

/// The blobs of one object version, in a migration batch.
#[derive(Debug, Clone)]
pub struct VersionBlobs {
    pub seq: i64,
    pub key: String,
    pub blobs: Vec<LocatedBlob>,
}

/// A lifecycle transition of one object version to a colder storage
/// class, decided by a lifecycle pass.
#[derive(Debug, Clone)]
pub struct TransitionVersion {
    pub bucket_id: BucketId,
    pub key: String,
    pub version_id: String,
    /// The class the decision was based on; the change is refused when
    /// the version is no longer in it.
    pub from_class: String,
    pub to_class: String,
    /// The new class keeps its data on an external tier: queue a tier move
    /// in the same transaction.
    pub tier_move: bool,
}

/// A queued move of an object version's data to the tier of its storage
/// class. Rows go with their version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TierMove {
    pub version_seq: i64,
    pub bucket_id: BucketId,
    pub key: String,
    pub version_id: String,
    /// The class whose tier the data goes to.
    pub storage_class: String,
    pub attempts: u32,
    pub last_error: Option<String>,
    pub not_before: DateTime<Utc>,
}

/// What uses a blob, for deciding whether its node copies may go.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BlobTierRefs {
    /// Distinct storage classes of the object versions using the blob.
    pub classes: Vec<String>,
    /// Renditions or multipart parts use it too.
    pub other: bool,
    /// A version using it has a restore (running, or completed and not
    /// yet cleaned up): its node copies are the restored data.
    pub restored: bool,
}

#[async_trait]
pub trait PlacementStore: Send + Sync + 'static {
    // ---- nodes ----------------------------------------------------------
    /// Insert or refresh a node's registration and liveness (its
    /// administrative state is kept, except that a removed node rejoining
    /// becomes active).
    async fn heartbeat_node(&self, node: &NodeInfo) -> Result<()>;
    async fn list_nodes(&self) -> Result<Vec<NodeInfo>>;
    async fn set_node_state(&self, id: &str, state: NodeState) -> Result<bool>;

    // ---- blobs and their copies -----------------------------------------
    async fn get_blob(&self, id: &BlobId) -> Result<Option<BlobRecord>>;
    /// Record (or refresh) a copy. The blob must exist.
    async fn put_location(
        &self,
        blob_id: &BlobId,
        location: &Location,
        state: LocationState,
    ) -> Result<()>;
    async fn remove_location(&self, blob_id: &BlobId, location: &Location) -> Result<bool>;
    async fn mark_location_verified(
        &self,
        blob_id: &BlobId,
        location: &Location,
        state: LocationState,
        at: DateTime<Utc>,
    ) -> Result<()>;
    async fn blob_locations(&self, blob_id: &BlobId) -> Result<Vec<BlobLocation>>;
    /// Give every pending or active blob that has no recorded copy a copy at
    /// `location` (blobs written before the placement registry existed).
    async fn adopt_unlocated_blobs(&self, location: &Location) -> Result<u64>;
    /// Active blobs (with their copies), ordered by id, after `after`.
    async fn located_blobs(&self, after: Option<&BlobId>, limit: u32) -> Result<Vec<LocatedBlob>>;
    /// Active blobs with a copy at `location`, least recently verified
    /// there first (never verified first).
    async fn verify_candidates(
        &self,
        location: &Location,
        verified_before: DateTime<Utc>,
        limit: u32,
    ) -> Result<Vec<LocatedBlob>>;
    async fn location_usage(&self) -> Result<Vec<LocationUsage>>;
    /// Integrity facts of a version's segments: blob verification and the
    /// copies at each location (at most [`MAX_HEALTH_LOCATIONS`]).
    async fn version_health(&self, version_seq: i64) -> Result<VersionHealthFacts>;
    /// Buckets whose versions, parts or renditions reference the blob.
    async fn blob_buckets(&self, blob_id: &BlobId) -> Result<Vec<BucketId>>;

    // ---- erasure-coded blobs ------------------------------------------------
    /// Record that the blob is erasure-coded with `layout` (before any of
    /// its shards). Idempotent for the same layout; a different layout for
    /// the same blob is refused. The blob must exist.
    async fn put_erasure_layout(&self, blob_id: &BlobId, layout: &ErasureLayout) -> Result<()>;
    async fn erasure_layout(&self, blob_id: &BlobId) -> Result<Option<ErasureLayout>>;
    /// Record (or refresh) shard `shard` at `location`. The layout must exist.
    async fn put_shard(
        &self,
        blob_id: &BlobId,
        shard: u16,
        location: &Location,
        state: LocationState,
    ) -> Result<()>;
    async fn remove_shard(&self, blob_id: &BlobId, shard: u16, location: &Location)
    -> Result<bool>;
    async fn mark_shard_verified(
        &self,
        blob_id: &BlobId,
        shard: u16,
        location: &Location,
        state: LocationState,
        at: DateTime<Utc>,
    ) -> Result<()>;
    /// Every recorded shard of the blob, by shard index then location.
    async fn blob_shards(&self, blob_id: &BlobId) -> Result<Vec<ShardLocation>>;
    /// Active erasure-coded blobs (with layout and shards), ordered by id,
    /// after `after`.
    async fn erasure_blobs(&self, after: Option<&BlobId>, limit: u32) -> Result<Vec<ErasureBlob>>;
    /// Shards of active blobs at `location` last verified before
    /// `verified_before`, never verified first.
    async fn shard_verify_candidates(
        &self,
        location: &Location,
        verified_before: DateTime<Utc>,
        limit: u32,
    ) -> Result<Vec<ShardCandidate>>;

    // ---- transcoding (layout changes of existing blobs) --------------------
    /// Active blobs ordered by id after `after`, with their layout, node
    /// copy count and the storage classes that use them.
    async fn layout_candidates(
        &self,
        after: Option<&BlobId>,
        limit: u32,
    ) -> Result<Vec<LayoutCandidate>>;
    /// Switch a blob that has full copies and shards to its shards, in one
    /// transaction: only when the blob is active, its recorded layout is
    /// `layout` and every shard index has a healthy record on a node, the
    /// node copy records are removed and returned (their files are the
    /// caller's to delete). `None`: refused, nothing changed.
    async fn switch_to_shards(
        &self,
        blob_id: &BlobId,
        layout: &ErasureLayout,
    ) -> Result<Option<Vec<Location>>>;
    /// Switch a blob that has shards and full copies to its copies, in one
    /// transaction: only when its recorded layout is `layout` and at least
    /// `min_copies` healthy copies are recorded on nodes, the layout and
    /// every shard record are removed and the shard records returned
    /// (their files are the caller's to delete). `None`: refused, nothing
    /// changed.
    async fn switch_to_copies(
        &self,
        blob_id: &BlobId,
        layout: &ErasureLayout,
        min_copies: u32,
    ) -> Result<Option<Vec<ShardLocation>>>;

    // ---- leases -----------------------------------------------------------
    /// Take or renew the named lease for `ttl`. True when `holder` holds it.
    async fn try_lease(&self, name: &str, holder: &str, ttl: std::time::Duration) -> Result<bool>;
    /// Give up the named lease if `holder` holds it (the row goes, so
    /// short-lived per-item leases do not accumulate). True when released.
    async fn release_lease(&self, name: &str, holder: &str) -> Result<bool>;

    // ---- backends ---------------------------------------------------------
    async fn insert_backend(&self, backend: &BackendRecord) -> Result<()>;
    async fn list_backends(&self) -> Result<Vec<BackendRecord>>;
    async fn get_backend(&self, id_or_name: &str) -> Result<Option<BackendRecord>>;
    async fn set_backend_enabled(&self, id: &str, enabled: bool) -> Result<bool>;
    /// Delete a backend that holds no copies. False if it does (or is unknown).
    async fn delete_backend(&self, id: &str) -> Result<bool>;

    // ---- migrations -------------------------------------------------------
    async fn insert_migration(&self, migration: &MigrationRecord) -> Result<()>;
    async fn get_migration(&self, id: &str) -> Result<Option<MigrationRecord>>;
    async fn list_migrations(&self, limit: u32) -> Result<Vec<MigrationRecord>>;
    /// Change the state if it is currently one of `from`.
    async fn set_migration_state(
        &self,
        id: &str,
        from: &[MigrationState],
        to: MigrationState,
        error: Option<&str>,
    ) -> Result<bool>;
    /// Record a processed batch (only while the state is `expected`).
    async fn advance_migration(
        &self,
        id: &str,
        expected: MigrationState,
        progress: &MigrationProgress,
    ) -> Result<bool>;
    /// Reset the resume point (rollback walks the bucket again).
    async fn reset_migration_cursor(&self, id: &str) -> Result<()>;
    /// The next object versions (all versions, including noncurrent) of a
    /// bucket after `after_seq` whose key starts with `prefix`, with every
    /// blob they use: segments and renditions.
    async fn migration_batch(
        &self,
        bucket_id: &BucketId,
        prefix: &str,
        after_seq: i64,
        limit: u32,
    ) -> Result<Vec<VersionBlobs>>;

    // ---- storage-class tiers ----------------------------------------------
    /// Apply a lifecycle transition atomically. False (and nothing changes)
    /// when the version is gone, is a delete marker, or is no longer in
    /// `from_class`.
    async fn transition_version(&self, transition: &TransitionVersion) -> Result<bool>;
    /// Queued tier moves due at `now`, oldest first.
    async fn due_tier_moves(&self, now: DateTime<Utc>, limit: u32) -> Result<Vec<TierMove>>;
    /// Remove a finished move, unless it meanwhile asks for another class.
    async fn finish_tier_move(&self, version_seq: i64, storage_class: &str) -> Result<bool>;
    /// Record a failed attempt; the move is due again at `retry_at`.
    async fn retry_tier_move(
        &self,
        version_seq: i64,
        storage_class: &str,
        error: &str,
        retry_at: DateTime<Utc>,
    ) -> Result<()>;
    /// Queued tier moves (due or waiting for a retry).
    async fn tier_backlog(&self) -> Result<u64>;
    async fn blob_tier_refs(&self, blob_id: &BlobId) -> Result<BlobTierRefs>;
}
