//! Layered configuration: built-in defaults → TOML file → `JAFARI_*` environment.
//!
//! Environment variables use `__` to separate sections, e.g.
//! `JAFARI_SERVER__LISTEN=0.0.0.0:9000` or `JAFARI_ADMIN__TOKEN=…`.

use std::fmt;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use figment::Figment;
use figment::providers::{Env, Format, Serialized, Toml};
use serde::{Deserialize, Serialize};

#[path = "config_scale.rs"]
mod scale;
pub use scale::{CacheConfig, ClusterConfig, PortableConfig, RestoreConfig, SearchSection};
#[path = "config_sts.rs"]
mod sts;
pub use sts::StsConfig;
#[path = "config_telemetry.rs"]
mod telemetry;
pub use telemetry::TelemetryConfig;

/// A configuration value that must never appear in logs or debug output.
#[derive(Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(transparent)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub server: ServerConfig,
    pub admin: AdminConfig,
    pub storage: StorageConfig,
    pub metadata: MetadataConfig,
    pub security: SecurityConfig,
    pub governor: GovernorConfig,
    pub limits: LimitsConfig,
    pub maintenance: MaintenanceConfig,
    pub media: MediaConfig,
    pub encryption: EncryptionConfig,
    pub jobs: JobsConfig,
    pub logging: LoggingConfig,
    pub bootstrap: BootstrapConfig,
    pub cluster: ClusterConfig,
    pub cache: CacheConfig,
    pub search: SearchSection,
    pub portable: PortableConfig,
    /// S3 storage classes accepted besides `STANDARD` and where their data
    /// lives: `"local"`, `"off"` or the name of a registered backend.
    pub storage_classes: std::collections::BTreeMap<String, String>,
    /// S3 RestoreObject: classes that must be restored before reads, and
    /// the restore worker.
    pub restore: RestoreConfig,
    pub telemetry: TelemetryConfig,
    /// Temporary credentials for OpenID Connect identities (data plane).
    pub sts: StsConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ServerConfig {
    /// Data-plane listener (S3 + JTP).
    pub listen: String,
    /// Region reported to and expected from S3 clients (SigV4 scope).
    pub region: String,
    pub max_connections: usize,
    pub header_read_timeout_secs: u64,
    pub shutdown_grace_secs: u64,
    /// Take the client address from the last `X-Forwarded-For` entry. Enable
    /// only behind a reverse proxy that sets it; otherwise clients could
    /// spoof their address.
    pub trust_forwarded_for: bool,
    /// Native TLS for the data plane.
    pub tls: TlsConfig,
    /// Base domains for virtual-hosted-style S3 requests: with
    /// `["s3.example.com"]`, `photos.s3.example.com/a.jpg` is key `a.jpg` in
    /// bucket `photos`. Path style keeps working on every host. Empty
    /// (default): path style only.
    pub virtual_host_domains: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TlsConfig {
    pub enabled: bool,
    /// PEM certificate chain, leaf first (e.g. Let's Encrypt `fullchain.pem`).
    pub cert_file: PathBuf,
    /// PEM private key (PKCS#8, PKCS#1 or SEC1).
    pub key_file: PathBuf,
    /// `1.2` or `1.3`.
    pub min_version: String,
    /// Check the files for changes this often and reload them (0 = never).
    pub reload_interval_secs: u64,
}

impl Default for TlsConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            cert_file: PathBuf::from("/etc/jafari-storage/tls/fullchain.pem"),
            key_file: PathBuf::from("/etc/jafari-storage/tls/privkey.pem"),
            min_version: "1.2".into(),
            reload_interval_secs: 300,
        }
    }
}

impl TlsConfig {
    /// Settings for the listener, or `None` when TLS is off.
    pub fn settings(&self) -> anyhow::Result<Option<storage_api::TlsSettings>> {
        if !self.enabled {
            return Ok(None);
        }
        let min_version = storage_api::MinTlsVersion::parse(&self.min_version)
            .ok_or_else(|| anyhow::anyhow!("tls.min_version must be \"1.2\" or \"1.3\""))?;
        Ok(Some(storage_api::TlsSettings {
            cert_file: self.cert_file.clone(),
            key_file: self.key_file.clone(),
            min_version,
            reload_interval: std::time::Duration::from_secs(self.reload_interval_secs),
        }))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AdminConfig {
    pub enabled: bool,
    /// Control-plane listener. Keep it on loopback or a private network.
    pub listen: String,
    /// Static bearer token for `/admin/v1` with every permission
    /// (break-glass). Unset it to allow OpenID Connect or admin account
    /// sign-in only; with none of them, the admin API is disabled.
    pub token: Option<Secret>,
    /// Lifetime of a session opened with an admin account's username and
    /// password (OIDC sessions use `admin.oidc.session_ttl_secs`).
    pub session_ttl_secs: u64,
    /// Native TLS for the control plane (when it is not on loopback).
    pub tls: TlsConfig,
    /// Built web console (`console/dist`) served under `/console/`.
    pub console_dir: Option<PathBuf>,
    /// Sign-in to the admin plane and console through OpenID Connect.
    pub oidc: OidcConfig,
}

/// OpenID Connect sign-in for the admin plane (authorization code + PKCE;
/// the admin listener is the client).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OidcConfig {
    pub enabled: bool,
    /// Shown on the console's sign-in button.
    pub display_name: String,
    /// Issuer URL exactly as in the tokens' `iss` (HTTPS; HTTP on loopback only).
    pub issuer: String,
    pub client_id: String,
    /// Confidential clients only (JAFARI_ADMIN__OIDC__CLIENT_SECRET).
    pub client_secret: Option<Secret>,
    /// Accepted `aud` values; empty = the client id.
    pub audiences: Vec<String>,
    /// The callback registered at the provider:
    /// `https://<admin address>/admin/v1/auth/oidc/callback`.
    pub redirect_url: String,
    pub scopes: Vec<String>,
    /// Claim naming the user in `oidc-user` bindings.
    pub user_claim: String,
    /// Claim shown as the user's name.
    pub name_claim: String,
    /// Claim (dotted path) holding the groups; empty = no groups.
    pub groups_claim: String,
    /// Group → roles granted to its members (in addition to bindings).
    pub group_roles: std::collections::BTreeMap<String, Vec<String>>,
    /// Accepted JWS algorithms; empty = every asymmetric one.
    pub algorithms: Vec<String>,
    pub clock_skew_secs: u64,
    /// Lifetime of an admin session.
    pub session_ttl_secs: u64,
    pub jwks_ttl_secs: u64,
    /// Unknown key ids refetch the JWKS at most this often.
    pub jwks_min_refresh_secs: u64,
    pub timeout_secs: u64,
    /// Extra CA certificates (PEM) for the provider.
    pub ca_file: Option<PathBuf>,
}

impl Default for OidcConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            display_name: "Single sign-on".into(),
            issuer: String::new(),
            client_id: String::new(),
            client_secret: None,
            audiences: Vec::new(),
            redirect_url: String::new(),
            scopes: vec!["openid".into(), "profile".into(), "email".into()],
            user_claim: "sub".into(),
            name_claim: "preferred_username".into(),
            groups_claim: "groups".into(),
            group_roles: Default::default(),
            algorithms: Vec::new(),
            clock_skew_secs: 60,
            session_ttl_secs: 3600,
            jwks_ttl_secs: 3600,
            jwks_min_refresh_secs: 30,
            timeout_secs: 10,
            ca_file: None,
        }
    }
}

impl OidcConfig {
    /// The admin listener's OIDC client, or `None` when disabled.
    pub fn login(&self) -> anyhow::Result<Option<std::sync::Arc<storage_api::OidcLogin>>> {
        use std::time::Duration;
        if !self.enabled {
            return Ok(None);
        }
        let algorithms = if self.algorithms.is_empty() {
            storage_auth::oidc::DEFAULT_ALGORITHMS.to_vec()
        } else {
            self.algorithms
                .iter()
                .map(|name| {
                    storage_auth::oidc::parse_algorithm(name).ok_or_else(|| {
                        anyhow::anyhow!(
                            "admin.oidc.algorithms: '{name}' is not an asymmetric JWS algorithm"
                        )
                    })
                })
                .collect::<anyhow::Result<_>>()?
        };
        let provider = storage_auth::oidc::OidcProvider::new(storage_auth::oidc::OidcSettings {
            issuer: self.issuer.clone(),
            client_id: self.client_id.clone(),
            client_secret: self.client_secret.as_ref().map(|s| s.expose().to_owned()),
            audiences: self.audiences.clone(),
            redirect_url: self.redirect_url.clone(),
            scopes: self.scopes.clone(),
            user_claim: self.user_claim.clone(),
            name_claim: self.name_claim.clone(),
            groups_claim: Some(self.groups_claim.clone()).filter(|c| !c.is_empty()),
            clock_skew: Duration::from_secs(self.clock_skew_secs),
            algorithms,
            jwks_ttl: Duration::from_secs(self.jwks_ttl_secs),
            jwks_min_refresh: Duration::from_secs(self.jwks_min_refresh_secs),
            timeout: Duration::from_secs(self.timeout_secs),
            ca_file: self.ca_file.clone(),
        })
        .context("admin.oidc")?;
        Ok(Some(std::sync::Arc::new(storage_api::OidcLogin {
            provider,
            display_name: self.display_name.clone(),
            group_roles: self
                .group_roles
                .iter()
                .map(|(group, roles)| (group.clone(), roles.clone()))
                .collect(),
            session_ttl: Duration::from_secs(self.session_ttl_secs),
        })))
    }

    fn validate(&self) -> anyhow::Result<()> {
        if !self.enabled {
            return Ok(());
        }
        for (key, value) in [
            ("issuer", &self.issuer),
            ("client_id", &self.client_id),
            ("redirect_url", &self.redirect_url),
        ] {
            if value.is_empty() {
                bail!("admin.oidc.{key} is required when admin.oidc.enabled = true");
            }
        }
        if !self.scopes.iter().any(|s| s == "openid") {
            bail!("admin.oidc.scopes must include 'openid'");
        }
        if self.user_claim.is_empty() {
            bail!("admin.oidc.user_claim must not be empty");
        }
        if !(60..=43_200).contains(&self.session_ttl_secs) {
            bail!("admin.oidc.session_ttl_secs must be 60-43200");
        }
        if self.clock_skew_secs > 600 {
            bail!("admin.oidc.clock_skew_secs must be at most 600");
        }
        if self.jwks_ttl_secs == 0 || self.timeout_secs == 0 {
            bail!("admin.oidc.jwks_ttl_secs and timeout_secs must be > 0");
        }
        for (group, roles) in &self.group_roles {
            for role in roles {
                storage_core::rbac::validate_role_name(role)
                    .map_err(|e| anyhow::anyhow!("admin.oidc.group_roles.{group}: {e}"))?;
            }
        }
        // Builds the client (URL checks, algorithms) without contacting it.
        self.login()?;
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct StorageConfig {
    pub data_dir: PathBuf,
    /// `strict` (fsync before acknowledging) or `relaxed`.
    pub durability: String,
    pub verify_on_read: bool,
    pub min_free_bytes: u64,
    pub max_object_size: u64,
    pub max_part_size: u64,
    pub min_part_size: u64,
    pub read_buffer_bytes: usize,
    pub write_queue_depth: usize,
    /// Object-level deduplication within a tenant.
    pub dedup: bool,
    pub compression: CompressionConfig,
}

/// zstd compression at rest (framed blob layout) for compressible types.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CompressionConfig {
    pub enabled: bool,
    /// zstd level (1-19).
    pub level: i32,
    /// Keep a block compressed only if it shrinks to at most this fraction.
    pub min_ratio: f64,
    /// Plaintext bytes per block (range reads decode whole blocks).
    pub block_size_kib: usize,
}

impl Default for CompressionConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            level: 3,
            min_ratio: 0.9,
            block_size_kib: 256,
        }
    }
}

/// Encryption at rest (envelope encryption with per-blob data keys).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EncryptionConfig {
    /// Encrypt new blobs. Existing encrypted blobs stay readable when it is
    /// turned off, as long as their provider is configured.
    pub enabled: bool,
    /// `local` (KEKs sealed by the master key), `vault` (Vault Transit),
    /// `aws` (AWS KMS) or `gcp` (Google Cloud KMS).
    pub provider: String,
    /// How often older data keys are re-wrapped under the current KEK.
    pub rewrap_interval_secs: u64,
    pub rewrap_batch: u64,
    pub vault: VaultSection,
    pub aws: AwsKmsSection,
    pub gcp: GcpKmsSection,
}

impl Default for EncryptionConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            provider: "local".into(),
            rewrap_interval_secs: 3600,
            rewrap_batch: 10_000,
            vault: VaultSection::default(),
            aws: AwsKmsSection::default(),
            gcp: GcpKmsSection::default(),
        }
    }
}

/// AWS KMS. Credentials come from the standard AWS chain (environment,
/// profile, web identity, container, instance role) unless static keys are
/// set here (prefer `JAFARI_ENCRYPTION__AWS__SECRET_ACCESS_KEY`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AwsKmsSection {
    /// Key id, key ARN, alias name (`alias/jafari-storage`) or alias ARN.
    pub key_id: Option<String>,
    /// Defaults to `AWS_REGION` / `AWS_DEFAULT_REGION`.
    pub region: Option<String>,
    /// VPC or FIPS endpoint, LocalStack (default `kms.<region>.amazonaws.com`).
    pub endpoint: Option<String>,
    pub profile: Option<String>,
    pub access_key_id: Option<String>,
    pub secret_access_key: Option<Secret>,
    pub session_token: Option<Secret>,
    /// STS endpoint for web identity (default `sts.<region>.amazonaws.com`).
    pub sts_endpoint: Option<String>,
    pub ca_file: Option<PathBuf>,
    pub timeout_secs: u64,
    /// Attempts per request on throttling and server errors (1-10).
    pub max_attempts: u32,
}

impl Default for AwsKmsSection {
    fn default() -> Self {
        Self {
            key_id: None,
            region: None,
            endpoint: None,
            profile: None,
            access_key_id: None,
            secret_access_key: None,
            session_token: None,
            sts_endpoint: None,
            ca_file: None,
            timeout_secs: 10,
            max_attempts: 4,
        }
    }
}

/// Google Cloud KMS. Credentials: `credentials_json` (prefer
/// `JAFARI_ENCRYPTION__GCP__CREDENTIALS_JSON`), `credentials_file`, else
/// application default credentials (`GOOGLE_APPLICATION_CREDENTIALS`, the
/// gcloud file, the metadata server / workload identity).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GcpKmsSection {
    /// `projects/<p>/locations/<l>/keyRings/<r>/cryptoKeys/<k>`
    pub key: Option<String>,
    /// Default `https://cloudkms.googleapis.com`.
    pub endpoint: Option<String>,
    pub credentials_file: Option<PathBuf>,
    pub credentials_json: Option<Secret>,
    /// Default `GCE_METADATA_HOST`, then `http://metadata.google.internal`.
    pub metadata_endpoint: Option<String>,
    pub ca_file: Option<PathBuf>,
    pub timeout_secs: u64,
    /// Attempts per request on throttling and server errors (1-10).
    pub max_attempts: u32,
}

impl Default for GcpKmsSection {
    fn default() -> Self {
        Self {
            key: None,
            endpoint: None,
            credentials_file: None,
            credentials_json: None,
            metadata_endpoint: None,
            ca_file: None,
            timeout_secs: 10,
            max_attempts: 4,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct VaultSection {
    pub address: String,
    /// Prefer `JAFARI_ENCRYPTION__VAULT__TOKEN`.
    pub token: Option<Secret>,
    pub mount: String,
    pub key: String,
    pub namespace: Option<String>,
    pub ca_file: Option<PathBuf>,
    pub timeout_secs: u64,
}

impl Default for VaultSection {
    fn default() -> Self {
        Self {
            address: "http://127.0.0.1:8200".into(),
            token: None,
            mount: "transit".into(),
            key: "jafari-storage".into(),
            namespace: None,
            ca_file: None,
            timeout_secs: 10,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MetadataConfig {
    /// `sqlite` (standalone) or `postgres` (shared by several nodes).
    pub backend: String,
    /// Defaults to `<data_dir>/metadata/jafari.db`.
    pub sqlite_path: Option<PathBuf>,
    pub max_readers: u32,
    /// Group commit: most write-journal inserts sharing one transaction
    /// (and one fsync). 1 disables batching.
    pub journal_batch: usize,
    /// `postgres://user:password@host:port/database` (backend `postgres`).
    /// Prefer `JAFARI_METADATA__POSTGRES_URL`.
    pub postgres_url: Option<Secret>,
    /// Connection pool size per node (backend `postgres`).
    pub postgres_max_connections: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SecurityConfig {
    /// Base64 master key (32 bytes). Takes precedence over the key file.
    pub master_key: Option<Secret>,
    /// Defaults to `<data_dir>/keys/master.key`; created on first start.
    pub master_key_file: Option<PathBuf>,
    pub max_clock_skew_secs: i64,
    pub credential_cache_ttl_secs: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GovernorConfig {
    pub transfer: TransferGovernorConfig,
    pub adaptive: AdaptiveGovernorConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AdaptiveGovernorConfig {
    /// Sample resources and adapt the mode; off = always Balanced.
    pub enabled: bool,
    pub sample_interval_ms: u64,
    /// EMA weight of a new sample (0 < alpha <= 1).
    pub ema_alpha: f64,
    /// Request latency that counts as full pressure.
    pub latency_target_ms: f64,
    /// Minimum time in a mode before relaxing.
    pub min_dwell_secs: u64,
    /// Time Recovery holds before returning to Balanced.
    pub recovery_hold_secs: u64,
    /// Background slots (Performance mode) for derived work (media jobs)
    /// and maintenance (scrubbing, lifecycle).
    pub derived_slots: usize,
    pub maintenance_slots: usize,
}

impl Default for AdaptiveGovernorConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            sample_interval_ms: 1000,
            ema_alpha: 0.3,
            latency_target_ms: 500.0,
            min_dwell_secs: 5,
            recovery_hold_secs: 30,
            derived_slots: 2,
            maintenance_slots: 1,
        }
    }
}

impl AdaptiveGovernorConfig {
    pub fn to_core(&self) -> storage_core::governor::AdaptiveConfig {
        storage_core::governor::AdaptiveConfig {
            ema_alpha: self.ema_alpha,
            latency_target_ms: self.latency_target_ms.max(1.0),
            min_dwell: std::time::Duration::from_secs(self.min_dwell_secs),
            recovery_hold: std::time::Duration::from_secs(self.recovery_hold_secs),
            derived_slots: self.derived_slots.max(1),
            maintenance_slots: self.maintenance_slots.max(1),
            ..Default::default()
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TransferGovernorConfig {
    pub max_concurrent_uploads: usize,
    pub max_concurrent_downloads: usize,
    pub admission_timeout_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LimitsConfig {
    /// Sustained requests per second per access key; 0 disables the limit.
    pub per_key_requests_per_second: u32,
    /// Bucket size of the per-key limit; 0 means twice the rate.
    pub per_key_burst: u32,
    /// Failed authentications from one address that trigger a block; 0 disables.
    pub auth_failure_threshold: u32,
    pub auth_failure_window_secs: u64,
    pub auth_failure_block_secs: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MaintenanceConfig {
    pub gc_interval_secs: u64,
    /// Unreferenced blobs are kept at least this long before deletion.
    pub gc_grace_period_secs: u64,
    pub pending_blob_timeout_secs: u64,
    pub multipart_expiry_hours: u64,
    pub outbox_poll_interval_ms: u64,
    pub outbox_retention_hours: u64,
    /// Audit entries older than this are deleted; 0 keeps them forever.
    pub audit_retention_days: u64,
    /// How often bucket lifecycle rules run; 0 disables them.
    pub lifecycle_interval_secs: u64,
    /// Most changes one lifecycle pass makes per bucket (the rest follows
    /// in the next pass).
    pub lifecycle_max_actions_per_pass: usize,
    /// Every active blob is re-verified at least this often; 0 disables the
    /// background scrubber (`jafari-storage verify` still works).
    pub scrub_interval_hours: u64,
    /// Read budget of the scrubber (bytes per second; 0 = unlimited).
    pub scrub_bytes_per_sec: u64,
    /// The scrubber pauses while client transfers use at least this
    /// fraction of the governor's capacity.
    pub scrub_yield_load: f64,
    /// Move corrupted blob files to `quarantine/`.
    pub scrub_quarantine: bool,
}

/// Media Engine: sandboxed libvips/FFmpeg workers.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MediaConfig {
    pub enabled: bool,
    /// Directories holding `vips`/`vipsheader` and `ffmpeg`/`ffprobe`
    /// (default: `PATH`).
    pub vips_dir: Option<PathBuf>,
    pub ffmpeg_dir: Option<PathBuf>,
    /// Largest original the engine downloads for processing.
    pub max_input_bytes: u64,
    /// Largest width x height x frames decoded.
    pub max_pixels: u64,
    pub max_video_secs: u64,
    /// Per tool process.
    pub memory_limit_mb: u64,
    pub cpu_limit_secs: u64,
    pub timeout_secs: u64,
    pub threads: u32,
    /// Run tools in an empty network namespace when user namespaces work.
    pub isolate_network: bool,
    /// Run tools without `prlimit` (development only).
    pub allow_unsandboxed: bool,
}

impl Default for MediaConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            vips_dir: None,
            ffmpeg_dir: None,
            max_input_bytes: 2 << 30,
            max_pixels: 100_000_000,
            max_video_secs: 1800,
            memory_limit_mb: 2048,
            cpu_limit_secs: 600,
            timeout_secs: 900,
            threads: 2,
            isolate_network: true,
            allow_unsandboxed: false,
        }
    }
}

/// Intent jobs (outbox-driven, idempotent).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct JobsConfig {
    pub poll_interval_ms: u64,
    /// Attempts before a job fails for good (transient errors back off).
    pub max_attempts: u32,
    /// Finished jobs are forgotten after this long.
    pub retention_hours: u64,
    /// How long delivery waits for an instant rendition before falling
    /// back to the best available one.
    pub instant_timeout_ms: u64,
}

impl Default for JobsConfig {
    fn default() -> Self {
        Self {
            poll_interval_ms: 1000,
            max_attempts: 5,
            retention_hours: 168,
            instant_timeout_ms: 5000,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LoggingConfig {
    /// `tracing` filter directive, e.g. `info` or `info,jafari::access=warn`.
    pub level: String,
    /// `pretty` or `json`.
    pub format: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BootstrapConfig {
    /// Owner credentials provisioned on start if the key does not exist yet.
    pub root_access_key: Option<String>,
    pub root_secret_key: Option<Secret>,
    /// Admin account created on start, bound to the built-in `admin` role,
    /// when no admin account exists yet (never overwrites one).
    pub admin_username: Option<String>,
    pub admin_password: Option<Secret>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            server: ServerConfig {
                listen: "0.0.0.0:9000".into(),
                region: "us-east-1".into(),
                max_connections: 4096,
                header_read_timeout_secs: 30,
                shutdown_grace_secs: 30,
                trust_forwarded_for: false,
                virtual_host_domains: Vec::new(),
                tls: TlsConfig::default(),
            },
            admin: AdminConfig {
                enabled: true,
                listen: "127.0.0.1:9001".into(),
                token: None,
                session_ttl_secs: 12 * 3600,
                tls: TlsConfig::default(),
                console_dir: None,
                oidc: OidcConfig::default(),
            },
            storage: StorageConfig {
                data_dir: PathBuf::from("./data"),
                durability: "strict".into(),
                verify_on_read: true,
                min_free_bytes: 512 * 1024 * 1024,
                max_object_size: 5 * 1024 * 1024 * 1024 * 1024,
                max_part_size: 5 * 1024 * 1024 * 1024,
                min_part_size: 5 * 1024 * 1024,
                read_buffer_bytes: 256 * 1024,
                write_queue_depth: 8,
                dedup: true,
                compression: CompressionConfig::default(),
            },
            metadata: MetadataConfig {
                backend: "sqlite".into(),
                sqlite_path: None,
                max_readers: 8,
                journal_batch: 64,
                postgres_url: None,
                postgres_max_connections: 16,
            },
            security: SecurityConfig {
                master_key: None,
                master_key_file: None,
                max_clock_skew_secs: 900,
                credential_cache_ttl_secs: 30,
            },
            governor: GovernorConfig {
                transfer: TransferGovernorConfig {
                    max_concurrent_uploads: 128,
                    max_concurrent_downloads: 256,
                    admission_timeout_ms: 500,
                },
                adaptive: AdaptiveGovernorConfig::default(),
            },
            limits: LimitsConfig {
                per_key_requests_per_second: 0,
                per_key_burst: 0,
                auth_failure_threshold: 20,
                auth_failure_window_secs: 60,
                auth_failure_block_secs: 300,
            },
            maintenance: MaintenanceConfig {
                gc_interval_secs: 60,
                gc_grace_period_secs: 3600,
                pending_blob_timeout_secs: 3600,
                multipart_expiry_hours: 168,
                outbox_poll_interval_ms: 1000,
                outbox_retention_hours: 24,
                audit_retention_days: 90,
                lifecycle_interval_secs: 3600,
                lifecycle_max_actions_per_pass: 10_000,
                scrub_interval_hours: 168,
                scrub_bytes_per_sec: 64 * 1024 * 1024,
                scrub_yield_load: 0.5,
                scrub_quarantine: true,
            },
            media: MediaConfig::default(),
            encryption: EncryptionConfig::default(),
            jobs: JobsConfig::default(),
            logging: LoggingConfig {
                level: "info".into(),
                format: "pretty".into(),
            },
            bootstrap: BootstrapConfig::default(),
            cluster: ClusterConfig::default(),
            cache: CacheConfig::default(),
            search: SearchSection::default(),
            portable: PortableConfig::default(),
            storage_classes: scale::default_storage_classes(),
            restore: RestoreConfig::default(),
            telemetry: TelemetryConfig::default(),
            sts: StsConfig::default(),
        }
    }
}

impl Default for ServerConfig {
    fn default() -> Self {
        Config::default().server
    }
}
impl Default for AdminConfig {
    fn default() -> Self {
        Config::default().admin
    }
}
impl Default for StorageConfig {
    fn default() -> Self {
        Config::default().storage
    }
}
impl Default for MetadataConfig {
    fn default() -> Self {
        Config::default().metadata
    }
}
impl Default for SecurityConfig {
    fn default() -> Self {
        Config::default().security
    }
}
impl Default for GovernorConfig {
    fn default() -> Self {
        Config::default().governor
    }
}
impl Default for TransferGovernorConfig {
    fn default() -> Self {
        Config::default().governor.transfer
    }
}
impl Default for LimitsConfig {
    fn default() -> Self {
        Config::default().limits
    }
}
impl Default for MaintenanceConfig {
    fn default() -> Self {
        Config::default().maintenance
    }
}
impl Default for LoggingConfig {
    fn default() -> Self {
        Config::default().logging
    }
}

impl Config {
    /// Load defaults, then the optional TOML file, then `JAFARI_*` variables.
    pub fn load(path: Option<&Path>) -> anyhow::Result<Self> {
        let mut figment = Figment::from(Serialized::defaults(Config::default()));
        if let Some(path) = path {
            if !path.exists() {
                bail!("configuration file {} does not exist", path.display());
            }
            figment = figment.merge(Toml::file_exact(path));
        }
        figment = figment.merge(Env::prefixed("JAFARI_").split("__").ignore(&["config"]));
        let config: Config = figment.extract().context("invalid configuration")?;
        config.validate()?;
        Ok(config)
    }

    pub fn validate(&self) -> anyhow::Result<()> {
        self.server.listen.parse::<SocketAddr>().with_context(|| {
            format!(
                "server.listen '{}' is not a socket address",
                self.server.listen
            )
        })?;
        if self.admin.enabled {
            self.admin.listen.parse::<SocketAddr>().with_context(|| {
                format!(
                    "admin.listen '{}' is not a socket address",
                    self.admin.listen
                )
            })?;
        }
        if self.server.region.trim().is_empty() {
            bail!("server.region must not be empty");
        }
        for domain in &self.server.virtual_host_domains {
            if storage_s3::normalize_virtual_host_domain(domain).is_none() {
                bail!(
                    "server.virtual_host_domains: '{domain}' is not a domain name \
                     (no scheme, port or wildcard, e.g. \"s3.example.com\")"
                );
            }
        }
        if !matches!(self.storage.durability.as_str(), "strict" | "relaxed") {
            bail!("storage.durability must be 'strict' or 'relaxed'");
        }
        match self.metadata.backend.as_str() {
            "sqlite" => {}
            "postgres" => {
                if self
                    .metadata
                    .postgres_url
                    .as_ref()
                    .is_none_or(|url| url.expose().trim().is_empty())
                {
                    bail!(
                        "metadata.postgres_url is required for metadata.backend = 'postgres' \
                         (JAFARI_METADATA__POSTGRES_URL)"
                    );
                }
                if self.metadata.postgres_max_connections == 0 {
                    bail!("metadata.postgres_max_connections must be >= 1");
                }
            }
            other => bail!("metadata.backend '{other}' is not supported (sqlite or postgres)"),
        }
        if self.storage.min_part_size > self.storage.max_part_size {
            bail!("storage.min_part_size must not exceed storage.max_part_size");
        }
        if self.storage.read_buffer_bytes < 4096 || self.storage.write_queue_depth == 0 {
            bail!("storage.read_buffer_bytes must be >= 4096 and storage.write_queue_depth >= 1");
        }
        if !matches!(self.logging.format.as_str(), "pretty" | "json") {
            bail!("logging.format must be 'pretty' or 'json'");
        }
        if self.bootstrap.root_access_key.is_some() != self.bootstrap.root_secret_key.is_some() {
            bail!("bootstrap.root_access_key and bootstrap.root_secret_key must be set together");
        }
        if self.bootstrap.admin_username.is_some() != self.bootstrap.admin_password.is_some() {
            bail!("bootstrap.admin_username and bootstrap.admin_password must be set together");
        }
        if let (Some(username), Some(password)) = (
            &self.bootstrap.admin_username,
            &self.bootstrap.admin_password,
        ) {
            let username = storage_core::admin_users::normalize_username(username)
                .map_err(|e| anyhow::anyhow!("bootstrap.admin_username: {e}"))?;
            storage_auth::passwords::check_policy(&username, password.expose())
                .map_err(|e| anyhow::anyhow!("bootstrap.admin_password: {e}"))?;
        }
        if !(60..=7 * 24 * 3600).contains(&self.admin.session_ttl_secs) {
            bail!("admin.session_ttl_secs must be 60-604800");
        }
        if self.limits.auth_failure_threshold > 0
            && (self.limits.auth_failure_window_secs == 0
                || self.limits.auth_failure_block_secs == 0)
        {
            bail!("limits.auth_failure_window_secs and limits.auth_failure_block_secs must be > 0");
        }
        if let Some(token) = &self.admin.token
            && token.expose().len() < 16
        {
            bail!("admin.token must be at least 16 characters");
        }
        self.admin.oidc.validate()?;
        self.sts.validate()?;
        self.server.tls.settings().context("server.tls")?;
        self.admin.tls.settings().context("admin.tls")?;
        let encryption = &self.encryption;
        if !matches!(
            encryption.provider.as_str(),
            "local" | "vault" | "aws" | "gcp"
        ) {
            bail!("encryption.provider must be 'local', 'vault', 'aws' or 'gcp'");
        }
        if encryption.enabled && encryption.provider == "vault" && encryption.vault.token.is_none()
        {
            bail!("encryption.vault.token is required (JAFARI_ENCRYPTION__VAULT__TOKEN)");
        }
        if encryption.enabled && encryption.provider == "aws" && encryption.aws.key_id.is_none() {
            bail!("encryption.aws.key_id is required (a key id, key ARN or alias)");
        }
        if encryption.enabled && encryption.provider == "gcp" && encryption.gcp.key.is_none() {
            bail!(
                "encryption.gcp.key is required (projects/<p>/locations/<l>/keyRings/<r>/cryptoKeys/<k>)"
            );
        }
        if encryption.aws.access_key_id.is_some() != encryption.aws.secret_access_key.is_some() {
            bail!("encryption.aws.access_key_id and secret_access_key must be set together");
        }
        if encryption.gcp.credentials_file.is_some() && encryption.gcp.credentials_json.is_some() {
            bail!("encryption.gcp: set credentials_file or credentials_json, not both");
        }
        if !(1..=10).contains(&encryption.aws.max_attempts)
            || !(1..=10).contains(&encryption.gcp.max_attempts)
        {
            bail!("encryption.aws/gcp.max_attempts must be 1-10");
        }
        let c = &self.storage.compression;
        if !(1..=19).contains(&c.level) || !(0.1..=1.0).contains(&c.min_ratio) {
            bail!("storage.compression: level must be 1-19 and min_ratio 0.1-1.0");
        }
        if !(4..=16_384).contains(&c.block_size_kib) {
            bail!("storage.compression.block_size_kib must be 4-16384");
        }
        scale::validate(self)?;
        self.telemetry.validate()?;
        let adaptive = &self.governor.adaptive;
        if !(adaptive.ema_alpha > 0.0 && adaptive.ema_alpha <= 1.0) {
            bail!("governor.adaptive.ema_alpha must be in (0, 1]");
        }
        if !(self.maintenance.scrub_yield_load > 0.0
            && self.maintenance.scrub_yield_load.is_finite())
        {
            bail!("maintenance.scrub_yield_load must be a positive number");
        }
        Ok(())
    }

    pub fn sqlite_path(&self) -> PathBuf {
        self.metadata
            .sqlite_path
            .clone()
            .unwrap_or_else(|| self.storage.data_dir.join("metadata").join("jafari.db"))
    }

    pub fn master_key_path(&self) -> PathBuf {
        self.security
            .master_key_file
            .clone()
            .unwrap_or_else(|| self.storage.data_dir.join("keys").join("master.key"))
    }

    pub fn blob_root(&self) -> PathBuf {
        self.storage.data_dir.clone()
    }

    pub fn cache_dir(&self) -> PathBuf {
        self.cache
            .l2_dir
            .clone()
            .unwrap_or_else(|| self.storage.data_dir.join("cache"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_valid() {
        Config::default().validate().unwrap();
    }

    #[test]
    fn secrets_are_redacted_in_debug_output() {
        let mut config = Config::default();
        config.admin.token = Some(Secret("super-secret-admin-token".into()));
        let rendered = format!("{config:?}");
        assert!(!rendered.contains("super-secret"));
        assert!(rendered.contains("<redacted>"));
    }

    #[test]
    fn bootstrap_admin_account_is_checked_and_redacted() {
        let mut config = Config::default();
        config.bootstrap.admin_username = Some("Admin".into());
        assert!(config.validate().is_err(), "both or neither");
        config.bootstrap.admin_password = Some(Secret::new("short"));
        assert!(config.validate().is_err(), "password policy");
        config.bootstrap.admin_password = Some(Secret::new("admin"));
        assert!(config.validate().is_err());
        config.bootstrap.admin_password = Some(Secret::new("a long dev password"));
        config.validate().unwrap();
        assert!(!format!("{config:?}").contains("long dev"));
        config.bootstrap.admin_username = Some("no spaces allowed".into());
        assert!(config.validate().is_err());
        config.bootstrap.admin_username = Some("admin".into());
        config.admin.session_ttl_secs = 10;
        assert!(config.validate().is_err());
    }

    #[test]
    fn postgres_backend_needs_a_url_that_stays_redacted() {
        let mut config = Config::default();
        config.metadata.backend = "postgres".into();
        assert!(config.validate().is_err());
        config.metadata.postgres_url = Some(Secret::new("postgres://u:hunter2@db/jafari"));
        config.validate().unwrap();
        assert!(!format!("{config:?}").contains("hunter2"));
        config.metadata.backend = "mysql".into();
        assert!(config.validate().is_err());
    }

    #[test]
    fn telemetry_section_parses_with_redacted_headers() {
        let config: Config = Figment::from(Serialized::defaults(Config::default()))
            .merge(Toml::string(
                r#"
                [telemetry]
                enabled = true
                endpoint = "http://otel-collector:4318"
                protocol = "http/protobuf"
                sample_ratio = 0.5
                [telemetry.headers]
                authorization = "Bearer hunter2"
                [telemetry.resource_attributes]
                "deployment.environment.name" = "test"
                "#,
            ))
            .extract()
            .unwrap();
        config.validate().unwrap();
        assert!(config.telemetry.enabled);
        assert!(config.telemetry.trust_client_context);
        assert_eq!(config.telemetry.sample_ratio, Some(0.5));
        assert_eq!(
            config.telemetry.resource_attributes["deployment.environment.name"],
            "test"
        );
        assert!(!format!("{config:?}").contains("hunter2"));
    }

    #[test]
    fn rejects_invalid_values() {
        let mut config = Config::default();
        config.storage.durability = "yolo".into();
        assert!(config.validate().is_err());
        let mut config = Config::default();
        config.bootstrap.root_access_key = Some("ROOT".into());
        assert!(config.validate().is_err());
    }

    #[test]
    fn virtual_host_domains_must_be_plain_domain_names() {
        let mut config = Config::default();
        config.server.virtual_host_domains = vec!["S3.Example.com.".into(), "localhost".into()];
        config.validate().unwrap();
        for bad in [
            "*.example.com",
            "s3.example.com:9000",
            "https://s3.example.com",
            "",
        ] {
            config.server.virtual_host_domains = vec![bad.into()];
            assert!(config.validate().is_err(), "{bad}");
        }
    }

    #[test]
    fn durability_policies_per_storage_class() {
        use storage_cluster::erasure::Policy;
        let mut config = Config::default();
        config
            .cluster
            .storage_classes
            .insert("STANDARD_IA".into(), "ec:4+2".into());
        config.validate().unwrap();
        let settings = config.cluster.erasure_settings().unwrap();
        assert_eq!(settings.default, Policy::Replicas);
        assert_eq!(
            settings.policy(Some("STANDARD_IA")),
            Policy::Erasure { data: 4, parity: 2 }
        );
        assert_eq!(settings.cell_size, 256 * 1024);
        for (class, policy) in [("STANDARD_IA", "ec:0+2"), ("bad class", "ec:4+2")] {
            let mut config = Config::default();
            config
                .cluster
                .storage_classes
                .insert(class.into(), policy.into());
            assert!(config.validate().is_err(), "{class} {policy}");
        }
        let mut config = Config::default();
        config.cluster.durability = "replicas:5".into();
        assert!(
            config.validate().is_err(),
            "replica counts come from replicas"
        );
        let mut config = Config::default();
        config.cluster.erasure_cell_kib = 1;
        assert!(config.validate().is_err());
        // A policy for a class [storage_classes] turns off is rejected.
        let mut config = Config::default();
        config
            .storage_classes
            .insert("STANDARD_IA".into(), "off".into());
        config
            .cluster
            .storage_classes
            .insert("STANDARD_IA".into(), "ec:4+2".into());
        assert!(config.validate().is_err(), "policy for a class that is off");
    }

    #[test]
    fn restore_required_classes() {
        let config = Config::default();
        let classes = config.storage_classes().unwrap();
        assert!(!classes.requires_restore("GLACIER"), "instant by default");
        let mut config = Config::default();
        config.restore.required_classes = vec!["glacier".into(), "DEEP_ARCHIVE".into()];
        config.validate().unwrap();
        let classes = config.storage_classes().unwrap();
        assert!(classes.requires_restore("GLACIER"));
        assert!(classes.requires_restore("DEEP_ARCHIVE"));
        for bad in ["GLACIER_IR", "STANDARD", "COLD"] {
            let mut config = Config::default();
            config.restore.required_classes = vec![bad.into()];
            assert!(config.validate().is_err(), "{bad}");
        }
    }
}
