//! Test harness: an in-process Jafari Storage node plus an AWS SDK client.

#![allow(dead_code)]

use std::path::{Path, PathBuf};

use aws_credential_types::Credentials;
use aws_sdk_s3::Client;
use aws_sdk_s3::config::{BehaviorVersion, Region};
use storage_server::config::Secret;
use storage_server::{Config, ServerHandle};

pub const ACCESS_KEY: &str = "JSTESTROOTKEY0000001";
pub const SECRET_KEY: &str = "test-secret-key-0123456789abcdefghijklmn";
pub const ADMIN_TOKEN: &str = "test-admin-token-0123456789";
pub const REGION: &str = "us-east-1";

pub struct TestNode {
    pub handle: Option<ServerHandle>,
    pub dir: tempfile::TempDir,
    pub client: Client,
    pub endpoint: String,
    pub admin: String,
    /// The node's PostgreSQL database (PostgreSQL mode), dropped with the
    /// node unless it was stopped for a restart.
    database: Option<TestDatabase>,
}

/// With this set (e.g. `postgres://postgres:jafari@127.0.0.1:15432/postgres`)
/// every node keeps its metadata in PostgreSQL instead of SQLite: a fresh
/// database per data directory, so the whole suite runs against PostgreSQL.
pub const POSTGRES_ENV: &str = "JAFARI_TEST_POSTGRES_URL";

pub fn postgres_admin_url() -> Option<String> {
    std::env::var(POSTGRES_ENV).ok().filter(|u| !u.is_empty())
}

/// The metadata backend the nodes of this run use.
pub fn metadata_backend() -> &'static str {
    if postgres_admin_url().is_some() {
        "postgres"
    } else {
        "sqlite"
    }
}

/// `url` with its database replaced by `database`.
fn with_database(url: &str, database: &str) -> String {
    let (base, query) = match url.split_once('?') {
        Some((base, query)) => (base, Some(query)),
        None => (url, None),
    };
    let scheme_end = base.find("://").map_or(0, |i| i + 3);
    let authority_end = base[scheme_end..]
        .find('/')
        .map_or(base.len(), |i| scheme_end + i);
    let mut out = format!("{}/{database}", &base[..authority_end]);
    if let Some(query) = query {
        out.push('?');
        out.push_str(query);
    }
    out
}

const DATABASE_PREFIX: &str = "jafari_s3_";

/// Database of a data directory: the same for the whole process (restarts
/// with the same directory find their metadata), unique across runs. The
/// name carries the process id so that leftovers of finished runs can be
/// recognised.
fn database_for(data_dir: &Path) -> String {
    use std::hash::BuildHasher;
    static RUN: std::sync::OnceLock<std::collections::hash_map::RandomState> =
        std::sync::OnceLock::new();
    let hash = RUN
        .get_or_init(std::collections::hash_map::RandomState::new)
        .hash_one(data_dir);
    format!("{DATABASE_PREFIX}{}_{hash:016x}", std::process::id())
}

/// Run admin work on its own thread and runtime (callable from sync code
/// and from `Drop` inside a test runtime).
fn on_admin_thread<F, Fut>(admin_url: &str, work: F) -> std::thread::JoinHandle<()>
where
    F: FnOnce(sqlx::PgConnection) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()>,
{
    let admin_url = admin_url.to_owned();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async move {
            use sqlx::Connection;
            let admin = sqlx::PgConnection::connect(&admin_url)
                .await
                .expect("connect to JAFARI_TEST_POSTGRES_URL");
            work(admin).await;
        });
    })
}

async fn drop_database(admin: &mut sqlx::PgConnection, name: &str) {
    let _ = sqlx::query(sqlx::AssertSqlSafe(format!(
        "DROP DATABASE IF EXISTS {name} WITH (FORCE)"
    )))
    .execute(admin)
    .await;
}

/// Create the database unless it exists. The first call of a process also
/// drops databases left behind by test processes that are gone (a run that
/// ended before its last drops finished).
fn ensure_database(admin_url: &str, name: &str) {
    static SWEPT: std::sync::Once = std::sync::Once::new();
    let mut sweep = false;
    SWEPT.call_once(|| sweep = true);
    let name = name.to_owned();
    on_admin_thread(admin_url, move |mut admin| async move {
        if sweep {
            let all: Vec<String> =
                sqlx::query_scalar("SELECT datname FROM pg_database WHERE datname LIKE $1")
                    .bind(format!("{DATABASE_PREFIX}%"))
                    .fetch_all(&mut admin)
                    .await
                    .unwrap_or_default();
            for stale in all {
                let pid = stale
                    .strip_prefix(DATABASE_PREFIX)
                    .and_then(|rest| rest.split('_').next())
                    .and_then(|pid| pid.parse::<u32>().ok());
                if let Some(pid) = pid
                    && !Path::new(&format!("/proc/{pid}")).exists()
                {
                    drop_database(&mut admin, &stale).await;
                }
            }
        }
        match sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
            .execute(&mut admin)
            .await
        {
            Ok(_) => {}
            // duplicate_database: a restart finds its database.
            Err(sqlx::Error::Database(e)) if e.code().as_deref() == Some("42P04") => {}
            Err(err) => panic!("cannot create test database: {err}"),
        }
    })
    .join()
    .expect("admin thread");
}

/// Drops the database when dropped.
struct TestDatabase {
    admin_url: String,
    name: String,
}

impl Drop for TestDatabase {
    fn drop(&mut self) {
        // Not joined: DROP DATABASE waits for every backend to acknowledge a
        // barrier, including connections still owned by this test's runtime,
        // which is blocked while we are here.
        let name = self.name.clone();
        on_admin_thread(&self.admin_url, move |mut admin| async move {
            drop_database(&mut admin, &name).await;
        });
    }
}

pub fn config_for(data_dir: PathBuf) -> Config {
    let mut config = Config::default();
    if let Some(admin_url) = postgres_admin_url() {
        let name = database_for(&data_dir);
        ensure_database(&admin_url, &name);
        config.metadata.backend = "postgres".into();
        config.metadata.postgres_url = Some(Secret::new(with_database(&admin_url, &name)));
        config.metadata.postgres_max_connections = 8;
    }
    config.server.listen = "127.0.0.1:0".into();
    config.admin.listen = "127.0.0.1:0".into();
    config.admin.token = Some(Secret::new(ADMIN_TOKEN));
    config.storage.data_dir = data_dir;
    config.storage.min_free_bytes = 0;
    config.maintenance.gc_interval_secs = 3600;
    // Parallel test runs saturate the CPU; a fixed mode keeps them
    // deterministic (governor behaviour has its own tests).
    config.governor.adaptive.enabled = false;
    config.bootstrap.root_access_key = Some(ACCESS_KEY.into());
    config.bootstrap.root_secret_key = Some(Secret::new(SECRET_KEY));
    config
}

pub fn client_for(endpoint: &str, access_key: &str, secret: &str) -> Client {
    let config = aws_sdk_s3::Config::builder()
        .behavior_version(BehaviorVersion::latest())
        .region(Region::new(REGION))
        .endpoint_url(endpoint)
        .credentials_provider(Credentials::new(access_key, secret, None, None, "test"))
        .force_path_style(true)
        .build();
    Client::from_conf(config)
}

impl TestNode {
    pub async fn start() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        Self::start_in(dir).await
    }

    pub async fn start_in(dir: tempfile::TempDir) -> Self {
        Self::start_with(dir, |_| {}).await
    }

    pub async fn start_with(dir: tempfile::TempDir, tweak: impl FnOnce(&mut Config)) -> Self {
        // reqwest is built with TLS but no default crypto provider (the KMS
        // client passes its own); test clients use ring.
        let _ = rustls::crypto::ring::default_provider().install_default();
        let mut config = config_for(dir.path().to_path_buf());
        tweak(&mut config);
        let handle = storage_server::start(config).await.expect("server starts");
        let endpoint = format!("http://{}", handle.data_addr);
        let admin = format!("http://{}", handle.admin_addr.expect("admin enabled"));
        let client = client_for(&endpoint, ACCESS_KEY, SECRET_KEY);
        let database = postgres_admin_url().map(|admin_url| TestDatabase {
            admin_url,
            name: database_for(dir.path()),
        });
        Self {
            handle: Some(handle),
            dir,
            client,
            endpoint,
            admin,
            database,
        }
    }

    /// Stop gracefully and hand back the data directory (for restart tests;
    /// its PostgreSQL database is kept for the next start).
    pub async fn stop(mut self) -> tempfile::TempDir {
        if let Some(handle) = self.handle.take() {
            handle.shutdown();
            handle.wait().await;
        }
        std::mem::forget(self.database.take());
        self.dir
    }

    pub fn runtime(&self) -> &storage_server::Runtime {
        &self.handle.as_ref().expect("running").runtime
    }

    pub async fn bucket(&self, name: &str) {
        self.client
            .create_bucket()
            .bucket(name)
            .send()
            .await
            .expect("create bucket");
    }
}

/// Deterministic pseudo-random payload.
pub fn payload(len: usize, seed: u64) -> Vec<u8> {
    let mut state = seed
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    (0..len)
        .map(|_| {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (state >> 33) as u8
        })
        .collect()
}

pub fn md5_hex(data: &[u8]) -> String {
    use md5::Digest;
    hex::encode(md5::Md5::digest(data))
}

pub fn sha256_hex(data: &[u8]) -> String {
    use sha2::Digest;
    hex::encode(sha2::Sha256::digest(data))
}

/// S3 error code of a failed SDK call.
pub fn code_of<E>(
    err: &aws_sdk_s3::error::SdkError<E, aws_sdk_s3::config::http::HttpResponse>,
) -> String
where
    E: aws_sdk_s3::error::ProvideErrorMetadata + std::fmt::Debug,
{
    match err {
        aws_sdk_s3::error::SdkError::ServiceError(service) => service
            .err()
            .code()
            .map(str::to_owned)
            .unwrap_or_else(|| format!("status {}", service.raw().status().as_u16())),
        other => format!("{other:?}"),
    }
}

/// HTTP status of a failed SDK call (service errors only).
pub fn http_status<E>(
    err: &aws_sdk_s3::error::SdkError<E, aws_sdk_s3::config::http::HttpResponse>,
) -> u16 {
    match err {
        aws_sdk_s3::error::SdkError::ServiceError(service) => service.raw().status().as_u16(),
        aws_sdk_s3::error::SdkError::ResponseError(response) => response.raw().status().as_u16(),
        _ => 0,
    }
}

pub async fn json_of(response: reqwest::Response) -> serde_json::Value {
    serde_json::from_str(&response.text().await.unwrap()).unwrap()
}

pub fn with_json(
    request: reqwest::RequestBuilder,
    body: serde_json::Value,
) -> reqwest::RequestBuilder {
    request
        .header("content-type", "application/json")
        .body(body.to_string())
}

/// A SigV4-signed HTTP request to any data-plane path (JTP), as an AWS
/// SDK would sign it for S3.
pub async fn signed_request(
    method: &str,
    url: &str,
    body: Vec<u8>,
    access_key: &str,
    secret: &str,
) -> reqwest::Response {
    use aws_sigv4::http_request::{
        PayloadChecksumKind, PercentEncodingMode, SignableBody, SignableRequest, SigningSettings,
        UriPathNormalizationMode, sign,
    };
    use aws_sigv4::sign::v4;

    let identity = Credentials::new(access_key, secret, None, None, "test").into();
    let mut settings = SigningSettings::default();
    settings.payload_checksum_kind = PayloadChecksumKind::XAmzSha256;
    settings.percent_encoding_mode = PercentEncodingMode::Single;
    settings.uri_path_normalization_mode = UriPathNormalizationMode::Disabled;
    let params = v4::SigningParams::builder()
        .identity(&identity)
        .region(REGION)
        .name("s3")
        .time(std::time::SystemTime::now())
        .settings(settings)
        .build()
        .unwrap()
        .into();
    let host = url.split("://").nth(1).unwrap().split('/').next().unwrap();
    let content_type = if body.is_empty() {
        None
    } else {
        Some("application/json")
    };
    let mut headers = vec![("host", host)];
    if let Some(ct) = content_type {
        headers.push(("content-type", ct));
    }
    let signable = SignableRequest::new(
        method,
        url,
        headers.clone().into_iter(),
        SignableBody::Bytes(&body),
    )
    .unwrap();
    let (instructions, _) = sign(signable, &params).unwrap().into_parts();
    let mut request = http::Request::builder()
        .method(method)
        .uri(url)
        .body(body.clone())
        .unwrap();
    for (name, value) in &headers {
        request.headers_mut().insert(*name, value.parse().unwrap());
    }
    instructions.apply_to_request_http1x(&mut request);
    let client = reqwest::Client::new();
    let mut builder = client.request(method.parse().unwrap(), url).body(body);
    for (name, value) in request.headers() {
        if name != "host" {
            builder = builder.header(name.as_str(), value.to_str().unwrap());
        }
    }
    builder.send().await.unwrap()
}

/// Signed JTP call with the root key; returns (status, JSON or Null).
pub async fn jtp(
    node: &TestNode,
    method: &str,
    path: &str,
    body: Option<serde_json::Value>,
) -> (u16, serde_json::Value) {
    let url = format!("{}{path}", node.endpoint);
    let body = body.map(|b| b.to_string().into_bytes()).unwrap_or_default();
    let response = signed_request(method, &url, body, ACCESS_KEY, SECRET_KEY).await;
    let status = response.status().as_u16();
    let text = response.text().await.unwrap();
    let json = serde_json::from_str(&text).unwrap_or(serde_json::Value::Null);
    (status, json)
}
