//! OAuth access tokens for Cloud KMS.
//!
//! Sources, first match wins:
//! 1. a credentials JSON given in the configuration (a `Secret`, normally set
//!    through the environment) or a credentials file;
//! 2. `GOOGLE_APPLICATION_CREDENTIALS`;
//! 3. the gcloud application-default credentials file;
//! 4. the metadata server (GCE, GKE Workload Identity, Cloud Run), at
//!    `GCE_METADATA_HOST` or `metadata.google.internal`.
//!
//! Service accounts use the JWT bearer grant (RFC 7523): a JWT signed with
//! RS256 by `ring` is exchanged at the account's `token_uri`. Authorized-user
//! files use their refresh token. Tokens are cached and refreshed five
//! minutes before they expire; they and the private key live in zeroizing
//! buffers and are never logged.

use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64URL;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use ring::signature::{RSA_PKCS1_SHA256, RsaKeyPair};
use serde::Deserialize;
use serde_json::json;
use storage_core::errors::{Result, StorageError};
use zeroize::Zeroizing;

use crate::env::Env;
use crate::http::{self, Rejection, Retry, RetryPolicy, retry_for_status};

pub(crate) const SCOPE: &str = "https://www.googleapis.com/auth/cloudkms";
const REFRESH_MARGIN: Duration = Duration::from_secs(300);
const METADATA_DEFAULT: &str = "http://metadata.google.internal";
const GOOGLE_TOKEN_URI: &str = "https://oauth2.googleapis.com/token";

const FORM: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

/// Where the service credentials come from.
#[derive(Clone, Default)]
pub enum GcpCredentials {
    /// The contents of a credentials JSON file (service account or
    /// authorized user).
    Json(Zeroizing<String>),
    /// A credentials JSON file.
    File(PathBuf),
    /// Application default credentials: `GOOGLE_APPLICATION_CREDENTIALS`,
    /// the gcloud file, then the metadata server.
    #[default]
    Default,
}

impl std::fmt::Debug for GcpCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Json(_) => f.write_str("Json(<redacted>)"),
            Self::File(path) => f.debug_tuple("File").field(path).finish(),
            Self::Default => f.write_str("Default"),
        }
    }
}

fn err(message: impl Into<String>) -> StorageError {
    StorageError::internal(format!("gcp credentials: {}", message.into()))
}

enum Source {
    ServiceAccount {
        email: String,
        key: Box<RsaKeyPair>,
        key_id: Option<String>,
        token_uri: String,
    },
    AuthorizedUser {
        client_id: String,
        client_secret: Zeroizing<String>,
        refresh_token: Zeroizing<String>,
        token_uri: String,
    },
    Metadata {
        endpoint: String,
    },
}

#[derive(Deserialize)]
struct CredentialsFile {
    #[serde(rename = "type")]
    kind: String,
    client_email: Option<String>,
    private_key: Option<String>,
    private_key_id: Option<String>,
    client_id: Option<String>,
    client_secret: Option<String>,
    refresh_token: Option<String>,
    token_uri: Option<String>,
}

fn parse_credentials(json: &str) -> Result<Source> {
    let file: CredentialsFile =
        serde_json::from_str(json).map_err(|e| err(format!("malformed credentials JSON: {e}")))?;
    // Secrets move (not copy) into zeroizing buffers.
    let private_key = file.private_key.map(Zeroizing::new);
    let client_secret = file.client_secret.map(Zeroizing::new);
    let refresh_token = file.refresh_token.map(Zeroizing::new);
    let token_uri = file.token_uri.unwrap_or_else(|| GOOGLE_TOKEN_URI.into());
    if !(token_uri.starts_with("https://") || token_uri.starts_with("http://")) {
        return Err(err("token_uri is not an http(s) URL"));
    }
    match file.kind.as_str() {
        "service_account" => {
            let email = file
                .client_email
                .ok_or_else(|| err("service account without client_email"))?;
            let pem = private_key.ok_or_else(|| err("service account without private_key"))?;
            use rustls::pki_types::PrivatePkcs8KeyDer;
            use rustls::pki_types::pem::PemObject;
            let der = PrivatePkcs8KeyDer::from_pem_slice(pem.as_bytes())
                .map_err(|_| err("private_key is not a PKCS#8 PEM key"))?;
            let key = RsaKeyPair::from_pkcs8(der.secret_pkcs8_der())
                .map_err(|e| err(format!("private_key is not a usable RSA key: {e}")))?;
            Ok(Source::ServiceAccount {
                email,
                key: Box::new(key),
                key_id: file.private_key_id,
                token_uri,
            })
        }
        "authorized_user" => Ok(Source::AuthorizedUser {
            client_id: file
                .client_id
                .ok_or_else(|| err("authorized user without client_id"))?,
            client_secret: client_secret
                .ok_or_else(|| err("authorized user without client_secret"))?,
            refresh_token: refresh_token
                .ok_or_else(|| err("authorized user without refresh_token"))?,
            token_uri,
        }),
        other => Err(err(format!(
            "credentials of type '{other}' are not supported (use a service account key, \
             application-default user credentials or the metadata server)"
        ))),
    }
}

fn read_file(path: &std::path::Path) -> Result<Zeroizing<String>> {
    std::fs::read_to_string(path)
        .map(Zeroizing::new)
        .map_err(|e| err(format!("{}: {e}", path.display())))
}

struct Token {
    value: Zeroizing<String>,
    refresh_at: Instant,
}

pub(crate) struct Auth {
    source: Source,
    http: reqwest::Client,
    retry: RetryPolicy,
    cached: std::sync::Mutex<Option<Token>>,
    refresh: tokio::sync::Mutex<()>,
}

fn classify(status: reqwest::StatusCode, body: &str) -> Rejection {
    let retry = retry_for_status(status);
    // OAuth error bodies (`error`, `error_description`) hold no secrets.
    let message = format!("gcp credentials: {status} {}", http::quote(body));
    Rejection {
        retry,
        error: if retry == Retry::Never {
            StorageError::internal(message)
        } else {
            StorageError::Unavailable(message)
        },
    }
}

impl Auth {
    pub fn new(
        credentials: &GcpCredentials,
        metadata_endpoint: Option<&str>,
        env: &Env,
        http: reqwest::Client,
        retry: RetryPolicy,
    ) -> Result<Self> {
        let source = match credentials {
            GcpCredentials::Json(json) => parse_credentials(json)?,
            GcpCredentials::File(path) => parse_credentials(&read_file(path)?)?,
            GcpCredentials::Default => {
                let well_known = env
                    .get("CLOUDSDK_CONFIG")
                    .map(PathBuf::from)
                    .or_else(|| env.home().map(|h| h.join(".config").join("gcloud")))
                    .map(|dir| dir.join("application_default_credentials.json"));
                if let Some(path) = env.get("GOOGLE_APPLICATION_CREDENTIALS") {
                    parse_credentials(&read_file(path.as_ref())?)?
                } else if let Some(path) = well_known.filter(|p| p.is_file()) {
                    parse_credentials(&read_file(&path)?)?
                } else {
                    let endpoint = metadata_endpoint
                        .map(str::to_owned)
                        .or_else(|| env.get("GCE_METADATA_HOST").map(|h| format!("http://{h}")))
                        .unwrap_or_else(|| METADATA_DEFAULT.into());
                    Source::Metadata {
                        endpoint: endpoint.trim_end_matches('/').to_owned(),
                    }
                }
            }
        };
        Ok(Self {
            source,
            http,
            retry,
            cached: std::sync::Mutex::new(None),
            refresh: tokio::sync::Mutex::new(()),
        })
    }

    /// `service_account`, `authorized_user` or `metadata`.
    pub fn kind(&self) -> &'static str {
        match self.source {
            Source::ServiceAccount { .. } => "service_account",
            Source::AuthorizedUser { .. } => "authorized_user",
            Source::Metadata { .. } => "metadata",
        }
    }

    fn cached(&self) -> Option<Zeroizing<String>> {
        self.cached
            .lock()
            .expect("token cache poisoned")
            .as_ref()
            .filter(|t| Instant::now() < t.refresh_at)
            .map(|t| t.value.clone())
    }

    /// A valid access token (cached until five minutes before expiry).
    pub async fn token(&self) -> Result<Zeroizing<String>> {
        if let Some(token) = self.cached() {
            return Ok(token);
        }
        let _refreshing = self.refresh.lock().await;
        if let Some(token) = self.cached() {
            return Ok(token);
        }
        let (value, lifetime) = self.fetch().await?;
        let refresh_at = Instant::now() + lifetime.saturating_sub(REFRESH_MARGIN);
        *self.cached.lock().expect("token cache poisoned") = Some(Token {
            value: value.clone(),
            refresh_at,
        });
        Ok(value)
    }

    /// Forget the cached token (the service rejected it).
    pub fn invalidate(&self) {
        *self.cached.lock().expect("token cache poisoned") = None;
    }

    async fn fetch(&self) -> Result<(Zeroizing<String>, Duration)> {
        let reply = match &self.source {
            Source::ServiceAccount {
                email,
                key,
                key_id,
                token_uri,
            } => {
                let assertion = jwt(email, key, key_id.as_deref(), token_uri)?;
                let body = Zeroizing::new(format!(
                    "grant_type={}&assertion={}",
                    utf8_percent_encode("urn:ietf:params:oauth:grant-type:jwt-bearer", FORM),
                    assertion.as_str()
                ));
                self.post_form(token_uri, &body).await?
            }
            Source::AuthorizedUser {
                client_id,
                client_secret,
                refresh_token,
                token_uri,
            } => {
                let body = Zeroizing::new(format!(
                    "grant_type=refresh_token&client_id={}&client_secret={}&refresh_token={}",
                    utf8_percent_encode(client_id, FORM),
                    utf8_percent_encode(client_secret, FORM),
                    utf8_percent_encode(refresh_token, FORM),
                ));
                self.post_form(token_uri, &body).await?
            }
            Source::Metadata { endpoint } => {
                let url = format!(
                    "{endpoint}/computeMetadata/v1/instance/service-accounts/default/token"
                );
                http::send(
                    "gcp",
                    "token",
                    self.retry,
                    true,
                    || async {
                        Ok(self
                            .http
                            .get(&url)
                            .header("metadata-flavor", "Google")
                            .timeout(Duration::from_secs(5)))
                    },
                    classify,
                )
                .await?
            }
        };
        #[derive(Deserialize)]
        struct TokenResponse {
            access_token: String,
            expires_in: Option<u64>,
        }
        let parsed: TokenResponse = serde_json::from_str(&reply.body)
            .map_err(|e| err(format!("malformed token response: {e}")))?;
        let token = Zeroizing::new(parsed.access_token);
        if token.is_empty() || token.bytes().any(|b| b.is_ascii_control() || b == b' ') {
            return Err(err("unusable access token in token response"));
        }
        Ok((
            token,
            Duration::from_secs(parsed.expires_in.unwrap_or(3600).clamp(60, 86_400)),
        ))
    }

    async fn post_form(&self, url: &str, body: &Zeroizing<String>) -> Result<http::Reply> {
        http::send(
            "gcp",
            "token",
            self.retry,
            true,
            || async {
                Ok(self
                    .http
                    .post(url)
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(body.as_bytes().to_vec()))
            },
            classify,
        )
        .await
    }
}

/// A service-account assertion (RFC 7523): RS256 over
/// `base64url(header).base64url(claims)`, valid for one hour.
fn jwt(
    email: &str,
    key: &RsaKeyPair,
    key_id: Option<&str>,
    audience: &str,
) -> Result<Zeroizing<String>> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| err("system clock before 1970"))?
        .as_secs();
    let mut header = json!({ "alg": "RS256", "typ": "JWT" });
    if let Some(kid) = key_id {
        header["kid"] = json!(kid);
    }
    let claims = json!({
        "iss": email,
        "scope": SCOPE,
        "aud": audience,
        "iat": now,
        "exp": now + 3600,
    });
    let mut message = format!(
        "{}.{}",
        B64URL.encode(header.to_string()),
        B64URL.encode(claims.to_string())
    );
    let mut signature = vec![0u8; key.public().modulus_len()];
    key.sign(
        &RSA_PKCS1_SHA256,
        &ring::rand::SystemRandom::new(),
        message.as_bytes(),
        &mut signature,
    )
    .map_err(|_| err("cannot sign the token request"))?;
    message.push('.');
    message.push_str(&B64URL.encode(&signature));
    Ok(Zeroizing::new(message))
}
