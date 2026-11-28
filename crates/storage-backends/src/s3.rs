//! Minimal S3 client: what the placement layer needs, nothing more.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use aws_sigv4::http_request::{
    PayloadChecksumKind, PercentEncodingMode, SignableBody, SignableRequest, SignatureLocation,
    SigningSettings, UriPathNormalizationMode, sign,
};
use aws_sigv4::sign::v4;
use bytes::{Bytes, BytesMut};
use futures::{StreamExt, TryStreamExt};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use storage_core::errors::{Result, StorageError};
use storage_core::types::{BlobId, ByteStream};

/// Characters left as they are in a path segment (RFC 3986 unreserved).
const SEGMENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

#[derive(Clone)]
pub struct S3BackendConfig {
    /// `https://s3.eu-central-1.amazonaws.com`, `https://<account>.r2.cloudflarestorage.com`,
    /// `http://minio:9000`, `https://storage.example.com`.
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    /// Key prefix inside the bucket (`""` or ending in `/`).
    pub prefix: String,
    pub access_key: String,
    pub secret_key: String,
    /// `https://endpoint/bucket/key` (MinIO, Jafari) instead of
    /// `https://bucket.endpoint/key` (AWS default).
    pub path_style: bool,
    pub timeout: Duration,
    /// Blobs above this size are uploaded in parts of `part_size`.
    pub multipart_threshold: u64,
    pub part_size: usize,
}

impl S3BackendConfig {
    pub fn new(
        endpoint: impl Into<String>,
        bucket: impl Into<String>,
        access_key: impl Into<String>,
        secret_key: impl Into<String>,
    ) -> Self {
        Self {
            endpoint: endpoint.into(),
            region: "us-east-1".into(),
            bucket: bucket.into(),
            prefix: String::new(),
            access_key: access_key.into(),
            secret_key: secret_key.into(),
            path_style: true,
            timeout: Duration::from_secs(60),
            multipart_threshold: 256 * 1024 * 1024,
            part_size: 64 * 1024 * 1024,
        }
    }
}

impl std::fmt::Debug for S3BackendConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("S3BackendConfig")
            .field("endpoint", &self.endpoint)
            .field("region", &self.region)
            .field("bucket", &self.bucket)
            .field("prefix", &self.prefix)
            .field("path_style", &self.path_style)
            .finish_non_exhaustive()
    }
}

pub struct S3Backend {
    config: S3BackendConfig,
    http: reqwest::Client,
}

fn unavailable(what: impl std::fmt::Display) -> StorageError {
    StorageError::Unavailable(format!("backend: {what}"))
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

fn xml_field(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&format!("</{tag}>"))? + start;
    Some(unescape(&xml[start..end]))
}

fn unescape(s: &str) -> String {
    quick_xml::escape::unescape(s)
        .map(|c| c.into_owned())
        .unwrap_or_else(|_| s.to_owned())
}

impl S3Backend {
    pub fn new(mut config: S3BackendConfig) -> Result<Self> {
        config.endpoint = config.endpoint.trim_end_matches('/').to_owned();
        if !config.endpoint.starts_with("http://") && !config.endpoint.starts_with("https://") {
            return Err(StorageError::invalid_argument(
                "backend endpoint must start with http:// or https://",
            ));
        }
        if !config.prefix.is_empty() && !config.prefix.ends_with('/') {
            config.prefix.push('/');
        }
        let http = reqwest::Client::builder()
            .use_preconfigured_tls(tls())
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(config.timeout)
            .build()
            .map_err(|e| StorageError::internal(format!("backend client: {e}")))?;
        Ok(Self { config, http })
    }

    pub fn config(&self) -> &S3BackendConfig {
        &self.config
    }

    /// Object key of a blob.
    pub fn blob_key(&self, id: &BlobId) -> String {
        let s = id.as_str();
        format!("{}blobs/{}/{s}", self.config.prefix, &s[..2])
    }

    fn url(&self, key: &str, query: &str) -> String {
        let key: String = key
            .split('/')
            .map(|seg| utf8_percent_encode(seg, SEGMENT).to_string())
            .collect::<Vec<_>>()
            .join("/");
        let base = if self.config.path_style {
            format!("{}/{}", self.config.endpoint, self.config.bucket)
        } else {
            let (scheme, host) = self
                .config
                .endpoint
                .split_once("://")
                .unwrap_or(("https", &self.config.endpoint));
            format!("{scheme}://{}.{host}", self.config.bucket)
        };
        let mut url = if key.is_empty() {
            format!("{base}/")
        } else {
            format!("{base}/{key}")
        };
        if !query.is_empty() {
            url.push('?');
            url.push_str(query);
        }
        url
    }

    fn request(
        &self,
        method: &str,
        url: &str,
        body: Option<&[u8]>,
    ) -> Result<reqwest::RequestBuilder> {
        let identity = aws_credential_types::Credentials::new(
            &self.config.access_key,
            &self.config.secret_key,
            None,
            None,
            "jafari-backend",
        )
        .into();
        let mut settings = SigningSettings::default();
        settings.payload_checksum_kind = PayloadChecksumKind::XAmzSha256;
        settings.percent_encoding_mode = PercentEncodingMode::Single;
        settings.uri_path_normalization_mode = UriPathNormalizationMode::Disabled;
        settings.signature_location = SignatureLocation::Headers;
        let params = v4::SigningParams::builder()
            .identity(&identity)
            .region(&self.config.region)
            .name("s3")
            .time(SystemTime::now())
            .settings(settings)
            .build()
            .map_err(|e| StorageError::internal(e.to_string()))?
            .into();
        let host = url
            .split("://")
            .nth(1)
            .and_then(|r| r.split('/').next())
            .ok_or_else(|| StorageError::internal(format!("bad backend URL {url}")))?;
        let signable = SignableRequest::new(
            method,
            url,
            [("host", host)].into_iter(),
            match body {
                Some(bytes) => SignableBody::Bytes(bytes),
                // Streamed bodies: integrity is end to end (BLAKE3 on the
                // way back), and TLS protects the transfer.
                None => SignableBody::UnsignedPayload,
            },
        )
        .map_err(|e| StorageError::internal(e.to_string()))?;
        let (instructions, _) = sign(signable, &params)
            .map_err(|e| StorageError::internal(e.to_string()))?
            .into_parts();
        let mut signed = http::Request::builder()
            .method(method)
            .uri(url)
            .body(())
            .map_err(|e| StorageError::internal(e.to_string()))?;
        instructions.apply_to_request_http1x(&mut signed);
        let mut builder = self.http.request(
            method
                .parse()
                .map_err(|_| StorageError::internal(format!("bad method {method}")))?,
            url,
        );
        for (name, value) in signed.headers() {
            if name != "host" {
                builder = builder.header(name, value);
            }
        }
        // Trace context (not signed; a Jafari backend continues the trace,
        // other stores ignore it).
        Ok(builder.headers(storage_telemetry::current_headers()))
    }

    async fn send(
        &self,
        builder: reqwest::RequestBuilder,
        what: &str,
    ) -> Result<reqwest::Response> {
        let response = builder
            .send()
            .await
            .map_err(|e| unavailable(format!("{what}: {e}")))?;
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let text = response.text().await.unwrap_or_default();
        let code = xml_field(&text, "Code").unwrap_or_else(|| status.to_string());
        let message = xml_field(&text, "Message").unwrap_or_default();
        Err(if status.is_server_error() || status.as_u16() == 429 {
            unavailable(format!("{what}: {code} {message}"))
        } else {
            StorageError::internal(format!("backend {what}: {status} {code} {message}"))
        })
    }

    /// Upload `body` (exactly `len` bytes) to `key`.
    pub async fn put(&self, key: &str, body: ByteStream, len: u64) -> Result<()> {
        if len > self.config.multipart_threshold {
            return self.put_multipart(key, body).await;
        }
        let url = self.url(key, "");
        let builder = self
            .request("PUT", &url, None)?
            .header("content-length", len)
            .header("content-type", "application/octet-stream")
            .body(reqwest::Body::wrap_stream(body));
        self.send(builder, "put").await.map(|_| ())
    }

    async fn put_multipart(&self, key: &str, mut body: ByteStream) -> Result<()> {
        let url = self.url(key, "uploads=");
        let created = self
            .send(self.request("POST", &url, Some(b""))?, "create upload")
            .await?
            .text()
            .await
            .map_err(|e| unavailable(e.to_string()))?;
        let upload_id = xml_field(&created, "UploadId")
            .ok_or_else(|| StorageError::internal("backend: no UploadId"))?;
        let upload_q = utf8_percent_encode(&upload_id, SEGMENT).to_string();
        let result: Result<Vec<(u32, String)>> = async {
            let mut parts = Vec::new();
            let part_size = self.config.part_size.max(5 * 1024 * 1024);
            let mut buf = BytesMut::with_capacity(part_size);
            let mut number = 1u32;
            loop {
                let next = body.next().await.transpose()?;
                if let Some(chunk) = &next {
                    buf.extend_from_slice(chunk);
                }
                while buf.len() >= part_size || (next.is_none() && !buf.is_empty()) {
                    let take = buf.len().min(part_size);
                    let part: Bytes = buf.split_to(take).freeze();
                    let url = self.url(key, &format!("partNumber={number}&uploadId={upload_q}"));
                    let response = self
                        .send(
                            self.request("PUT", &url, Some(&part))?.body(part.clone()),
                            "upload part",
                        )
                        .await?;
                    let etag = response
                        .headers()
                        .get("etag")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or_default()
                        .to_owned();
                    parts.push((number, etag));
                    number += 1;
                }
                if next.is_none() {
                    break;
                }
            }
            Ok(parts)
        }
        .await;
        let parts = match result {
            Ok(parts) => parts,
            Err(err) => {
                let url = self.url(key, &format!("uploadId={upload_q}"));
                if let Ok(req) = self.request("DELETE", &url, Some(b"")) {
                    let _ = self.send(req, "abort upload").await;
                }
                return Err(err);
            }
        };
        let mut xml = String::from("<CompleteMultipartUpload>");
        for (n, etag) in &parts {
            xml.push_str(&format!(
                "<Part><PartNumber>{n}</PartNumber><ETag>{}</ETag></Part>",
                quick_xml::escape::escape(etag)
            ));
        }
        xml.push_str("</CompleteMultipartUpload>");
        let url = self.url(key, &format!("uploadId={upload_q}"));
        let response = self
            .send(
                self.request("POST", &url, Some(xml.as_bytes()))?
                    .body(xml.clone()),
                "complete upload",
            )
            .await?;
        // S3 may report an error inside a 200 response.
        let text = response.text().await.unwrap_or_default();
        if text.contains("<Error>") {
            return Err(unavailable(format!(
                "complete upload: {}",
                xml_field(&text, "Code").unwrap_or_default()
            )));
        }
        Ok(())
    }

    /// Stream an object, or `length` bytes of it from `offset`.
    pub async fn get(&self, key: &str, range: Option<(u64, u64)>) -> Result<ByteStream> {
        let url = self.url(key, "");
        let mut builder = self.request("GET", &url, Some(b""))?;
        if let Some((offset, length)) = range {
            if length == 0 {
                return Ok(Box::pin(futures::stream::empty()));
            }
            builder = builder.header("range", format!("bytes={offset}-{}", offset + length - 1));
        }
        let response = self.send(builder, "get").await?;
        Ok(Box::pin(
            response
                .bytes_stream()
                .map_err(|e| unavailable(format!("get: {e}"))),
        ))
    }

    /// Size of an object, `None` if it does not exist.
    pub async fn head(&self, key: &str) -> Result<Option<u64>> {
        let url = self.url(key, "");
        let response = self
            .request("HEAD", &url, Some(b""))?
            .send()
            .await
            .map_err(|e| unavailable(format!("head: {e}")))?;
        match response.status().as_u16() {
            200 => Ok(response
                .headers()
                .get("content-length")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse().ok())),
            404 => Ok(None),
            s if s >= 500 => Err(unavailable(format!("head: {s}"))),
            s => Err(StorageError::internal(format!("backend head: {s}"))),
        }
    }

    /// Delete an object (succeeds when it does not exist).
    pub async fn delete(&self, key: &str) -> Result<()> {
        let url = self.url(key, "");
        let response = self
            .request("DELETE", &url, Some(b""))?
            .send()
            .await
            .map_err(|e| unavailable(format!("delete: {e}")))?;
        match response.status().as_u16() {
            200..=299 | 404 => Ok(()),
            s if s >= 500 => Err(unavailable(format!("delete: {s}"))),
            s => Err(StorageError::internal(format!("backend delete: {s}"))),
        }
    }

    /// One page of object keys (and sizes) under the blob prefix.
    pub async fn list_blobs(
        &self,
        after: Option<&str>,
    ) -> Result<(Vec<(String, u64)>, Option<String>)> {
        let prefix = format!("{}blobs/", self.config.prefix);
        let mut query = format!(
            "list-type=2&max-keys=1000&prefix={}",
            utf8_percent_encode(&prefix, SEGMENT)
        );
        if let Some(after) = after {
            query.push_str(&format!(
                "&start-after={}",
                utf8_percent_encode(after, SEGMENT)
            ));
        }
        // Query parameters must be sorted for the canonical request.
        let mut pairs: Vec<&str> = query.split('&').collect();
        pairs.sort();
        let url = self.url("", &pairs.join("&"));
        let text = self
            .send(self.request("GET", &url, Some(b""))?, "list")
            .await?
            .text()
            .await
            .map_err(|e| unavailable(e.to_string()))?;
        let mut out = Vec::new();
        let mut rest = text.as_str();
        while let Some(start) = rest.find("<Contents>") {
            let end = rest[start..]
                .find("</Contents>")
                .map_or(rest.len(), |e| start + e);
            let item = &rest[start..end];
            if let (Some(key), Some(size)) = (xml_field(item, "Key"), xml_field(item, "Size")) {
                out.push((key, size.parse().unwrap_or(0)));
            }
            rest = &rest[end..];
        }
        let truncated = xml_field(&text, "IsTruncated").as_deref() == Some("true");
        let next = if truncated {
            out.last().map(|(k, _)| k.clone())
        } else {
            None
        };
        Ok((out, next))
    }

    /// Check credentials and bucket access (lists one key).
    pub async fn check(&self) -> Result<()> {
        self.list_blobs(None).await.map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn backend(path_style: bool) -> S3Backend {
        S3Backend::new(S3BackendConfig {
            prefix: "tenant a".into(),
            path_style,
            ..S3BackendConfig::new("https://s3.example.com/", "archive", "AK", "SK")
        })
        .unwrap()
    }

    #[test]
    fn urls_and_keys() {
        let id = BlobId::parse("abcdef0123456789abcdef0123456789").unwrap();
        let b = backend(true);
        assert_eq!(
            b.blob_key(&id),
            "tenant a/blobs/ab/abcdef0123456789abcdef0123456789"
        );
        assert_eq!(
            b.url(&b.blob_key(&id), ""),
            "https://s3.example.com/archive/tenant%20a/blobs/ab/abcdef0123456789abcdef0123456789"
        );
        let v = backend(false);
        assert_eq!(
            v.url("k", "uploads="),
            "https://archive.s3.example.com/k?uploads="
        );
        assert!(
            S3Backend::new(S3BackendConfig {
                endpoint: "ftp://x".into(),
                ..v.config().clone()
            })
            .is_err()
        );
    }

    #[test]
    fn parses_xml_fields() {
        let xml = "<Error><Code>NoSuchBucket</Code><Message>a &amp; b</Message></Error>";
        assert_eq!(xml_field(xml, "Code").unwrap(), "NoSuchBucket");
        assert_eq!(xml_field(xml, "Message").unwrap(), "a & b");
    }
}
