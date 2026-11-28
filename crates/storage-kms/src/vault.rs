//! HashiCorp Vault Transit as the KEK provider.
//!
//! * wrap: `POST /v1/{mount}/encrypt/{key}` with the data key, followed by a
//!   SHA-256 of the blob binding (Transit has no associated data for
//!   non-derived keys, so the binding is part of the encrypted plaintext and
//!   checked on unwrap);
//! * unwrap: `POST /v1/{mount}/decrypt/{key}`;
//! * the key id is `vault:{key}:v{N}`, N being the Transit key version in
//!   the ciphertext (`vault:vN:…`);
//! * rotate: `POST /v1/{mount}/keys/{key}/rotate`.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use storage_core::errors::{Result, StorageError};
use storage_core::ports::KeyProvider;
use storage_core::types::WrappedKey;
use tracing::Instrument as _;

#[derive(Clone)]
pub struct VaultConfig {
    /// `https://vault.example.com:8200`
    pub address: String,
    pub token: String,
    /// Transit mount path (default `transit`).
    pub mount: String,
    /// Transit key name.
    pub key: String,
    /// Vault Enterprise namespace.
    pub namespace: Option<String>,
    /// Extra CA certificate (PEM) to trust.
    pub ca_file: Option<PathBuf>,
    pub timeout: Duration,
}

impl std::fmt::Debug for VaultConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VaultConfig")
            .field("address", &self.address)
            .field("mount", &self.mount)
            .field("key", &self.key)
            .finish_non_exhaustive()
    }
}

pub struct VaultTransit {
    config: VaultConfig,
    http: reqwest::Client,
}

fn err(message: impl Into<String>) -> StorageError {
    StorageError::internal(format!("vault: {}", message.into()))
}

fn tls_config(ca_file: Option<&PathBuf>) -> Result<rustls::ClientConfig> {
    let mut roots = rustls::RootCertStore::empty();
    for cert in rustls_native_certs::load_native_certs().certs {
        let _ = roots.add(cert);
    }
    if let Some(path) = ca_file {
        use rustls::pki_types::CertificateDer;
        use rustls::pki_types::pem::PemObject;
        for cert in CertificateDer::pem_file_iter(path).map_err(|e| err(format!("ca_file: {e}")))? {
            roots
                .add(cert.map_err(|e| err(format!("ca_file: {e}")))?)
                .map_err(|e| err(format!("ca_file: {e}")))?;
        }
    }
    Ok(rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|e| err(e.to_string()))?
    .with_root_certificates(roots)
    .with_no_client_auth())
}

fn binding(aad: &[u8]) -> [u8; 32] {
    Sha256::digest(aad).into()
}

impl VaultTransit {
    pub fn new(config: VaultConfig) -> Result<Self> {
        let http = reqwest::Client::builder()
            .use_preconfigured_tls(tls_config(config.ca_file.as_ref())?)
            .timeout(config.timeout)
            .build()
            .map_err(|e| err(e.to_string()))?;
        Ok(Self { config, http })
    }

    fn url(&self, path: &str) -> String {
        format!(
            "{}/v1/{}/{path}",
            self.config.address.trim_end_matches('/'),
            self.config.mount.trim_matches('/')
        )
    }

    async fn call(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value> {
        let mut request = self
            .http
            .request(method.clone(), self.url(path))
            .header("X-Vault-Token", &self.config.token);
        if let Some(ns) = &self.config.namespace {
            request = request.header("X-Vault-Namespace", ns);
        }
        if let Some(body) = body {
            request = request.json(&body);
        }
        // Client span: method and status only (no paths, tokens or keys).
        let span = tracing::info_span!(
            "vault request",
            otel.name = %format_args!("vault {method}"),
            otel.kind = "client",
            otel.status_code = tracing::field::Empty,
            http.response.status_code = tracing::field::Empty,
        );
        let sent = async {
            request
                .headers(storage_telemetry::current_headers())
                .send()
                .await
        }
        .instrument(span.clone())
        .await;
        let response = sent.map_err(|e| {
            span.record("otel.status_code", "error");
            err(e.to_string())
        })?;
        let status = response.status();
        span.record("http.response.status_code", status.as_u16());
        if !status.is_success() {
            span.record("otel.status_code", "error");
        }
        let text = response.text().await.map_err(|e| err(e.to_string()))?;
        if !status.is_success() {
            // Vault error bodies never contain key material.
            return Err(err(format!(
                "{path}: {status} {}",
                text.chars().take(300).collect::<String>()
            )));
        }
        if text.trim().is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_str(&text).map_err(|e| err(format!("{path}: {e}")))
    }

    /// Create the Transit key if it does not exist (aes256-gcm96).
    pub async fn ensure_key(&self) -> Result<()> {
        let path = format!("keys/{}", self.config.key);
        if self.call(reqwest::Method::GET, &path, None).await.is_ok() {
            return Ok(());
        }
        self.call(
            reqwest::Method::POST,
            &path,
            Some(json!({ "type": "aes256-gcm96" })),
        )
        .await
        .map(|_| ())
    }

    fn key_id(&self, version: u64) -> String {
        format!("vault:{}:v{version}", self.config.key)
    }
}

#[async_trait]
impl KeyProvider for VaultTransit {
    fn name(&self) -> &'static str {
        "vault"
    }

    async fn current_key_id(&self) -> Result<String> {
        let info = self
            .call(
                reqwest::Method::GET,
                &format!("keys/{}", self.config.key),
                None,
            )
            .await?;
        let version = info["data"]["latest_version"]
            .as_u64()
            .ok_or_else(|| err("no latest_version in key info"))?;
        Ok(self.key_id(version))
    }

    async fn wrap(&self, data_key: &[u8; 32], aad: &[u8]) -> Result<WrappedKey> {
        let mut plaintext = data_key.to_vec();
        plaintext.extend_from_slice(&binding(aad));
        let out = self
            .call(
                reqwest::Method::POST,
                &format!("encrypt/{}", self.config.key),
                Some(json!({ "plaintext": B64.encode(&plaintext) })),
            )
            .await?;
        let ciphertext = out["data"]["ciphertext"]
            .as_str()
            .ok_or_else(|| err("no ciphertext in response"))?;
        let version = ciphertext
            .strip_prefix("vault:v")
            .and_then(|rest| rest.split(':').next())
            .and_then(|v| v.parse::<u64>().ok())
            .ok_or_else(|| err("unexpected ciphertext format"))?;
        Ok(WrappedKey {
            key_id: self.key_id(version),
            wrapped: ciphertext.as_bytes().to_vec(),
        })
    }

    async fn unwrap(&self, key: &WrappedKey, aad: &[u8]) -> Result<[u8; 32]> {
        let ciphertext = std::str::from_utf8(&key.wrapped)
            .map_err(|_| err("wrapped key is not a Vault ciphertext"))?;
        let out = self
            .call(
                reqwest::Method::POST,
                &format!("decrypt/{}", self.config.key),
                Some(json!({ "ciphertext": ciphertext })),
            )
            .await?;
        let plaintext = out["data"]["plaintext"]
            .as_str()
            .and_then(|p| B64.decode(p).ok())
            .ok_or_else(|| err("no plaintext in response"))?;
        if plaintext.len() != 64 || plaintext[32..] != binding(aad) {
            return Err(err("data key is bound to another blob"));
        }
        plaintext[..32]
            .try_into()
            .map_err(|_| err("data key has the wrong length"))
    }

    async fn rotate(&self) -> Result<String> {
        self.call(
            reqwest::Method::POST,
            &format!("keys/{}/rotate", self.config.key),
            None,
        )
        .await?;
        let id = self.current_key_id().await?;
        tracing::warn!(key_id = %id, "rotated the Vault Transit key; older data keys will be re-wrapped");
        Ok(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs against a real Vault when `JAFARI_TEST_VAULT_ADDR` (and
    /// `JAFARI_TEST_VAULT_TOKEN`) point at one with Transit enabled.
    #[tokio::test]
    async fn against_a_real_vault() {
        let (Ok(address), Ok(token)) = (
            std::env::var("JAFARI_TEST_VAULT_ADDR"),
            std::env::var("JAFARI_TEST_VAULT_TOKEN"),
        ) else {
            eprintln!("skipping: JAFARI_TEST_VAULT_ADDR not set");
            return;
        };
        let vault = VaultTransit::new(VaultConfig {
            address,
            token,
            mount: "transit".into(),
            key: format!("jafari-test-{}", std::process::id()),
            namespace: None,
            ca_file: None,
            timeout: Duration::from_secs(10),
        })
        .unwrap();
        vault.ensure_key().await.unwrap();
        let first = vault.current_key_id().await.unwrap();
        let dek = [42u8; 32];
        let wrapped = vault.wrap(&dek, b"blob-1").await.unwrap();
        assert_eq!(wrapped.key_id, first);
        assert_eq!(vault.unwrap(&wrapped, b"blob-1").await.unwrap(), dek);
        assert!(vault.unwrap(&wrapped, b"blob-2").await.is_err());
        let second = vault.rotate().await.unwrap();
        assert_ne!(first, second);
        assert_eq!(vault.wrap(&dek, b"blob-1").await.unwrap().key_id, second);
        assert_eq!(
            vault.unwrap(&wrapped, b"blob-1").await.unwrap(),
            dek,
            "old versions still decrypt"
        );
    }
}
