//! Client of other nodes' internal API.

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures::TryStreamExt;
use storage_core::errors::{Result, StorageError};
use storage_core::ports::ReadRange;
use storage_core::types::{BlobId, ByteStream};
use tracing::Instrument as _;

use crate::auth;

#[derive(Clone)]
pub struct PeerClient {
    http: reqwest::Client,
    node_id: String,
    secret: Arc<Vec<u8>>,
}

fn unavailable(node: &str, what: impl std::fmt::Display) -> StorageError {
    StorageError::Unavailable(format!("node {node}: {what}"))
}

impl PeerClient {
    pub fn new(
        node_id: &str,
        secret: &[u8],
        tls: rustls::ClientConfig,
        timeout: Duration,
    ) -> Result<Self> {
        let http = reqwest::Client::builder()
            .use_preconfigured_tls(tls)
            .connect_timeout(Duration::from_secs(5))
            .read_timeout(timeout)
            .build()
            .map_err(|e| StorageError::internal(format!("cluster client: {e}")))?;
        Ok(Self {
            http,
            node_id: node_id.to_owned(),
            secret: Arc::new(secret.to_vec()),
        })
    }

    fn request(&self, method: reqwest::Method, base: &str, path: &str) -> reqwest::RequestBuilder {
        let header = auth::sign(&self.secret, &self.node_id, method.as_str(), path);
        self.http
            .request(method, format!("{}{path}", base.trim_end_matches('/')))
            .header(auth::HEADER, header)
    }

    async fn send(
        &self,
        node: &str,
        builder: reqwest::RequestBuilder,
    ) -> Result<reqwest::Response> {
        // A client span per call; the peer continues the trace from the
        // propagated `traceparent`. The span ends with the response head.
        let span = tracing::info_span!(
            "cluster request",
            otel.kind = "client",
            otel.status_code = tracing::field::Empty,
            jafari.peer_node = node,
            http.response.status_code = tracing::field::Empty,
        );
        let sent = async {
            builder
                .headers(storage_telemetry::current_headers())
                .send()
                .await
        }
        .instrument(span.clone())
        .await;
        let response = sent.map_err(|e| {
            span.record("otel.status_code", "error");
            unavailable(node, e)
        })?;
        let status = response.status();
        span.record("http.response.status_code", status.as_u16());
        if status.is_server_error() {
            span.record("otel.status_code", "error");
        }
        if status.is_success() {
            return Ok(response);
        }
        let text = response.text().await.unwrap_or_default();
        Err(match status.as_u16() {
            404 => StorageError::Integrity {
                blob_id: String::new(),
                detail: format!("node {node} has no copy"),
            },
            409 | 422 => StorageError::Integrity {
                blob_id: String::new(),
                detail: format!("node {node} refused the copy: {text}"),
            },
            _ => unavailable(node, format!("{status}: {text}")),
        })
    }

    /// The stored bytes of a blob on `node` (for replication and L2).
    pub async fn get_stored(&self, node: &str, base: &str, blob: &BlobId) -> Result<ByteStream> {
        let path = format!("/internal/v1/blobs/{blob}/stored");
        let response = self
            .send(node, self.request(reqwest::Method::GET, base, &path))
            .await?;
        let node = node.to_owned();
        Ok(Box::pin(
            response
                .bytes_stream()
                .map_err(move |e| unavailable(&node, e)),
        ))
    }

    /// Plaintext of a blob (or a range) read and decoded on `node`.
    pub async fn read(
        &self,
        node: &str,
        base: &str,
        blob: &BlobId,
        range: Option<ReadRange>,
        verify: bool,
    ) -> Result<ByteStream> {
        let mut path = format!("/internal/v1/blobs/{blob}?verify={verify}");
        if let Some(r) = range {
            path.push_str(&format!("&offset={}&length={}", r.offset, r.length));
        }
        let response = self
            .send(node, self.request(reqwest::Method::GET, base, &path))
            .await?;
        let node = node.to_owned();
        Ok(Box::pin(
            response
                .bytes_stream()
                .map_err(move |e| unavailable(&node, e)),
        ))
    }

    /// Hand `node` a copy in stored form; it verifies before keeping it and
    /// records its location.
    pub async fn put_stored(
        &self,
        node: &str,
        base: &str,
        blob: &BlobId,
        body: ByteStream,
        len: u64,
    ) -> Result<()> {
        let path = format!("/internal/v1/blobs/{blob}");
        self.send(
            node,
            self.request(reqwest::Method::PUT, base, &path)
                .header("content-length", len)
                .body(reqwest::Body::wrap_stream(body)),
        )
        .await
        .map(|_| ())
    }

    /// Hand `node` shard `shard` of an erasure-coded blob (records: cell ‖
    /// tag per stripe); it verifies every cell before keeping it and
    /// records the shard.
    pub async fn put_shard(
        &self,
        node: &str,
        base: &str,
        blob: &BlobId,
        shard: u16,
        body: ByteStream,
        len: u64,
    ) -> Result<()> {
        let path = format!("/internal/v1/shards/{blob}/{shard}");
        self.send(
            node,
            self.request(reqwest::Method::PUT, base, &path)
                .header("content-length", len)
                .body(reqwest::Body::wrap_stream(body)),
        )
        .await
        .map(|_| ())
    }

    /// Records `[from, from + count)` of a shard on `node` (the holder
    /// checks them first; the caller checks them again).
    pub async fn get_shard_records(
        &self,
        node: &str,
        base: &str,
        blob: &BlobId,
        shard: u16,
        from: u64,
        count: u64,
    ) -> Result<Bytes> {
        let path = format!("/internal/v1/shards/{blob}/{shard}?from={from}&count={count}");
        let response = self
            .send(node, self.request(reqwest::Method::GET, base, &path))
            .await?;
        response.bytes().await.map_err(|e| unavailable(node, e))
    }

    /// A whole shard file on `node` (for moving it as it is).
    pub async fn get_shard(
        &self,
        node: &str,
        base: &str,
        blob: &BlobId,
        shard: u16,
    ) -> Result<ByteStream> {
        let path = format!("/internal/v1/shards/{blob}/{shard}");
        let response = self
            .send(node, self.request(reqwest::Method::GET, base, &path))
            .await?;
        let node = node.to_owned();
        Ok(Box::pin(
            response
                .bytes_stream()
                .map_err(move |e| unavailable(&node, e)),
        ))
    }

    /// Ask `node` to drop a shard (and its record).
    pub async fn delete_shard(
        &self,
        node: &str,
        base: &str,
        blob: &BlobId,
        shard: u16,
    ) -> Result<()> {
        let path = format!("/internal/v1/shards/{blob}/{shard}");
        self.send(node, self.request(reqwest::Method::DELETE, base, &path))
            .await
            .map(|_| ())
    }

    /// Ask `node` to drop its copy (and its location row).
    pub async fn delete(&self, node: &str, base: &str, blob: &BlobId) -> Result<()> {
        let path = format!("/internal/v1/blobs/{blob}");
        self.send(node, self.request(reqwest::Method::DELETE, base, &path))
            .await
            .map(|_| ())
    }
}
