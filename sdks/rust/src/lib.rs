//! # Jafari Storage SDK for Rust
//!
//! A client for the Jafari Transfer Protocol (JTP) — the parts of Jafari
//! Storage that S3 cannot express. Use any S3 SDK for plain object access;
//! use this one for:
//!
//! * **delta transfer** — upload only the content-defined chunks the
//!   server lacks ([`Client::upload_delta`]), download only the chunks you
//!   do not have ([`Client::download_delta`]);
//! * **resumable uploads** that survive restarts ([`Client::resumable`]);
//! * **media**: intent registry, manifests (placeholders, renditions) and
//!   presigned adaptive-delivery URLs ([`Client::delivery_url`]);
//! * **prefetch budgets** ([`Client::prefetch_budget`]);
//! * **search** with cursor pagination ([`Client::search_page`]) and
//!   object **health passports** ([`Client::object_health`]).
//!
//! Requests are signed with AWS SigV4 (service `s3`), so ordinary access
//! keys work.

pub mod cdc;

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use aws_sigv4::http_request::{
    PayloadChecksumKind, PercentEncodingMode, SignableBody, SignableRequest, SignatureLocation,
    SigningSettings, UriPathNormalizationMode, sign,
};
use aws_sigv4::sign::v4;
use futures::StreamExt;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub use cdc::Profile;

/// Characters kept as is in object keys (path segments).
const KEY: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'/')
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');
const QUERY: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The server answered with a JTP error body.
    #[error("{status} {code}: {message}")]
    Api {
        status: u16,
        code: String,
        message: String,
        request_id: Option<String>,
        retryable: bool,
    },
    #[error("transport: {0}")]
    Transport(String),
    #[error("{0}")]
    Invalid(String),
}

pub type Result<T> = std::result::Result<T, Error>;

/// Connection settings.
#[derive(Clone)]
pub struct Config {
    /// `https://storage.example.com` (data plane).
    pub endpoint: String,
    pub region: String,
    pub access_key: String,
    pub secret_key: String,
    /// Chunks uploaded or downloaded at once.
    pub concurrency: usize,
    pub profile: Profile,
}

impl Config {
    pub fn new(endpoint: &str, access_key: &str, secret_key: &str) -> Self {
        Self {
            endpoint: endpoint.trim_end_matches('/').to_owned(),
            region: "us-east-1".into(),
            access_key: access_key.into(),
            secret_key: secret_key.into(),
            concurrency: 4,
            profile: Profile::DEFAULT,
        }
    }
}

/// Object attributes for writes.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WriteOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub intent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_control: Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub tags: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ChunkRef {
    pub hash: String,
    pub size: u64,
}

/// Outcome of a delta upload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeltaUpload {
    pub etag: String,
    pub version_id: Option<String>,
    pub size: u64,
    pub chunks: usize,
    /// Chunks (and bytes) actually sent; the rest were already stored.
    pub uploaded_chunks: usize,
    pub uploaded_bytes: u64,
}

/// Outcome of a delta download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeltaDownload {
    pub data: Vec<u8>,
    pub version_id: String,
    pub fetched_bytes: u64,
    pub reused_bytes: u64,
}

/// Client hints for adaptive delivery.
#[derive(Debug, Clone, Default)]
pub struct DeliveryOptions {
    pub width: Option<u32>,
    pub dpr: Option<f64>,
    pub formats: Vec<String>,
    pub variant: Option<String>,
    pub version_id: Option<String>,
    pub max_bytes: Option<u64>,
    /// Validity of the presigned URL.
    pub expires: Duration,
}

/// Search parameters.
#[derive(Debug, Clone, Default)]
pub struct SearchOptions {
    pub bucket: Option<String>,
    pub prefix: Option<String>,
    /// `text` (alias `keyword`), `semantic` or `hybrid`.
    pub mode: Option<String>,
    /// Content-type prefix (`image/`).
    pub content_type: Option<String>,
    pub intent: Option<String>,
    /// Results per page, 1–100 (default 20).
    pub limit: Option<u32>,
    /// Cursor from [`SearchPage::next`] to continue a query.
    pub after: Option<String>,
}

/// One page of search results.
#[derive(Debug, Clone, Deserialize)]
pub struct SearchPage {
    pub results: Vec<SearchResult>,
    /// Pass as [`SearchOptions::after`] for the next page; `None` on the last.
    pub next: Option<String>,
}

/// One search result.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchResult {
    pub bucket: String,
    pub key: String,
    pub version_id: String,
    pub content_type: Option<String>,
    #[serde(default)]
    pub intent: Option<String>,
    pub size: u64,
    #[serde(default)]
    pub last_modified: Option<String>,
    pub score: f64,
    pub snippet: Option<String>,
}

/// The server's prefetch budget for the current load.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrefetchBudget {
    pub bytes_per_minute: u64,
    pub concurrency: u32,
    pub ttl_seconds: u64,
}

/// Sorted, percent-encoded query string.
fn query_string(mut params: Vec<(&str, String)>) -> String {
    params.sort();
    params
        .iter()
        .map(|(k, v)| format!("{k}={}", utf8_percent_encode(v, QUERY)))
        .collect::<Vec<_>>()
        .join("&")
}

#[derive(Clone)]
pub struct Client {
    config: Arc<Config>,
    http: reqwest::Client,
}

fn tls() -> rustls::ClientConfig {
    let mut roots = rustls::RootCertStore::empty();
    for cert in rustls_native_certs::load_native_certs().certs {
        let _ = roots.add(cert);
    }
    rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()
        .expect("ring supports the default versions")
        .with_root_certificates(roots)
        .with_no_client_auth()
}

impl Client {
    pub fn new(config: Config) -> Result<Self> {
        let http = reqwest::Client::builder()
            .use_preconfigured_tls(tls())
            .build()
            .map_err(|e| Error::Transport(e.to_string()))?;
        Ok(Self {
            config: Arc::new(config),
            http,
        })
    }

    fn settings(location: SignatureLocation, expires: Option<Duration>) -> SigningSettings {
        let mut settings = SigningSettings::default();
        settings.payload_checksum_kind = if location == SignatureLocation::QueryParams {
            PayloadChecksumKind::NoHeader
        } else {
            PayloadChecksumKind::XAmzSha256
        };
        settings.percent_encoding_mode = PercentEncodingMode::Single;
        settings.uri_path_normalization_mode = UriPathNormalizationMode::Disabled;
        settings.signature_location = location;
        settings.expires_in = expires;
        settings
    }

    fn signed(
        &self,
        method: &str,
        url: &str,
        body: &[u8],
        location: SignatureLocation,
        expires: Option<Duration>,
    ) -> Result<http::Request<()>> {
        let identity = aws_credential_types::Credentials::new(
            &self.config.access_key,
            &self.config.secret_key,
            None,
            None,
            "jafari-sdk",
        )
        .into();
        let params = v4::SigningParams::builder()
            .identity(&identity)
            .region(&self.config.region)
            .name("s3")
            .time(SystemTime::now())
            .settings(Self::settings(location, expires))
            .build()
            .map_err(|e| Error::Invalid(e.to_string()))?
            .into();
        let host = url
            .split("://")
            .nth(1)
            .and_then(|r| r.split('/').next())
            .ok_or_else(|| Error::Invalid(format!("bad URL {url}")))?;
        let signable = SignableRequest::new(
            method,
            url,
            [("host", host)].into_iter(),
            // Presigned URLs sign UNSIGNED-PAYLOAD, as S3 does.
            if location == SignatureLocation::QueryParams {
                SignableBody::UnsignedPayload
            } else {
                SignableBody::Bytes(body)
            },
        )
        .map_err(|e| Error::Invalid(e.to_string()))?;
        let (instructions, _) = sign(signable, &params)
            .map_err(|e| Error::Invalid(e.to_string()))?
            .into_parts();
        let mut request = http::Request::builder()
            .method(method)
            .uri(url)
            .body(())
            .map_err(|e| Error::Invalid(e.to_string()))?;
        instructions.apply_to_request_http1x(&mut request);
        Ok(request)
    }

    async fn send(
        &self,
        method: &str,
        path: &str,
        body: Vec<u8>,
        json_body: bool,
    ) -> Result<reqwest::Response> {
        let url = format!("{}{path}", self.config.endpoint);
        let signed = self.signed(method, &url, &body, SignatureLocation::Headers, None)?;
        let mut builder = self.http.request(
            method.parse().map_err(|_| Error::Invalid(method.into()))?,
            &url,
        );
        for (name, value) in signed.headers() {
            if name != "host" {
                builder = builder.header(name, value);
            }
        }
        if json_body {
            builder = builder.header("content-type", "application/json");
        }
        let response = builder
            .body(body)
            .send()
            .await
            .map_err(|e| Error::Transport(e.to_string()))?;
        if response.status().is_success() {
            return Ok(response);
        }
        let status = response.status().as_u16();
        let text = response.text().await.unwrap_or_default();
        let error: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        let e = &error["error"];
        Err(Error::Api {
            status,
            code: e["code"].as_str().unwrap_or("Unknown").to_owned(),
            message: e["message"].as_str().unwrap_or(&text).to_owned(),
            request_id: e["requestId"].as_str().map(str::to_owned),
            retryable: e["retryable"].as_bool().unwrap_or(status >= 500),
        })
    }

    async fn call(&self, method: &str, path: &str, body: Option<Value>) -> Result<Value> {
        let bytes = body.map(|b| b.to_string().into_bytes()).unwrap_or_default();
        let has_body = !bytes.is_empty();
        let response = self.send(method, path, bytes, has_body).await?;
        let text = response
            .text()
            .await
            .map_err(|e| Error::Transport(e.to_string()))?;
        if text.is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_str(&text).map_err(|e| Error::Transport(format!("bad JSON: {e}")))
    }

    fn object_path(prefix: &str, bucket: &str, key: &str) -> String {
        format!(
            "/jtp/v1/{prefix}/{bucket}/{}",
            utf8_percent_encode(key, KEY)
        )
    }

    /// `GET /jtp/v1/capabilities`.
    pub async fn capabilities(&self) -> Result<Value> {
        self.call("GET", "/jtp/v1/capabilities", None).await
    }

    pub async fn intents(&self) -> Result<Value> {
        self.call("GET", "/jtp/v1/intents", None).await
    }

    /// Media manifest: facts, placeholders, renditions.
    pub async fn manifest(&self, bucket: &str, key: &str) -> Result<Value> {
        self.call("GET", &Self::object_path("manifests", bucket, key), None)
            .await
    }

    /// A presigned adaptive-delivery URL (for `<img src>` and the like).
    pub fn delivery_url(
        &self,
        bucket: &str,
        key: &str,
        options: &DeliveryOptions,
    ) -> Result<String> {
        let mut query: Vec<(String, String)> = Vec::new();
        if let Some(w) = options.width {
            query.push(("w".into(), w.to_string()));
        }
        if let Some(d) = options.dpr {
            query.push(("dpr".into(), d.to_string()));
        }
        if !options.formats.is_empty() {
            query.push(("formats".into(), options.formats.join(",")));
        }
        if let Some(v) = &options.variant {
            query.push(("variant".into(), v.clone()));
        }
        if let Some(v) = &options.version_id {
            query.push(("versionId".into(), v.clone()));
        }
        if let Some(m) = options.max_bytes {
            query.push(("maxBytes".into(), m.to_string()));
        }
        let qs: Vec<String> = query
            .iter()
            .map(|(k, v)| format!("{k}={}", utf8_percent_encode(v, QUERY)))
            .collect();
        let mut url = format!(
            "{}{}",
            self.config.endpoint,
            Self::object_path("delivery", bucket, key)
        );
        if !qs.is_empty() {
            url = format!("{url}?{}", qs.join("&"));
        }
        let expires = if options.expires.is_zero() {
            Duration::from_secs(3600)
        } else {
            options.expires
        };
        let signed = self.signed(
            "GET",
            &url,
            &[],
            SignatureLocation::QueryParams,
            Some(expires),
        )?;
        Ok(signed.uri().to_string())
    }

    /// Full-text, semantic or hybrid search over the buckets the caller
    /// may list (`mode`: `text`, `semantic`, `hybrid`; default: the
    /// server's best): the results of one page.
    pub async fn search(&self, query: &str, options: &SearchOptions) -> Result<Vec<SearchResult>> {
        Ok(self.search_page(query, options).await?.results)
    }

    /// One page of a search, with the cursor of the next page.
    pub async fn search_page(&self, query: &str, options: &SearchOptions) -> Result<SearchPage> {
        let mut params = vec![("q", query.to_owned())];
        for (name, value) in [
            ("bucket", &options.bucket),
            ("prefix", &options.prefix),
            ("mode", &options.mode),
            ("type", &options.content_type),
            ("intent", &options.intent),
            ("after", &options.after),
        ] {
            if let Some(v) = value {
                params.push((name, v.clone()));
            }
        }
        if let Some(l) = options.limit {
            params.push(("limit", l.to_string()));
        }
        let value = self
            .call(
                "GET",
                &format!("/jtp/v1/search?{}", query_string(params)),
                None,
            )
            .await?;
        serde_json::from_value(value).map_err(|e| Error::Transport(e.to_string()))
    }

    /// Every result of a search, page by page (up to the server's
    /// `maxResults`).
    pub async fn search_all(
        &self,
        query: &str,
        options: &SearchOptions,
    ) -> Result<Vec<SearchResult>> {
        let mut options = options.clone();
        let mut all = Vec::new();
        loop {
            let page = self.search_page(query, &options).await?;
            all.extend(page.results);
            match page.next {
                Some(next) => options.after = Some(next),
                None => return Ok(all),
            }
        }
    }

    /// The health passport of an object (latest version, or `version_id`):
    /// `status` (`healthy`, `unverified`, `degraded`, `damaged`),
    /// `readable`, `quarantined`, `lastVerified`, `checksum`, `segments`
    /// and `copies` (JTP-SPEC §13).
    pub async fn object_health(
        &self,
        bucket: &str,
        key: &str,
        version_id: Option<&str>,
    ) -> Result<Value> {
        let mut path = Self::object_path("health", bucket, key);
        if let Some(v) = version_id {
            path = format!("{path}?{}", query_string(vec![("versionId", v.to_owned())]));
        }
        self.call("GET", &path, None).await
    }

    pub async fn prefetch_budget(&self) -> Result<PrefetchBudget> {
        let value = self.call("GET", "/jtp/v1/prefetch", None).await?;
        serde_json::from_value(value).map_err(|e| Error::Transport(e.to_string()))
    }

    // ---- delta transfer ---------------------------------------------------

    /// Upload `data` sending only the chunks the server does not hold.
    pub async fn upload_delta(
        &self,
        bucket: &str,
        key: &str,
        data: &[u8],
        options: &WriteOptions,
    ) -> Result<DeltaUpload> {
        let cuts = cdc::chunks(data, self.config.profile);
        let chunks: Vec<ChunkRef> = cuts
            .iter()
            .map(|&(o, l)| ChunkRef {
                hash: blake3::hash(&data[o..o + l]).to_hex().to_string(),
                size: l as u64,
            })
            .collect();
        let mut attempt = 0;
        loop {
            attempt += 1;
            let answer = self
                .call(
                    "POST",
                    "/jtp/v1/chunks/query",
                    Some(json!({ "bucket": bucket, "key": key, "chunks": chunks })),
                )
                .await?;
            let missing: Vec<usize> = answer["missing"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_u64().map(|i| i as usize))
                        .collect()
                })
                .unwrap_or_default();
            // Identical chunks inside one file are uploaded once.
            let mut seen = std::collections::HashSet::new();
            let todo: Vec<usize> = missing
                .into_iter()
                .filter(|&i| seen.insert(chunks[i].hash.clone()))
                .collect();
            let uploaded_bytes: u64 = todo.iter().map(|&i| chunks[i].size).sum();
            let path = |i: usize| {
                format!(
                    "/jtp/v1/chunks/{}?bucket={}&key={}",
                    chunks[i].hash,
                    utf8_percent_encode(bucket, QUERY),
                    utf8_percent_encode(key, QUERY)
                )
            };
            let results: Vec<Result<reqwest::Response>> =
                futures::stream::iter(todo.iter().copied())
                    .map(|i| {
                        let (o, l) = cuts[i];
                        let body = data[o..o + l].to_vec();
                        let path = path(i);
                        async move { self.send("PUT", &path, body, false).await }
                    })
                    .buffer_unordered(self.config.concurrency.max(1))
                    .collect()
                    .await;
            for r in results {
                r?;
            }
            let mut body =
                serde_json::to_value(options).map_err(|e| Error::Invalid(e.to_string()))?;
            body["bucket"] = json!(bucket);
            body["key"] = json!(key);
            body["chunks"] = json!(chunks);
            match self.call("POST", "/jtp/v1/delta/commit", Some(body)).await {
                Ok(done) => {
                    return Ok(DeltaUpload {
                        etag: done["etag"].as_str().unwrap_or_default().to_owned(),
                        version_id: done["versionId"].as_str().map(str::to_owned),
                        size: done["size"].as_u64().unwrap_or_default(),
                        chunks: chunks.len(),
                        uploaded_chunks: todo.len(),
                        uploaded_bytes,
                    });
                }
                // A chunk expired between query and commit: start over once.
                Err(Error::Api { code, .. }) if code == "InvalidPart" && attempt < 3 => continue,
                Err(e) => return Err(e),
            }
        }
    }

    /// Download an object, fetching only the chunks missing from `local`
    /// (typically an older version of the same file).
    pub async fn download_delta(
        &self,
        bucket: &str,
        key: &str,
        local: &[u8],
    ) -> Result<DeltaDownload> {
        let manifest = self
            .call("GET", &Self::object_path("delta", bucket, key), None)
            .await?;
        let version_id = manifest["versionId"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let mut have: HashMap<String, (usize, usize)> = HashMap::new();
        for (o, l) in cdc::chunks(local, self.config.profile) {
            have.insert(blake3::hash(&local[o..o + l]).to_hex().to_string(), (o, l));
        }
        let wanted: Vec<ChunkRef> = serde_json::from_value(manifest["chunks"].clone())
            .map_err(|e| Error::Transport(e.to_string()))?;
        let fetch: Vec<&ChunkRef> = {
            let mut seen = std::collections::HashSet::new();
            wanted
                .iter()
                .filter(|c| !have.contains_key(&c.hash) && seen.insert(c.hash.clone()))
                .collect()
        };
        let fetched: Vec<Result<(String, Vec<u8>)>> = futures::stream::iter(fetch)
            .map(|c| {
                let path = format!(
                    "/jtp/v1/chunks/{}?bucket={}&key={}&versionId={}",
                    c.hash,
                    utf8_percent_encode(bucket, QUERY),
                    utf8_percent_encode(key, QUERY),
                    utf8_percent_encode(&version_id, QUERY)
                );
                async move {
                    let bytes = self
                        .send("GET", &path, Vec::new(), false)
                        .await?
                        .bytes()
                        .await
                        .map_err(|e| Error::Transport(e.to_string()))?;
                    if blake3::hash(&bytes).to_hex().as_str() != c.hash {
                        return Err(Error::Transport(format!(
                            "chunk {} failed verification",
                            c.hash
                        )));
                    }
                    Ok((c.hash.clone(), bytes.to_vec()))
                }
            })
            .buffer_unordered(self.config.concurrency.max(1))
            .collect()
            .await;
        let mut remote: HashMap<String, Vec<u8>> = HashMap::new();
        let mut fetched_bytes = 0;
        for r in fetched {
            let (hash, bytes) = r?;
            fetched_bytes += bytes.len() as u64;
            remote.insert(hash, bytes);
        }
        let mut data = Vec::new();
        let mut reused_bytes = 0;
        for c in &wanted {
            if let Some(bytes) = remote.get(&c.hash) {
                data.extend_from_slice(bytes);
            } else if let Some(&(o, l)) = have.get(&c.hash) {
                data.extend_from_slice(&local[o..o + l]);
                reused_bytes += l as u64;
            }
        }
        if data.len() as u64 != manifest["size"].as_u64().unwrap_or(0) {
            return Err(Error::Transport(
                "assembled object has the wrong size".into(),
            ));
        }
        Ok(DeltaDownload {
            data,
            version_id,
            fetched_bytes,
            reused_bytes,
        })
    }

    // ---- resumable uploads ------------------------------------------------

    /// Start a resumable upload.
    pub async fn resumable(
        &self,
        bucket: &str,
        key: &str,
        options: &WriteOptions,
    ) -> Result<ResumableUpload> {
        let mut body = serde_json::to_value(options).map_err(|e| Error::Invalid(e.to_string()))?;
        body["bucket"] = json!(bucket);
        body["key"] = json!(key);
        let created = self.call("POST", "/jtp/v1/uploads", Some(body)).await?;
        Ok(ResumableUpload {
            client: self.clone(),
            id: created["uploadId"].as_str().unwrap_or_default().to_owned(),
            part_size: created["partSize"].as_u64().unwrap_or(8 << 20) as usize,
        })
    }

    /// Re-attach to an upload started earlier (e.g. before a crash).
    pub fn resume(&self, upload_id: &str, part_size: usize) -> ResumableUpload {
        ResumableUpload {
            client: self.clone(),
            id: upload_id.to_owned(),
            part_size,
        }
    }

    // ---- object graph -----------------------------------------------------

    pub async fn add_relation(
        &self,
        bucket: &str,
        key: &str,
        relation: &str,
        target_bucket: &str,
        target_key: &str,
    ) -> Result<Value> {
        self.call(
            "PUT",
            &Self::object_path("relations", bucket, key),
            Some(json!({ "relation": relation, "target": { "bucket": target_bucket, "key": target_key } })),
        )
        .await
    }

    pub async fn delete_plan(&self, bucket: &str, key: &str) -> Result<Value> {
        self.call("GET", &Self::object_path("delete-plan", bucket, key), None)
            .await
    }
}

/// A resumable upload session; the id can be persisted and resumed.
pub struct ResumableUpload {
    client: Client,
    pub id: String,
    pub part_size: usize,
}

impl ResumableUpload {
    /// Part numbers already received.
    pub async fn received(&self) -> Result<Vec<u32>> {
        let status = self
            .client
            .call("GET", &format!("/jtp/v1/uploads/{}", self.id), None)
            .await?;
        Ok(status["parts"]
            .as_array()
            .map(|parts| {
                parts
                    .iter()
                    .filter_map(|p| p["partNumber"].as_u64().map(|n| n as u32))
                    .collect()
            })
            .unwrap_or_default())
    }

    /// Upload `data` (all of it), skipping parts already received, then
    /// complete. Safe to call again after an interruption.
    pub async fn upload(&self, data: &[u8]) -> Result<Value> {
        let done: std::collections::HashSet<u32> = self.received().await?.into_iter().collect();
        let parts: Vec<(u32, &[u8])> = data
            .chunks(self.part_size.max(1))
            .enumerate()
            .map(|(i, c)| (i as u32 + 1, c))
            .filter(|(n, _)| !done.contains(n))
            .collect();
        for (n, bytes) in parts {
            self.part(n, bytes).await?;
        }
        self.complete().await
    }

    pub async fn part(&self, number: u32, bytes: &[u8]) -> Result<()> {
        self.client
            .send(
                "PUT",
                &format!("/jtp/v1/uploads/{}/parts/{number}", self.id),
                bytes.to_vec(),
                false,
            )
            .await
            .map(|_| ())
    }

    pub async fn complete(&self) -> Result<Value> {
        self.client
            .call(
                "POST",
                &format!("/jtp/v1/uploads/{}/complete", self.id),
                Some(json!({})),
            )
            .await
    }

    pub async fn abort(&self) -> Result<()> {
        self.client
            .call("DELETE", &format!("/jtp/v1/uploads/{}", self.id), None)
            .await
            .map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// A one-shot HTTP server: answers every request with `body` and
    /// reports the request lines it saw.
    async fn serve(body: &'static str) -> (String, tokio::sync::mpsc::Receiver<String>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = tokio::sync::mpsc::channel(8);
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut buf = vec![0u8; 16 * 1024];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                let head = String::from_utf8_lossy(&buf[..n]).to_string();
                let _ = tx.send(head.lines().next().unwrap_or("").to_owned()).await;
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
            }
        });
        (format!("http://{addr}"), rx)
    }

    #[tokio::test]
    async fn search_pages_carry_the_cursor() {
        let (endpoint, mut seen) = serve(
            r#"{"query":"q","mode":"text","next":"20.abc","results":[{"bucket":"b","key":"k","versionId":"v","contentType":null,"intent":null,"size":3,"lastModified":"2026-11-27T10:00:00Z","score":1.5,"snippet":"[q]"}]}"#,
        )
        .await;
        let client = Client::new(Config::new(&endpoint, "AK", "SK")).unwrap();
        let page = client
            .search_page(
                "big budget",
                &SearchOptions {
                    bucket: Some("b".into()),
                    mode: Some("keyword".into()),
                    limit: Some(20),
                    after: Some("0.abc".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(
            seen.recv().await.unwrap(),
            "GET /jtp/v1/search?after=0.abc&bucket=b&limit=20&mode=keyword&q=big%20budget HTTP/1.1"
        );
        assert_eq!(page.next.as_deref(), Some("20.abc"));
        assert_eq!(page.results[0].key, "k");
        assert_eq!(
            page.results[0].last_modified.as_deref(),
            Some("2026-11-27T10:00:00Z")
        );
    }

    #[tokio::test]
    async fn object_health_addresses_the_object() {
        let (endpoint, mut seen) =
            serve(r#"{"status":"healthy","readable":true,"copies":{"minimum":1}}"#).await;
        let client = Client::new(Config::new(&endpoint, "AK", "SK")).unwrap();
        let passport = client
            .object_health("b", "dir/a b.txt", Some("v 1"))
            .await
            .unwrap();
        assert_eq!(
            seen.recv().await.unwrap(),
            "GET /jtp/v1/health/b/dir/a%20b.txt?versionId=v%201 HTTP/1.1"
        );
        assert_eq!(passport["status"], "healthy");
        assert_eq!(passport["copies"]["minimum"], 1);
    }
}
