//! Opening a node: data directory, master key, stores, core services, and
//! start-up crash recovery.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, bail};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use chrono::Utc;
use storage_auth::credentials::NewKeyRequest;
use storage_auth::secrets::{self, MASTER_KEY_LEN};
use storage_auth::{CredentialStore, SecretSealer};
use storage_cache::{L1Cache, L1Config, L2Cache, L2Config};
use storage_cluster::{
    BackendRegistry, ClusterView, NodeIdentity, PeerClient, TieredBlobStore, TieredConfig,
};
use storage_core::audit::{Actor, AuditEvent, AuditLog, actions};
use storage_core::governor::{GovernorLimits, TransferGovernor};
use storage_core::ports::{BlobStore, KeyProvider, MetadataStore};
use storage_core::ports::{Location, LocationState};
use storage_core::search::{Embedder, HashingEmbedder, SearchConfig, SearchSettings};
use storage_core::types::{Role, TenantId, UserId};
use storage_core::{CoreLimits, StorageCore};
use storage_engine::{Durability, FsBlobStore, FsBlobStoreConfig};
use storage_metadata::{PgConfig, PgMetadataStore, SqliteConfig, SqliteMetadataStore, SqliteSync};

use crate::config::Config;

/// Standalone mode has a single built-in tenant and administrative user.
pub const DEFAULT_TENANT: &str = "ten_default";
pub const DEFAULT_USER: &str = "usr_root";

/// The concrete metadata backend, for the few operations outside the
/// `MetadataStore` contract (backup, shutdown).
pub enum MetadataBackend {
    Sqlite(Arc<SqliteMetadataStore>),
    Postgres(Arc<PgMetadataStore>),
}

impl MetadataBackend {
    async fn open(config: &Config) -> anyhow::Result<Self> {
        Ok(match config.metadata.backend.as_str() {
            "postgres" => {
                let url = config
                    .metadata
                    .postgres_url
                    .as_ref()
                    .context("metadata.postgres_url is not set")?;
                let mut pg = PgConfig::new(url.expose());
                pg.max_connections = config.metadata.postgres_max_connections;
                Self::Postgres(Arc::new(PgMetadataStore::open(pg).await?))
            }
            _ => Self::Sqlite(Arc::new(
                SqliteMetadataStore::open(SqliteConfig {
                    path: config.sqlite_path(),
                    sync: if config.storage.durability == "strict" {
                        SqliteSync::Full
                    } else {
                        SqliteSync::Normal
                    },
                    max_readers: config.metadata.max_readers,
                    busy_timeout: Duration::from_secs(10),
                    journal_batch: config.metadata.journal_batch,
                })
                .await?,
            )),
        })
    }

    pub fn store(&self) -> Arc<dyn MetadataStore> {
        match self {
            Self::Sqlite(store) => store.clone(),
            Self::Postgres(store) => store.clone(),
        }
    }

    /// Consistent online copy of the metadata (SQLite only; PostgreSQL is
    /// backed up with its own tooling).
    pub async fn backup_to(&self, target: &Path) -> storage_core::errors::Result<()> {
        match self {
            Self::Sqlite(store) => store.backup_to(target).await,
            Self::Postgres(store) => store.backup_to(target).await,
        }
    }

    pub async fn close(&self) {
        match self {
            Self::Sqlite(store) => store.close().await,
            Self::Postgres(store) => store.close().await,
        }
    }
}

pub struct Runtime {
    pub config: Config,
    pub core: Arc<StorageCore>,
    pub metadata: Arc<dyn MetadataStore>,
    pub metadata_backend: MetadataBackend,
    /// The local file-system store.
    pub blobs: Arc<FsBlobStore>,
    /// Every place blobs live (local, other nodes, backends, Smart Cache);
    /// the core reads and writes through it.
    pub placement: Arc<TieredBlobStore>,
    pub credentials: Arc<CredentialStore>,
    pub governor: Arc<TransferGovernor>,
    pub audit: Arc<AuditLog>,
    /// KEK provider (when encryption is configured or was used before).
    pub keys: Option<Arc<dyn KeyProvider>>,
    pub tenant: TenantId,
    pub user: UserId,
    /// Exclusive lock on the data directory while serving.
    _lock: Option<File>,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct RecoveryReport {
    pub staging_files_removed: u64,
    pub pending_blobs_rolled_back: u64,
    pub interrupted_deletions_completed: u64,
}

fn lock_data_dir(data_dir: &Path) -> anyhow::Result<File> {
    let path = data_dir.join(".lock");
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("cannot open lock file {}", path.display()))?;
    if file.try_lock().is_err() {
        bail!(
            "data directory {} is in use by another Jafari Storage process",
            data_dir.display()
        );
    }
    Ok(file)
}

/// The KEK provider: when encryption is on, or when a local keyring exists
/// (encrypted blobs must stay readable after turning encryption off).
async fn key_provider(
    config: &Config,
    master_key: &[u8; MASTER_KEY_LEN],
) -> anyhow::Result<Option<Arc<dyn KeyProvider>>> {
    let encryption = &config.encryption;
    match encryption.provider.as_str() {
        "vault" if encryption.enabled || encryption.vault.token.is_some() => {
            let vault = &encryption.vault;
            let token = vault
                .token
                .as_ref()
                .context("encryption.vault.token is not set")?;
            let transit = storage_kms::VaultTransit::new(storage_kms::VaultConfig {
                address: vault.address.clone(),
                token: token.expose().to_owned(),
                mount: vault.mount.clone(),
                key: vault.key.clone(),
                namespace: vault.namespace.clone(),
                ca_file: vault.ca_file.clone(),
                timeout: Duration::from_secs(vault.timeout_secs.max(1)),
            })?;
            transit
                .ensure_key()
                .await
                .context("cannot reach the Vault Transit key")?;
            Ok(Some(Arc::new(transit)))
        }
        "aws" if encryption.enabled || encryption.aws.key_id.is_some() => {
            use storage_kms::Zeroizing;
            let aws = &encryption.aws;
            let kms = storage_kms::AwsKms::new(storage_kms::AwsKmsConfig {
                key_id: aws
                    .key_id
                    .clone()
                    .context("encryption.aws.key_id is not set")?,
                region: aws.region.clone(),
                endpoint: aws.endpoint.clone(),
                credentials: storage_kms::AwsCredentialsConfig {
                    access_key_id: aws.access_key_id.clone(),
                    secret_access_key: aws
                        .secret_access_key
                        .as_ref()
                        .map(|s| Zeroizing::new(s.expose().to_owned())),
                    session_token: aws
                        .session_token
                        .as_ref()
                        .map(|s| Zeroizing::new(s.expose().to_owned())),
                    profile: aws.profile.clone(),
                    sts_endpoint: aws.sts_endpoint.clone(),
                    imds_endpoint: None,
                },
                ca_file: aws.ca_file.clone(),
                timeout: Duration::from_secs(aws.timeout_secs.max(1)),
                retry: storage_kms::RetryPolicy {
                    max_attempts: aws.max_attempts,
                    ..Default::default()
                },
            })?;
            let arn = kms
                .check()
                .await
                .context("cannot use the AWS KMS key (check key_id, region and credentials)")?;
            tracing::info!(key = %arn, "encryption keys from AWS KMS");
            Ok(Some(Arc::new(kms)))
        }
        "gcp" if encryption.enabled || encryption.gcp.key.is_some() => {
            let gcp = &encryption.gcp;
            let credentials = match (&gcp.credentials_json, &gcp.credentials_file) {
                (Some(json), _) => storage_kms::GcpCredentials::Json(storage_kms::Zeroizing::new(
                    json.expose().to_owned(),
                )),
                (None, Some(path)) => storage_kms::GcpCredentials::File(path.clone()),
                (None, None) => storage_kms::GcpCredentials::Default,
            };
            let kms = storage_kms::GcpKms::new(storage_kms::GcpKmsConfig {
                key: gcp.key.clone().context("encryption.gcp.key is not set")?,
                endpoint: gcp.endpoint.clone(),
                credentials,
                metadata_endpoint: gcp.metadata_endpoint.clone(),
                ca_file: gcp.ca_file.clone(),
                timeout: Duration::from_secs(gcp.timeout_secs.max(1)),
                retry: storage_kms::RetryPolicy {
                    max_attempts: gcp.max_attempts,
                    ..Default::default()
                },
            })?;
            let version = kms
                .check()
                .await
                .context("cannot use the Cloud KMS key (check key and credentials)")?;
            tracing::info!(key = ?kms, version, "encryption keys from Google Cloud KMS");
            Ok(Some(Arc::new(kms)))
        }
        "local" => {
            let dir = config.storage.data_dir.join("keys").join("kek");
            if !encryption.enabled && !dir.exists() {
                return Ok(None);
            }
            let ring = storage_kms::LocalKeyring::open(&dir, master_key)
                .context("cannot open the local KEK keyring")?;
            Ok(Some(Arc::new(ring)))
        }
        _ => Ok(None),
    }
}

fn decode_master_key(encoded: &str, source: &str) -> anyhow::Result<[u8; MASTER_KEY_LEN]> {
    let raw = BASE64
        .decode(encoded.trim())
        .with_context(|| format!("master key from {source} is not valid base64"))?;
    raw.try_into().map_err(|_| {
        anyhow::anyhow!("master key from {source} must decode to {MASTER_KEY_LEN} bytes")
    })
}

/// Load the master key (config/env first, then key file), creating the file
/// with owner-only permissions on first start.
fn load_master_key(config: &Config) -> anyhow::Result<[u8; MASTER_KEY_LEN]> {
    if let Some(key) = &config.security.master_key {
        return decode_master_key(key.expose(), "configuration");
    }
    let path = config.master_key_path();
    if path.exists() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path)?.permissions().mode();
            if mode & 0o077 != 0 {
                tracing::warn!(path = %path.display(), "master key file is accessible by other users; chmod 600 it");
            }
        }
        let encoded = fs::read_to_string(&path)
            .with_context(|| format!("cannot read master key {}", path.display()))?;
        return decode_master_key(&encoded, &path.display().to_string());
    }
    if config.cluster.enabled {
        bail!(
            "a cluster needs the same master key on every node: set security.master_key \
             (JAFARI_SECURITY__MASTER_KEY) or provide security.master_key_file; it seals the \
             secrets that all nodes read from the shared metadata"
        );
    }
    let key = secrets::generate_master_key()?;
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        }
    }
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&path)
        .with_context(|| format!("cannot create master key {}", path.display()))?;
    file.write_all(BASE64.encode(key).as_bytes())?;
    file.sync_all()?;
    tracing::warn!(
        path = %path.display(),
        "generated a new master key — back it up: it is required to use existing access keys"
    );
    Ok(key)
}

impl Runtime {
    /// Open the node. `exclusive` takes the data-directory lock (serving and
    /// destructive maintenance); read-mostly CLI commands open shared.
    pub async fn open(config: Config, exclusive: bool) -> anyhow::Result<Self> {
        let data_dir = config.storage.data_dir.clone();
        fs::create_dir_all(&data_dir)
            .with_context(|| format!("cannot create data directory {}", data_dir.display()))?;
        let lock = if exclusive {
            Some(lock_data_dir(&data_dir)?)
        } else {
            None
        };
        let master_key = load_master_key(&config)?;
        let strict = config.storage.durability == "strict";

        let metadata_backend = MetadataBackend::open(&config)
            .await
            .context("cannot open metadata store")?;
        let metadata = metadata_backend.store();
        let keys = key_provider(&config, &master_key).await?;
        let blobs = Arc::new(
            FsBlobStore::open(FsBlobStoreConfig {
                root: config.blob_root(),
                durability: if strict {
                    Durability::Strict
                } else {
                    Durability::Relaxed
                },
                read_buffer_size: config.storage.read_buffer_bytes,
                write_queue_depth: config.storage.write_queue_depth,
                min_free_bytes: config.storage.min_free_bytes,
                compression: config.storage.compression.enabled.then_some(
                    storage_engine::framed::Compression {
                        level: config.storage.compression.level,
                        min_ratio: config.storage.compression.min_ratio,
                    },
                ),
                block_size: config.storage.compression.block_size_kib * 1024,
                keys: keys.clone(),
                encrypt: config.encryption.enabled,
            })
            .await
            .context("cannot open blob store")?,
        );

        let sealer = Arc::new(SecretSealer::new(&master_key));
        let cluster = &config.cluster;
        let view = ClusterView::new(Duration::from_secs(cluster.node_timeout_secs));
        let peers = if cluster.enabled {
            let secret = cluster
                .secret
                .as_ref()
                .map(|s| s.expose())
                .unwrap_or_default();
            Some(PeerClient::new(
                &cluster.node_id,
                secret.as_bytes(),
                crate::embedder::client_tls(cluster.ca_file.as_deref())?,
                Duration::from_secs(120),
            )?)
        } else {
            None
        };
        let l2 = L2Cache::open(L2Config {
            dir: config.cache_dir(),
            capacity_bytes: config.cache.l2_bytes,
        })
        .await
        .context("cannot open the L2 cache")?;
        let placement = Arc::new(TieredBlobStore::new(
            blobs.clone(),
            metadata.clone(),
            TieredConfig {
                node: NodeIdentity {
                    id: cluster.node_id.clone(),
                    url: cluster.advertise_url.clone(),
                    zone: cluster.zone.clone(),
                    jurisdiction: cluster.jurisdiction.clone(),
                    weight: cluster.weight,
                },
                cluster: cluster.enabled,
                replicas: if cluster.enabled { cluster.replicas } else { 1 },
                write_quorum: if cluster.enabled {
                    cluster.write_quorum
                } else {
                    1
                },
                l2_max_item_bytes: config.cache.l2_max_item_bytes,
                erasure: cluster.erasure_settings()?,
            },
            view,
            peers,
            Arc::new(BackendRegistry::new(metadata.clone(), sealer.clone())),
            Arc::new(L1Cache::new(L1Config {
                capacity_bytes: config.cache.l1_bytes,
                max_item_bytes: config.cache.l1_max_item_bytes,
                doorkeeper: 65_536,
            })),
            l2,
        ));

        let tenant = TenantId::from_raw(DEFAULT_TENANT);
        let user = UserId::from_raw(DEFAULT_USER);
        metadata.ensure_tenant(&tenant, "default").await?;
        metadata.ensure_user(&user, &tenant, "root").await?;

        let core = Arc::new(StorageCore::new(
            metadata.clone(),
            placement.clone() as Arc<dyn BlobStore>,
            CoreLimits {
                max_object_size: config.storage.max_object_size,
                max_part_size: config.storage.max_part_size,
                min_part_size: config.storage.min_part_size,
                max_parts: 10_000,
                verify_on_read: config.storage.verify_on_read,
                dedup: config.storage.dedup,
                storage_classes: config.storage_classes()?,
            },
            config.server.region.clone(),
        ));
        let credentials = Arc::new(CredentialStore::new(
            metadata.clone(),
            SecretSealer::new(&master_key),
            Duration::from_secs(config.security.credential_cache_ttl_secs),
        ));
        let transfer = &config.governor.transfer;
        let governor = Arc::new(TransferGovernor::with_adaptive(
            GovernorLimits {
                max_concurrent_uploads: transfer.max_concurrent_uploads,
                max_concurrent_downloads: transfer.max_concurrent_downloads,
                admission_timeout: Duration::from_millis(transfer.admission_timeout_ms),
            },
            config.governor.adaptive.to_core(),
        ));
        if config.search.enabled {
            core.set_search(SearchSettings {
                config: SearchConfig {
                    max_content_bytes: config.search.max_content_bytes,
                    ..SearchConfig::default()
                },
                embedder: embedder(&config)?,
                ann: config.search.ann.enabled.then(|| {
                    storage_core::ann::VectorIndexes::new(
                        config.search.ann.to_core(),
                        metadata.clone(),
                    )
                }),
            });
        }
        let audit = Arc::new(AuditLog::new(metadata.clone()));
        Ok(Self {
            config,
            core,
            metadata,
            metadata_backend,
            blobs,
            placement,
            credentials,
            governor,
            audit,
            keys,
            tenant,
            user,
            _lock: lock,
        })
    }

    /// Bring storage back to a consistent state after an unclean shutdown.
    ///
    /// Must run before the node accepts traffic: at that point nothing is in
    /// flight, so every staging file and every `pending` blob belongs to a
    /// write that never committed and can be rolled back safely.
    pub async fn recover(&self) -> anyhow::Result<RecoveryReport> {
        let mut report = RecoveryReport {
            staging_files_removed: self.blobs.recover_staging().await?,
            ..Default::default()
        };
        let horizon = Utc::now() + chrono::Duration::days(1);
        loop {
            let pending = self.metadata.list_pending_blobs(horizon, 500).await?;
            if pending.is_empty() {
                break;
            }
            let mut rolled_back = 0;
            for blob in pending {
                if self.config.cluster.enabled && !self.pending_is_mine(&blob.id).await? {
                    // Another node's write in flight (shared metadata).
                    continue;
                }
                rolled_back += 1;
                self.blobs.delete(&blob.id).await?;
                self.metadata.delete_pending_blob(&blob.id).await?;
                report.pending_blobs_rolled_back += 1;
            }
            if rolled_back == 0 {
                break;
            }
        }
        loop {
            let deleting = self.metadata.list_deleting_blobs(500).await?;
            if deleting.is_empty() {
                break;
            }
            for blob in &deleting {
                self.placement.delete(&blob.id).await?;
            }
            let ids: Vec<_> = deleting.into_iter().map(|b| b.id).collect();
            self.metadata.purge_blobs(&ids).await?;
            report.interrupted_deletions_completed += ids.len() as u64;
        }
        // Blobs written before the placement registry existed live here.
        let others = self
            .metadata
            .list_nodes()
            .await?
            .iter()
            .any(|n| n.id != self.config.cluster.node_id);
        if !others {
            let adopted = self
                .metadata
                .adopt_unlocated_blobs(self.placement.me())
                .await?;
            if adopted > 0 {
                tracing::info!(adopted, "recorded the local copies of existing blobs");
            }
        }
        Ok(report)
    }

    /// A pending blob this node placed (it has a local copy or shard
    /// record). Pending blobs of writes that died before recording
    /// anything here are removed by the stale-pending sweep.
    async fn pending_is_mine(&self, blob: &storage_core::types::BlobId) -> anyhow::Result<bool> {
        let me = Location::Node(self.config.cluster.node_id.clone());
        let copy = self
            .metadata
            .blob_locations(blob)
            .await?
            .iter()
            .any(|l| l.location == me && l.state == LocationState::Ok);
        if copy {
            return Ok(true);
        }
        Ok(self
            .metadata
            .blob_shards(blob)
            .await?
            .iter()
            .any(|s| s.location == me))
    }

    /// Provision bootstrap owner credentials from configuration, if set.
    pub async fn bootstrap_root_key(&self) -> anyhow::Result<()> {
        let (Some(access_key), Some(secret)) = (
            &self.config.bootstrap.root_access_key,
            &self.config.bootstrap.root_secret_key,
        ) else {
            return Ok(());
        };
        if self.metadata.get_access_key(access_key).await?.is_some() {
            return Ok(());
        }
        let issued = self
            .credentials
            .issue(NewKeyRequest {
                tenant_id: self.tenant.clone(),
                user_id: self.user.clone(),
                role: Role::Owner,
                bucket_scope: None,
                description: Some("bootstrap root key".into()),
                fixed: Some((access_key.clone(), secret.expose().to_owned())),
            })
            .await?;
        self.audit
            .record(
                AuditEvent::success(
                    Actor::system(),
                    actions::ACCESS_KEY_CREATE,
                    &issued.key.access_key_id,
                )
                .tenant(&issued.key.tenant_id)
                .detail(serde_json::json!({
                    "role": issued.key.role.as_str(),
                    "source": "bootstrap",
                })),
            )
            .await;
        Ok(())
    }

    pub async fn close(&self) {
        if let Err(err) = self.audit.flush().await {
            tracing::warn!(error = %err, "could not write pending audit failures");
        }
        self.metadata_backend.close().await;
    }
}

/// The configured embedder for semantic search.
fn embedder(config: &Config) -> anyhow::Result<Option<Arc<dyn Embedder>>> {
    let s = &config.search;
    Ok(match s.embedder.as_str() {
        "hashing" => Some(Arc::new(HashingEmbedder { dims: s.dims })),
        "http" => Some(Arc::new(crate::embedder::HttpEmbedder::new(
            &s.http_url,
            &s.http_model,
            s.http_api_key.as_ref().map(|k| k.expose().to_owned()),
            Duration::from_secs(s.http_timeout_secs),
        )?)),
        _ => None,
    })
}
