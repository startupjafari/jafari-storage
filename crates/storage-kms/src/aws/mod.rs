//! AWS KMS as the KEK provider (JSON 1.1 API, SigV4 by `aws-sigv4`).
//!
//! * wrap: `TrentService.Encrypt` of the data key under the configured key
//!   (key id, key ARN, alias name or alias ARN) with the encryption context
//!   `{"jafari:blob": <blob id>}`, so a wrapped key only decrypts for its
//!   own blob and CloudTrail records which blob a request was for;
//! * unwrap: `TrentService.Decrypt` with the same context and the key ARN
//!   from the key id (`KeyId` pins the key, as AWS recommends);
//! * the key id is `aws:<key ARN>`. AWS rotates the backing key material of
//!   a key transparently (old material keeps decrypting), so rotation does
//!   not change the id and needs no re-wrap; re-wrapping happens when the
//!   configured key — or the key an alias points to — changes;
//! * rotate: `TrentService.RotateKeyOnDemand` (symmetric keys with
//!   AWS-generated material).

pub(crate) mod credentials;

use std::borrow::Cow;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use aws_sigv4::http_request::{SignableBody, SignableRequest, SigningSettings, sign};
use aws_sigv4::sign::v4;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use storage_core::errors::{Result, StorageError};
use storage_core::ports::KeyProvider;
use storage_core::types::WrappedKey;
use zeroize::Zeroizing;

pub use credentials::AwsCredentialsConfig;
use credentials::CredentialChain;

use crate::env::Env;
use crate::http::{self, Rejection, Retry, RetryPolicy, retry_for_status};

const PROVIDER: &str = "aws";
/// Encryption-context key that binds a wrapped data key to its blob.
pub const CONTEXT_KEY: &str = "jafari:blob";

#[derive(Clone)]
pub struct AwsKmsConfig {
    /// Key id, key ARN, alias name (`alias/jafari`) or alias ARN.
    pub key_id: String,
    /// Region; defaults to `AWS_REGION` / `AWS_DEFAULT_REGION`.
    pub region: Option<String>,
    /// Endpoint URL (VPC endpoint, FIPS endpoint, LocalStack); defaults to
    /// `AWS_ENDPOINT_URL_KMS`, then `https://kms.{region}.amazonaws.com`.
    pub endpoint: Option<String>,
    pub credentials: AwsCredentialsConfig,
    /// Extra CA certificate (PEM) to trust.
    pub ca_file: Option<PathBuf>,
    /// Timeout of one HTTP request.
    pub timeout: Duration,
    pub retry: RetryPolicy,
}

impl std::fmt::Debug for AwsKmsConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AwsKmsConfig")
            .field("key_id", &self.key_id)
            .field("region", &self.region)
            .field("endpoint", &self.endpoint)
            .field("credentials", &self.credentials)
            .finish_non_exhaustive()
    }
}

pub struct AwsKms {
    key_id: String,
    region: String,
    url: reqwest::Url,
    host: String,
    http: reqwest::Client,
    retry: RetryPolicy,
    credentials: CredentialChain,
}

impl std::fmt::Debug for AwsKms {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AwsKms")
            .field("key_id", &self.key_id)
            .field("region", &self.region)
            .field("url", &self.url.as_str())
            .finish_non_exhaustive()
    }
}

fn err(message: impl Into<String>) -> StorageError {
    StorageError::internal(format!("aws kms: {}", message.into()))
}

/// The blob binding as an encryption-context value (blob ids are ASCII).
fn context(aad: &[u8]) -> Value {
    let value = match std::str::from_utf8(aad) {
        Ok(text) => text.to_owned(),
        Err(_) => format!("b64:{}", B64.encode(aad)),
    };
    json!({ CONTEXT_KEY: value })
}

/// Map an AWS JSON-protocol error: `__type` (possibly namespaced) and a
/// `message`/`Message`. Error bodies never contain key material.
fn classify(operation: &'static str, status: reqwest::StatusCode, body: &str) -> Rejection {
    let parsed: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let kind = parsed["__type"]
        .as_str()
        .map(|t| t.rsplit('#').next().unwrap_or(t).to_owned())
        .unwrap_or_default();
    let message = parsed["message"]
        .as_str()
        .or_else(|| parsed["Message"].as_str())
        .map(http::quote)
        .unwrap_or_else(|| http::quote(body));
    let retry = match kind.as_str() {
        "ThrottlingException" | "RequestLimitExceeded" | "TooManyRequestsException" => {
            Retry::Throttled
        }
        "KMSInternalException"
        | "DependencyTimeoutException"
        | "KeyUnavailableException"
        | "ServiceUnavailableException"
        | "InternalFailure" => Retry::Transient,
        // Temporary credentials expired early: they are refreshed and the
        // request was not processed.
        "ExpiredTokenException" => Retry::Throttled,
        _ => retry_for_status(status),
    };
    let error = match kind.as_str() {
        "InvalidCiphertextException" => {
            err("data key does not unwrap (bound to another blob, or tampered)")
        }
        "IncorrectKeyException" => err("data key was wrapped under a different KMS key"),
        _ if retry != Retry::Never => {
            StorageError::Unavailable(format!("aws kms {operation}: {status} {kind} {message}"))
        }
        _ => err(format!("{operation}: {status} {kind} {message}")),
    };
    Rejection { retry, error }
}

impl AwsKms {
    /// A provider using the process environment for region and credentials.
    pub fn new(config: AwsKmsConfig) -> Result<Self> {
        Self::with_env(config, Env::process())
    }

    /// A provider reading region and credentials from `env`.
    pub fn with_env(config: AwsKmsConfig, env: Env) -> Result<Self> {
        if config.key_id.trim().is_empty() {
            return Err(err("key_id is not set"));
        }
        let region = config
            .region
            .clone()
            .filter(|r| !r.trim().is_empty())
            .or_else(|| env.get("AWS_REGION"))
            .or_else(|| env.get("AWS_DEFAULT_REGION"))
            .ok_or_else(|| err("no region (set region or AWS_REGION)"))?;
        if !region
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err(err(format!("invalid region '{region}'")));
        }
        let endpoint = config
            .endpoint
            .clone()
            .filter(|e| !e.trim().is_empty())
            .or_else(|| env.get("AWS_ENDPOINT_URL_KMS"))
            .unwrap_or_else(|| format!("https://kms.{region}.amazonaws.com"));
        let url = reqwest::Url::parse(&format!("{}/", endpoint.trim_end_matches('/')))
            .map_err(|e| err(format!("endpoint '{endpoint}': {e}")))?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(err(format!("endpoint '{endpoint}' is not an http(s) URL")));
        }
        let host = match (url.host_str(), url.port()) {
            (Some(host), Some(port)) => format!("{host}:{port}"),
            (Some(host), None) => host.to_owned(),
            (None, _) => return Err(err(format!("endpoint '{endpoint}' has no host"))),
        };
        let http = http::client(config.ca_file.as_deref(), config.timeout, "aws kms")?;
        let credentials_http = http::client(
            config.ca_file.as_deref(),
            config.timeout.min(Duration::from_secs(10)),
            "aws credentials",
        )?;
        let credentials = CredentialChain::new(
            config.credentials,
            env,
            region.clone(),
            credentials_http,
            config.retry,
        )?;
        Ok(Self {
            key_id: config.key_id,
            region,
            url,
            host,
            http,
            retry: config.retry,
            credentials,
        })
    }

    /// Sign and send one KMS action. Request and response bodies may hold
    /// a data key and are zeroized after use.
    async fn call(
        &self,
        action: &'static str,
        body: &impl Serialize,
        idempotent: bool,
    ) -> Result<http::Reply> {
        let body = Zeroizing::new(serde_json::to_vec(body).map_err(|e| err(e.to_string()))?);
        let target = format!("TrentService.{action}");
        http::send(
            PROVIDER,
            action,
            self.retry,
            idempotent,
            || self.signed(&target, &body),
            |status, text| {
                let rejection = classify(action, status, text);
                if text.contains("ExpiredTokenException") {
                    self.credentials.invalidate();
                }
                rejection
            },
        )
        .await
    }

    async fn signed(&self, target: &str, body: &[u8]) -> Result<reqwest::RequestBuilder> {
        let identity = self.credentials.get().await?.into();
        let params = v4::SigningParams::builder()
            .identity(&identity)
            .region(&self.region)
            .name("kms")
            .time(SystemTime::now())
            .settings(SigningSettings::default())
            .build()
            .map_err(|e| err(format!("signing: {e}")))?
            .into();
        let headers = [
            ("host", self.host.as_str()),
            ("content-type", "application/x-amz-json-1.1"),
            ("x-amz-target", target),
        ];
        let signable = SignableRequest::new(
            "POST",
            self.url.as_str(),
            headers.into_iter(),
            SignableBody::Bytes(body),
        )
        .map_err(|e| err(format!("signing: {e}")))?;
        let (instructions, _) = sign(signable, &params)
            .map_err(|e| err(format!("signing: {e}")))?
            .into_parts();
        let mut request = self
            .http
            .post(self.url.clone())
            .header("content-type", "application/x-amz-json-1.1")
            .header("x-amz-target", target)
            .body(body.to_vec());
        for (name, value) in instructions.headers() {
            request = request.header(name, value);
        }
        Ok(request)
    }

    /// Check that the key exists, is enabled and is a symmetric
    /// encrypt/decrypt key; returns its ARN.
    pub async fn check(&self) -> Result<String> {
        let out = self
            .call("DescribeKey", &json!({ "KeyId": self.key_id }), true)
            .await?
            .json("aws kms")?;
        let meta = &out["KeyMetadata"];
        let arn = meta["Arn"]
            .as_str()
            .ok_or_else(|| err("no Arn in DescribeKey response"))?;
        if meta["Enabled"].as_bool() == Some(false) {
            return Err(err(format!(
                "key {arn} is not enabled ({})",
                meta["KeyState"].as_str().unwrap_or("unknown state")
            )));
        }
        if let Some(usage) = meta["KeyUsage"].as_str()
            && usage != "ENCRYPT_DECRYPT"
        {
            return Err(err(format!(
                "key {arn} is a {usage} key, not ENCRYPT_DECRYPT"
            )));
        }
        if let Some(spec) = meta["KeySpec"].as_str()
            && spec != "SYMMETRIC_DEFAULT"
        {
            return Err(err(format!("key {arn} is {spec}, not SYMMETRIC_DEFAULT")));
        }
        Ok(arn.to_owned())
    }
}

fn key_arn(key_id: &str) -> Result<&str> {
    key_id
        .strip_prefix("aws:")
        .filter(|arn| arn.starts_with("arn:"))
        .ok_or_else(|| err(format!("{key_id} is not an AWS KMS key id")))
}

#[async_trait]
impl KeyProvider for AwsKms {
    fn name(&self) -> &'static str {
        PROVIDER
    }

    async fn current_key_id(&self) -> Result<String> {
        Ok(format!("aws:{}", self.check().await?))
    }

    async fn wrap(&self, data_key: &[u8; 32], aad: &[u8]) -> Result<WrappedKey> {
        #[derive(Serialize)]
        #[serde(rename_all = "PascalCase")]
        struct Encrypt<'a> {
            key_id: &'a str,
            plaintext: &'a str,
            encryption_context: Value,
        }
        let plaintext = Zeroizing::new(B64.encode(data_key));
        let out = self
            .call(
                "Encrypt",
                &Encrypt {
                    key_id: &self.key_id,
                    plaintext: &plaintext,
                    encryption_context: context(aad),
                },
                true,
            )
            .await?
            .json("aws kms")?;
        let wrapped = out["CiphertextBlob"]
            .as_str()
            .and_then(|c| B64.decode(c).ok())
            .ok_or_else(|| err("no CiphertextBlob in Encrypt response"))?;
        let arn = out["KeyId"]
            .as_str()
            .filter(|k| k.starts_with("arn:"))
            .ok_or_else(|| err("no key ARN in Encrypt response"))?;
        Ok(WrappedKey {
            key_id: format!("aws:{arn}"),
            wrapped,
        })
    }

    async fn unwrap(&self, key: &WrappedKey, aad: &[u8]) -> Result<[u8; 32]> {
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct Decrypted<'a> {
            // Borrowed from the zeroizing response body (base64 has no escapes).
            #[serde(borrow)]
            plaintext: Cow<'a, str>,
            #[serde(borrow)]
            key_id: Option<Cow<'a, str>>,
        }
        let arn = key_arn(&key.key_id)?;
        let reply = self
            .call(
                "Decrypt",
                &json!({
                    "KeyId": arn,
                    "CiphertextBlob": B64.encode(&key.wrapped),
                    "EncryptionContext": context(aad),
                }),
                true,
            )
            .await?;
        let out: Decrypted<'_> = serde_json::from_str(&reply.body)
            .map_err(|e| err(format!("malformed Decrypt response: {e}")))?;
        let plaintext = Zeroizing::new(
            B64.decode(out.plaintext.as_bytes())
                .map_err(|_| err("Plaintext in Decrypt response is not base64"))?,
        );
        if out.key_id.is_some_and(|used| used != arn) {
            return Err(err("data key was decrypted with an unexpected key"));
        }
        plaintext
            .as_slice()
            .try_into()
            .map_err(|_| err("data key has the wrong length"))
    }

    async fn rotate(&self) -> Result<String> {
        let arn = self.check().await?;
        // Not idempotent: retried only when throttled.
        self.call("RotateKeyOnDemand", &json!({ "KeyId": arn }), false)
            .await?;
        let id = format!("aws:{arn}");
        tracing::warn!(
            key_id = %id,
            "rotated the AWS KMS key material; the key id is unchanged and AWS decrypts older data keys transparently"
        );
        Ok(id)
    }

    async fn health(&self) -> Result<()> {
        http::probe(PROVIDER, async { self.check().await.map(|_| ()) }).await
    }
}

#[cfg(test)]
mod tests;
