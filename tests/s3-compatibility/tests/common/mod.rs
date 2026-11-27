//! Test harness: an in-process Jafari Storage node plus an AWS SDK client.

#![allow(dead_code)]

use std::path::PathBuf;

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
}

pub fn config_for(data_dir: PathBuf) -> Config {
    let mut config = Config::default();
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
        let mut config = config_for(dir.path().to_path_buf());
        tweak(&mut config);
        let handle = storage_server::start(config).await.expect("server starts");
        let endpoint = format!("http://{}", handle.data_addr);
        let admin = format!("http://{}", handle.admin_addr.expect("admin enabled"));
        let client = client_for(&endpoint, ACCESS_KEY, SECRET_KEY);
        Self {
            handle: Some(handle),
            dir,
            client,
            endpoint,
            admin,
        }
    }

    /// Stop gracefully and hand back the data directory (for restart tests).
    pub async fn stop(mut self) -> tempfile::TempDir {
        if let Some(handle) = self.handle.take() {
            handle.shutdown();
            handle.wait().await;
        }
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
