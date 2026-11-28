//! AWS credentials: the standard provider chain, in the SDKs' order.
//!
//! 1. explicit keys from the configuration (`Secret` values, normally set
//!    through the environment);
//! 2. `AWS_ACCESS_KEY_ID` / `AWS_SECRET_ACCESS_KEY` / `AWS_SESSION_TOKEN`;
//! 3. static keys of the profile (`profile`, `AWS_PROFILE` or `default`) in
//!    the shared credentials and config files;
//! 4. web identity (`AWS_WEB_IDENTITY_TOKEN_FILE` + `AWS_ROLE_ARN`: EKS IRSA)
//!    through STS `AssumeRoleWithWebIdentity`;
//! 5. the container endpoint (`AWS_CONTAINER_CREDENTIALS_RELATIVE_URI` on
//!    ECS, `AWS_CONTAINER_CREDENTIALS_FULL_URI` + authorization token on EKS
//!    Pod Identity);
//! 6. the EC2 instance role through IMDSv2 (unless
//!    `AWS_EC2_METADATA_DISABLED=true`).
//!
//! Temporary credentials are cached and refreshed five minutes before they
//! expire. Secrets are held in zeroizing buffers and never logged.

use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use aws_credential_types::Credentials;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde::Deserialize;
use storage_core::errors::{Result, StorageError};
use zeroize::Zeroizing;

use crate::env::Env;
use crate::http::{self, Rejection, RetryPolicy, retry_for_status};

const REFRESH_MARGIN: Duration = Duration::from_secs(300);
const IMDS_DEFAULT: &str = "http://169.254.169.254";
const ECS_HOST: &str = "http://169.254.170.2";

/// RFC 3986 unreserved characters stay as they are in form values.
const FORM: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

/// Where credentials may come from besides the environment.
#[derive(Clone, Default)]
pub struct AwsCredentialsConfig {
    /// Static keys; prefer the standard chain (roles) over keys.
    pub access_key_id: Option<String>,
    pub secret_access_key: Option<Zeroizing<String>>,
    pub session_token: Option<Zeroizing<String>>,
    /// Shared config profile (default `AWS_PROFILE`, then `default`).
    pub profile: Option<String>,
    /// STS endpoint for web identity (default `https://sts.{region}.amazonaws.com`).
    pub sts_endpoint: Option<String>,
    /// IMDS endpoint (default `AWS_EC2_METADATA_SERVICE_ENDPOINT`, then
    /// `http://169.254.169.254`).
    pub imds_endpoint: Option<String>,
}

impl std::fmt::Debug for AwsCredentialsConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AwsCredentialsConfig")
            .field("access_key_id", &self.access_key_id)
            .field("profile", &self.profile)
            .field("sts_endpoint", &self.sts_endpoint)
            .field("imds_endpoint", &self.imds_endpoint)
            .finish_non_exhaustive()
    }
}

fn err(message: impl Into<String>) -> StorageError {
    StorageError::internal(format!("aws credentials: {}", message.into()))
}

fn classify(status: reqwest::StatusCode, body: &str) -> Rejection {
    let retry = retry_for_status(status);
    let message = format!("aws credentials: {status} {}", http::quote(body));
    Rejection {
        retry,
        error: if retry == http::Retry::Never {
            StorageError::internal(message)
        } else {
            StorageError::Unavailable(message)
        },
    }
}

/// The credential chain with its cache.
pub(crate) struct CredentialChain {
    config: AwsCredentialsConfig,
    env: Env,
    region: String,
    http: reqwest::Client,
    retry: RetryPolicy,
    cached: std::sync::Mutex<Option<Credentials>>,
    refresh: tokio::sync::Mutex<()>,
}

fn fresh(credentials: &Credentials) -> bool {
    credentials
        .expiry()
        .is_none_or(|expiry| expiry > SystemTime::now() + REFRESH_MARGIN)
}

impl CredentialChain {
    pub fn new(
        config: AwsCredentialsConfig,
        env: Env,
        region: String,
        http: reqwest::Client,
        retry: RetryPolicy,
    ) -> Result<Self> {
        if config.access_key_id.is_some() != config.secret_access_key.is_some() {
            return Err(err(
                "access_key_id and secret_access_key must be set together",
            ));
        }
        Ok(Self {
            config,
            env,
            region,
            http,
            retry,
            cached: std::sync::Mutex::new(None),
            refresh: tokio::sync::Mutex::new(()),
        })
    }

    /// Current credentials, refreshed when they are about to expire.
    pub async fn get(&self) -> Result<Credentials> {
        if let Some(c) = self.cached().filter(fresh) {
            return Ok(c);
        }
        let _refreshing = self.refresh.lock().await;
        if let Some(c) = self.cached().filter(fresh) {
            return Ok(c);
        }
        let credentials = self.resolve().await?;
        *self.cached.lock().expect("credential cache poisoned") = Some(credentials.clone());
        Ok(credentials)
    }

    /// Forget cached credentials (the service called them expired).
    pub fn invalidate(&self) {
        *self.cached.lock().expect("credential cache poisoned") = None;
    }

    fn cached(&self) -> Option<Credentials> {
        self.cached
            .lock()
            .expect("credential cache poisoned")
            .clone()
    }

    async fn resolve(&self) -> Result<Credentials> {
        if let (Some(id), Some(secret)) =
            (&self.config.access_key_id, &self.config.secret_access_key)
        {
            return Ok(Credentials::new(
                id.as_str(),
                secret.as_str(),
                self.config.session_token.as_ref().map(|t| t.to_string()),
                None,
                "jafari-config",
            ));
        }
        if let (Some(id), Some(secret)) = (
            self.env.get("AWS_ACCESS_KEY_ID"),
            self.env.get("AWS_SECRET_ACCESS_KEY").map(Zeroizing::new),
        ) {
            return Ok(Credentials::new(
                id,
                secret.as_str(),
                self.env.get("AWS_SESSION_TOKEN"),
                None,
                "jafari-env",
            ));
        }
        if let Some(credentials) = self.profile_credentials()? {
            return Ok(credentials);
        }
        if let (Some(token_file), Some(role_arn)) = (
            self.env.get("AWS_WEB_IDENTITY_TOKEN_FILE"),
            self.env.get("AWS_ROLE_ARN"),
        ) {
            return self.web_identity(&token_file, &role_arn).await;
        }
        if let Some(credentials) = self.container_credentials().await? {
            return Ok(credentials);
        }
        if self
            .env
            .get("AWS_EC2_METADATA_DISABLED")
            .is_some_and(|v| v.eq_ignore_ascii_case("true"))
        {
            return Err(err(
                "no credentials found (environment, profile, web identity, container; IMDS disabled)",
            ));
        }
        self.instance_credentials().await.map_err(|e| {
            err(format!(
                "no credentials found (environment, profile, web identity, container, instance role: {e})"
            ))
        })
    }

    fn profile_credentials(&self) -> Result<Option<Credentials>> {
        let explicit = self
            .config
            .profile
            .clone()
            .or_else(|| self.env.get("AWS_PROFILE"));
        let name = explicit.clone().unwrap_or_else(|| "default".into());
        let home = self.env.home();
        let credentials_file = self
            .env
            .get("AWS_SHARED_CREDENTIALS_FILE")
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|h| h.join(".aws").join("credentials")));
        let config_file = self
            .env
            .get("AWS_CONFIG_FILE")
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|h| h.join(".aws").join("config")));
        let config_section = if name == "default" {
            "default".to_owned()
        } else {
            format!("profile {name}")
        };
        let mut found = false;
        for (file, section) in [
            (credentials_file, name.clone()),
            (config_file, config_section),
        ] {
            let Some(text) = file.and_then(|f| std::fs::read_to_string(f).ok()) else {
                continue;
            };
            let text = Zeroizing::new(text);
            let Some(entries) = ini_section(&text, &section) else {
                continue;
            };
            found = true;
            let get = |key: &str| {
                entries
                    .iter()
                    .find(|(k, _)| k == key)
                    .map(|(_, v)| v.to_string())
            };
            if let (Some(id), Some(secret)) = (
                get("aws_access_key_id"),
                get("aws_secret_access_key").map(Zeroizing::new),
            ) {
                return Ok(Some(Credentials::new(
                    id,
                    secret.as_str(),
                    get("aws_session_token"),
                    None,
                    "jafari-profile",
                )));
            }
        }
        match explicit {
            Some(name) if !found => Err(err(format!("profile '{name}' not found"))),
            Some(name) => Err(err(format!(
                "profile '{name}' has no static keys (role, SSO and process profiles are not supported; \
                 use web identity, the container or instance role instead)"
            ))),
            None => Ok(None),
        }
    }

    async fn web_identity(&self, token_file: &str, role_arn: &str) -> Result<Credentials> {
        let token = Zeroizing::new(
            std::fs::read_to_string(token_file)
                .map_err(|e| err(format!("web identity token file: {e}")))?,
        );
        let session = self
            .env
            .get("AWS_ROLE_SESSION_NAME")
            .unwrap_or_else(|| "jafari-storage".into());
        let endpoint = self
            .config
            .sts_endpoint
            .clone()
            .or_else(|| self.env.get("AWS_ENDPOINT_URL_STS"))
            .unwrap_or_else(|| format!("https://sts.{}.amazonaws.com", self.region));
        let url = format!("{}/", endpoint.trim_end_matches('/'));
        let body = Zeroizing::new(format!(
            "Action=AssumeRoleWithWebIdentity&Version=2011-06-15&RoleArn={}&RoleSessionName={}&WebIdentityToken={}",
            utf8_percent_encode(role_arn, FORM),
            utf8_percent_encode(&session, FORM),
            utf8_percent_encode(token.trim(), FORM),
        ));
        let reply = http::send(
            "aws",
            "AssumeRoleWithWebIdentity",
            self.retry,
            true,
            || async {
                Ok(self
                    .http
                    .post(&url)
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(body.as_bytes().to_vec()))
            },
            classify,
        )
        .await?;
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct Response {
            assume_role_with_web_identity_result: StsResult,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct StsResult {
            credentials: TemporaryCredentials,
        }
        let parsed: Response = quick_xml::de::from_str(&reply.body)
            .map_err(|e| err(format!("malformed STS response: {e}")))?;
        parsed
            .assume_role_with_web_identity_result
            .credentials
            .into_credentials("jafari-web-identity")
    }

    async fn container_credentials(&self) -> Result<Option<Credentials>> {
        let url = if let Some(relative) = self.env.get("AWS_CONTAINER_CREDENTIALS_RELATIVE_URI") {
            format!("{ECS_HOST}{relative}")
        } else if let Some(full) = self.env.get("AWS_CONTAINER_CREDENTIALS_FULL_URI") {
            if !allowed_container_uri(&full) {
                return Err(err(
                    "AWS_CONTAINER_CREDENTIALS_FULL_URI must be https or a loopback / container host",
                ));
            }
            full
        } else {
            return Ok(None);
        };
        let authorization = match self.env.get("AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE") {
            Some(file) => Some(Zeroizing::new(
                std::fs::read_to_string(file)
                    .map_err(|e| err(format!("container authorization token file: {e}")))?
                    .trim()
                    .to_owned(),
            )),
            None => self
                .env
                .get("AWS_CONTAINER_AUTHORIZATION_TOKEN")
                .map(Zeroizing::new),
        };
        let reply = http::send(
            "aws",
            "ContainerCredentials",
            self.retry,
            true,
            || async {
                let mut request = self.http.get(&url);
                if let Some(token) = &authorization {
                    request = request.header("authorization", token.as_str());
                }
                Ok(request)
            },
            classify,
        )
        .await?;
        let parsed: TemporaryCredentials = serde_json::from_str(&reply.body)
            .map_err(|e| err(format!("malformed container credentials: {e}")))?;
        parsed.into_credentials("jafari-container").map(Some)
    }

    async fn instance_credentials(&self) -> Result<Credentials> {
        let endpoint = self
            .config
            .imds_endpoint
            .clone()
            .or_else(|| self.env.get("AWS_EC2_METADATA_SERVICE_ENDPOINT"))
            .unwrap_or_else(|| IMDS_DEFAULT.into());
        let base = endpoint.trim_end_matches('/');
        // IMDS is local: one quick attempt per step, no long backoff.
        let policy = RetryPolicy {
            max_attempts: 2,
            ..self.retry
        };
        let token_url = format!("{base}/latest/api/token");
        let token = http::send(
            "aws",
            "ImdsToken",
            policy,
            true,
            || async {
                Ok(self
                    .http
                    .put(&token_url)
                    .header("x-aws-ec2-metadata-token-ttl-seconds", "21600")
                    .timeout(Duration::from_secs(2)))
            },
            classify,
        )
        .await?
        .body;
        let token = token.trim();
        let roles_url = format!("{base}/latest/meta-data/iam/security-credentials/");
        let roles = http::send(
            "aws",
            "ImdsRole",
            policy,
            true,
            || async {
                Ok(self
                    .http
                    .get(&roles_url)
                    .header("x-aws-ec2-metadata-token", token)
                    .timeout(Duration::from_secs(2)))
            },
            classify,
        )
        .await?
        .body;
        let role = roles
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .ok_or_else(|| err("the instance has no IAM role"))?
            .to_owned();
        if role.contains('/') || role.contains("..") {
            return Err(err("unexpected IAM role name from IMDS"));
        }
        let credentials_url = format!("{roles_url}{role}");
        let reply = http::send(
            "aws",
            "ImdsCredentials",
            policy,
            true,
            || async {
                Ok(self
                    .http
                    .get(&credentials_url)
                    .header("x-aws-ec2-metadata-token", token)
                    .timeout(Duration::from_secs(2)))
            },
            classify,
        )
        .await?;
        let parsed: TemporaryCredentials = serde_json::from_str(&reply.body)
            .map_err(|e| err(format!("malformed instance credentials: {e}")))?;
        parsed.into_credentials("jafari-imds")
    }
}

/// Credentials as STS, the container endpoint and IMDS return them.
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct TemporaryCredentials {
    access_key_id: String,
    secret_access_key: String,
    #[serde(alias = "SessionToken")]
    token: Option<String>,
    expiration: Option<String>,
}

impl TemporaryCredentials {
    fn into_credentials(self, source: &'static str) -> Result<Credentials> {
        let expiry = match &self.expiration {
            Some(at) => Some(SystemTime::from(
                chrono::DateTime::parse_from_rfc3339(at.trim())
                    .map_err(|e| err(format!("bad expiration '{at}': {e}")))?,
            )),
            None => None,
        };
        // Moved, not copied, into zeroizing buffers.
        let secret = Zeroizing::new(self.secret_access_key);
        let token = self.token.map(Zeroizing::new);
        Ok(Credentials::new(
            self.access_key_id,
            secret.as_str(),
            token.as_ref().map(|t| t.to_string()),
            expiry,
            source,
        ))
    }
}

/// Full container URIs must not send the authorization token to an
/// arbitrary plain-HTTP host.
fn allowed_container_uri(uri: &str) -> bool {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
    let Ok(url) = reqwest::Url::parse(uri) else {
        return false;
    };
    let host = url.host_str().unwrap_or_default();
    match url.scheme() {
        "https" => true,
        "http" if host == "localhost" => true,
        "http" => match host.trim_matches(['[', ']']).parse::<IpAddr>() {
            Ok(IpAddr::V4(ip)) => {
                ip.is_loopback()
                    || ip == Ipv4Addr::new(169, 254, 170, 2)
                    || ip == Ipv4Addr::new(169, 254, 170, 23)
            }
            Ok(IpAddr::V6(ip)) => {
                ip.is_loopback() || ip == Ipv6Addr::new(0xfd00, 0xec2, 0, 0, 0, 0, 0, 0x23)
            }
            Err(_) => false,
        },
        _ => false,
    }
}

/// The `key = value` entries of `[section]` in an INI file.
fn ini_section<'a>(text: &'a str, section: &str) -> Option<Vec<(String, &'a str)>> {
    let mut current: Option<&str> = None;
    let mut found = false;
    let mut entries = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            current = Some(name.trim());
            found |= current == Some(section);
            continue;
        }
        if current != Some(section) {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            entries.push((key.trim().to_ascii_lowercase(), value.trim()));
        }
    }
    found.then_some(entries)
}
