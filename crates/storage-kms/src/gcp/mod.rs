//! Google Cloud KMS as the KEK provider (REST API v1).
//!
//! * wrap: `POST v1/{cryptoKey}:encrypt` with the blob binding as
//!   `additionalAuthenticatedData`; CRC32C checksums of plaintext, AAD and
//!   ciphertext are sent and verified both ways, as Google recommends;
//! * unwrap: `POST v1/{cryptoKey}:decrypt` (the version is recorded in the
//!   ciphertext) with the same AAD;
//! * the key id is `gcp:{cryptoKey}:v{N}`, N being the crypto key version
//!   that encrypted the data key (the key's primary version at the time);
//! * rotate: create a new crypto key version and make it primary. Automatic
//!   rotation (`rotationPeriod` on the key) is picked up the same way: the
//!   primary version changes, and older data keys are re-wrapped.

pub(crate) mod auth;

use std::borrow::Cow;
use std::path::PathBuf;
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use storage_core::errors::{Result, StorageError};
use storage_core::ports::KeyProvider;
use storage_core::types::WrappedKey;
use zeroize::Zeroizing;

use auth::Auth;
pub use auth::GcpCredentials;

use crate::env::Env;
use crate::http::{self, Rejection, Retry, RetryPolicy, retry_for_status};

const PROVIDER: &str = "gcp";
const DEFAULT_ENDPOINT: &str = "https://cloudkms.googleapis.com";

#[derive(Clone)]
pub struct GcpKmsConfig {
    /// `projects/{p}/locations/{l}/keyRings/{r}/cryptoKeys/{k}`
    pub key: String,
    /// API endpoint (default `https://cloudkms.googleapis.com`; a regional
    /// or private endpoint, or a test server).
    pub endpoint: Option<String>,
    pub credentials: GcpCredentials,
    /// Metadata server URL (default `GCE_METADATA_HOST`, then
    /// `http://metadata.google.internal`).
    pub metadata_endpoint: Option<String>,
    /// Extra CA certificate (PEM) to trust.
    pub ca_file: Option<PathBuf>,
    /// Timeout of one HTTP request.
    pub timeout: Duration,
    pub retry: RetryPolicy,
}

impl std::fmt::Debug for GcpKmsConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GcpKmsConfig")
            .field("key", &self.key)
            .field("endpoint", &self.endpoint)
            .field("credentials", &self.credentials)
            .finish_non_exhaustive()
    }
}

pub struct GcpKms {
    key: String,
    endpoint: String,
    http: reqwest::Client,
    retry: RetryPolicy,
    auth: Auth,
}

impl std::fmt::Debug for GcpKms {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GcpKms")
            .field("key", &self.key)
            .field("endpoint", &self.endpoint)
            .field("credentials", &self.auth.kind())
            .finish_non_exhaustive()
    }
}

fn err(message: impl Into<String>) -> StorageError {
    StorageError::internal(format!("gcp kms: {}", message.into()))
}

/// Whether `name` is `projects/*/locations/*/keyRings/*/cryptoKeys/*` with
/// URL-safe segments (it becomes part of request paths).
fn valid_key_name(name: &str) -> bool {
    let parts: Vec<&str> = name.split('/').collect();
    parts.len() == 8
        && parts
            .iter()
            .step_by(2)
            .zip(["projects", "locations", "keyRings", "cryptoKeys"])
            .all(|(a, b)| *a == b)
        && parts.iter().skip(1).step_by(2).all(|segment| {
            !segment.is_empty()
                && *segment != "."
                && *segment != ".."
                && segment
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
        })
}

/// The version number at the end of `…/cryptoKeyVersions/{n}` under `key`.
fn version_of(key: &str, version_name: &str) -> Option<u64> {
    version_name
        .strip_prefix(key)?
        .strip_prefix("/cryptoKeyVersions/")?
        .parse()
        .ok()
}

/// `(cryptoKey, version)` from a `gcp:{cryptoKey}:v{N}` key id.
fn parse_key_id(key_id: &str) -> Result<(&str, u64)> {
    key_id
        .strip_prefix("gcp:")
        .and_then(|rest| rest.rsplit_once(":v"))
        .and_then(|(key, version)| Some((key, version.parse().ok()?)))
        .filter(|(key, _)| valid_key_name(key))
        .ok_or_else(|| err(format!("{key_id} is not a Cloud KMS key id")))
}

fn crc32c(bytes: &[u8]) -> String {
    crc32c::crc32c(bytes).to_string()
}

/// An int64 field, which proto3 JSON encodes as a string.
fn int64(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_str().and_then(|s| s.parse().ok()))
}

/// Map a Google API error (`{"error": {"code", "message", "status"}}`).
/// Error bodies never contain key material.
fn classify(operation: &'static str, status: reqwest::StatusCode, body: &str) -> Rejection {
    let parsed: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let kind = parsed["error"]["status"].as_str().unwrap_or_default();
    let message = parsed["error"]["message"]
        .as_str()
        .map(http::quote)
        .unwrap_or_else(|| http::quote(body));
    let retry = match (status.as_u16(), kind) {
        (_, "RESOURCE_EXHAUSTED") => Retry::Throttled,
        // The cached token was revoked or expired early: it is dropped and
        // the request was not processed.
        (401, _) => Retry::Throttled,
        (_, "UNAVAILABLE" | "DEADLINE_EXCEEDED" | "INTERNAL") => Retry::Transient,
        _ => retry_for_status(status),
    };
    let error = if retry == Retry::Never {
        if operation == "decrypt" && kind == "INVALID_ARGUMENT" {
            err("data key does not unwrap (bound to another blob, or tampered)")
        } else {
            err(format!("{operation}: {status} {kind} {message}"))
        }
    } else {
        StorageError::Unavailable(format!("gcp kms {operation}: {status} {kind} {message}"))
    };
    Rejection { retry, error }
}

impl GcpKms {
    /// A provider using the process environment for default credentials.
    pub fn new(config: GcpKmsConfig) -> Result<Self> {
        Self::with_env(config, Env::process())
    }

    /// A provider reading default credentials from `env`.
    pub fn with_env(config: GcpKmsConfig, env: Env) -> Result<Self> {
        let key = config.key.trim().trim_matches('/').to_owned();
        if !valid_key_name(&key) {
            return Err(err(format!(
                "key '{key}' is not projects/<p>/locations/<l>/keyRings/<r>/cryptoKeys/<k>"
            )));
        }
        let endpoint = config
            .endpoint
            .clone()
            .filter(|e| !e.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_ENDPOINT.into())
            .trim_end_matches('/')
            .to_owned();
        if !(endpoint.starts_with("https://") || endpoint.starts_with("http://")) {
            return Err(err(format!("endpoint '{endpoint}' is not an http(s) URL")));
        }
        let http = http::client(config.ca_file.as_deref(), config.timeout, "gcp kms")?;
        let auth = Auth::new(
            &config.credentials,
            config.metadata_endpoint.as_deref(),
            &env,
            http::client(
                config.ca_file.as_deref(),
                config.timeout.min(Duration::from_secs(10)),
                "gcp credentials",
            )?,
            config.retry,
        )?;
        Ok(Self {
            key,
            endpoint,
            http,
            retry: config.retry,
            auth,
        })
    }

    async fn call(
        &self,
        operation: &'static str,
        method: reqwest::Method,
        path: &str,
        body: Option<Zeroizing<Vec<u8>>>,
        idempotent: bool,
    ) -> Result<http::Reply> {
        let url = format!("{}/v1/{path}", self.endpoint);
        http::send(
            PROVIDER,
            operation,
            self.retry,
            idempotent,
            || async {
                let token = self.auth.token().await?;
                let mut request = self
                    .http
                    .request(method.clone(), &url)
                    .bearer_auth(token.as_str());
                if let Some(body) = &body {
                    request = request
                        .header("content-type", "application/json")
                        .body(body.to_vec());
                }
                Ok(request)
            },
            |status, text| {
                if status == reqwest::StatusCode::UNAUTHORIZED {
                    self.auth.invalidate();
                }
                classify(operation, status, text)
            },
        )
        .await
    }

    async fn get_json(&self, operation: &'static str, path: &str) -> Result<Value> {
        self.call(operation, reqwest::Method::GET, path, None, true)
            .await?
            .json("gcp kms")
    }

    /// Check that the key exists, is an ENCRYPT_DECRYPT key and has an
    /// enabled primary version; returns the primary version number.
    pub async fn check(&self) -> Result<u64> {
        let key = self.get_json("getCryptoKey", &self.key).await?;
        if let Some(purpose) = key["purpose"].as_str()
            && purpose != "ENCRYPT_DECRYPT"
        {
            return Err(err(format!(
                "{} is a {purpose} key, not ENCRYPT_DECRYPT",
                self.key
            )));
        }
        let primary = &key["primary"];
        if let Some(state) = primary["state"].as_str()
            && state != "ENABLED"
        {
            return Err(err(format!("primary version of {} is {state}", self.key)));
        }
        primary["name"]
            .as_str()
            .and_then(|name| version_of(&self.key, name))
            .ok_or_else(|| err(format!("{} has no primary version", self.key)))
    }

    fn key_id(&self, version: u64) -> String {
        format!("gcp:{}:v{version}", self.key)
    }
}

/// A JSON request body, zeroized after use (it may hold a data key).
fn body(value: &impl Serialize) -> Result<Zeroizing<Vec<u8>>> {
    serde_json::to_vec(value)
        .map(Zeroizing::new)
        .map_err(|e| err(e.to_string()))
}

#[async_trait]
impl KeyProvider for GcpKms {
    fn name(&self) -> &'static str {
        PROVIDER
    }

    async fn current_key_id(&self) -> Result<String> {
        Ok(self.key_id(self.check().await?))
    }

    async fn wrap(&self, data_key: &[u8; 32], aad: &[u8]) -> Result<WrappedKey> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Encrypt<'a> {
            plaintext: &'a str,
            plaintext_crc32c: String,
            additional_authenticated_data: String,
            additional_authenticated_data_crc32c: String,
        }
        let plaintext = Zeroizing::new(B64.encode(data_key));
        let request = Encrypt {
            plaintext: &plaintext,
            plaintext_crc32c: crc32c(data_key),
            additional_authenticated_data: B64.encode(aad),
            additional_authenticated_data_crc32c: crc32c(aad),
        };
        let out = self
            .call(
                "encrypt",
                reqwest::Method::POST,
                &format!("{}:encrypt", self.key),
                Some(body(&request)?),
                true,
            )
            .await?
            .json("gcp kms")?;
        if out["verifiedPlaintextCrc32c"].as_bool() != Some(true)
            || out["verifiedAdditionalAuthenticatedDataCrc32c"].as_bool() != Some(true)
        {
            return Err(StorageError::Unavailable(
                "gcp kms encrypt: the request was corrupted in transit (checksum not verified)"
                    .into(),
            ));
        }
        let wrapped = out["ciphertext"]
            .as_str()
            .and_then(|c| B64.decode(c).ok())
            .ok_or_else(|| err("no ciphertext in encrypt response"))?;
        if let Some(expected) = int64(&out["ciphertextCrc32c"])
            && expected != u64::from(crc32c::crc32c(&wrapped))
        {
            return Err(StorageError::Unavailable(
                "gcp kms encrypt: the response was corrupted in transit (ciphertext checksum)"
                    .into(),
            ));
        }
        let version = out["name"]
            .as_str()
            .and_then(|name| version_of(&self.key, name))
            .ok_or_else(|| err("no key version in encrypt response"))?;
        Ok(WrappedKey {
            key_id: self.key_id(version),
            wrapped,
        })
    }

    async fn unwrap(&self, key: &WrappedKey, aad: &[u8]) -> Result<[u8; 32]> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Decrypted<'a> {
            // Borrowed from the zeroizing response body (base64 has no escapes).
            #[serde(borrow)]
            plaintext: Cow<'a, str>,
            plaintext_crc32c: Option<Value>,
        }
        let (crypto_key, _) = parse_key_id(&key.key_id)?;
        let request = json!({
            "ciphertext": B64.encode(&key.wrapped),
            "ciphertextCrc32c": crc32c(&key.wrapped),
            "additionalAuthenticatedData": B64.encode(aad),
            "additionalAuthenticatedDataCrc32c": crc32c(aad),
        });
        let reply = self
            .call(
                "decrypt",
                reqwest::Method::POST,
                &format!("{crypto_key}:decrypt"),
                Some(body(&request)?),
                true,
            )
            .await?;
        let out: Decrypted<'_> = serde_json::from_str(&reply.body)
            .map_err(|e| err(format!("malformed decrypt response: {e}")))?;
        let plaintext = Zeroizing::new(
            B64.decode(out.plaintext.as_bytes())
                .map_err(|_| err("plaintext in decrypt response is not base64"))?,
        );
        if let Some(expected) = out.plaintext_crc32c.as_ref().and_then(int64)
            && expected != u64::from(crc32c::crc32c(&plaintext))
        {
            return Err(StorageError::Unavailable(
                "gcp kms decrypt: the response was corrupted in transit (plaintext checksum)"
                    .into(),
            ));
        }
        plaintext
            .as_slice()
            .try_into()
            .map_err(|_| err("data key has the wrong length"))
    }

    async fn rotate(&self) -> Result<String> {
        // Not idempotent: retried only when throttled.
        let created = self
            .call(
                "createCryptoKeyVersion",
                reqwest::Method::POST,
                &format!("{}/cryptoKeyVersions", self.key),
                Some(body(&json!({}))?),
                false,
            )
            .await?
            .json("gcp kms")?;
        let name = created["name"]
            .as_str()
            .ok_or_else(|| err("no name in createCryptoKeyVersion response"))?
            .to_owned();
        let version =
            version_of(&self.key, &name).ok_or_else(|| err("unexpected key version name"))?;
        // HSM versions are generated asynchronously.
        let mut state = created["state"].as_str().unwrap_or("ENABLED").to_owned();
        for _ in 0..30 {
            if state != "PENDING_GENERATION" {
                break;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
            state = self.get_json("getCryptoKeyVersion", &name).await?["state"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
        }
        if state != "ENABLED" {
            return Err(err(format!("new key version {version} is {state}")));
        }
        let updated = self
            .call(
                "updatePrimaryVersion",
                reqwest::Method::POST,
                &format!("{}:updatePrimaryVersion", self.key),
                Some(body(&json!({ "cryptoKeyVersionId": version.to_string() }))?),
                true,
            )
            .await?
            .json("gcp kms")?;
        let primary = updated["primary"]["name"]
            .as_str()
            .and_then(|n| version_of(&self.key, n))
            .unwrap_or(version);
        let id = self.key_id(primary);
        tracing::warn!(key_id = %id, "rotated the Cloud KMS key; older data keys will be re-wrapped");
        Ok(id)
    }

    async fn health(&self) -> Result<()> {
        http::probe(PROVIDER, async { self.check().await.map(|_| ()) }).await
    }
}

#[cfg(test)]
mod tests;
