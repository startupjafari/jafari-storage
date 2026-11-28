//! Embeddings from a local model server with an OpenAI-compatible
//! `/v1/embeddings` endpoint (Ollama, Text Embeddings Inference, llama.cpp
//! server, vLLM, LocalAI). Texts never leave the machines you run.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use storage_core::errors::{Result, StorageError};
use storage_core::search::{Embedder, normalize};

pub struct HttpEmbedder {
    http: reqwest::Client,
    url: String,
    model: String,
    api_key: Option<String>,
}

pub fn client_tls(ca_file: Option<&std::path::Path>) -> anyhow::Result<rustls::ClientConfig> {
    let mut roots = rustls::RootCertStore::empty();
    for cert in rustls_native_certs::load_native_certs().certs {
        let _ = roots.add(cert);
    }
    if let Some(path) = ca_file {
        use rustls::pki_types::CertificateDer;
        use rustls::pki_types::pem::PemObject;
        for cert in CertificateDer::pem_file_iter(path)? {
            roots.add(cert?)?;
        }
    }
    Ok(rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()?
    .with_root_certificates(roots)
    .with_no_client_auth())
}

impl HttpEmbedder {
    pub fn new(
        url: &str,
        model: &str,
        api_key: Option<String>,
        timeout: Duration,
    ) -> anyhow::Result<Self> {
        let http = reqwest::Client::builder()
            .use_preconfigured_tls(client_tls(None)?)
            .timeout(timeout)
            .build()?;
        Ok(Self {
            http,
            url: url.to_owned(),
            model: model.to_owned(),
            api_key,
        })
    }
}

#[async_trait]
impl Embedder for HttpEmbedder {
    fn model(&self) -> String {
        format!("http:{}", self.model)
    }

    async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        // Keep requests bounded; long documents are cut (the first part of
        // a document says most about it).
        let input: Vec<String> = texts
            .iter()
            .map(|t| t.chars().take(8000).collect())
            .collect();
        let mut request = self
            .http
            .post(&self.url)
            .json(&json!({ "model": self.model, "input": input }));
        if let Some(key) = &self.api_key {
            request = request.bearer_auth(key);
        }
        let response = request
            .headers(storage_telemetry::current_headers())
            .send()
            .await
            .map_err(|e| StorageError::Unavailable(format!("embedder: {e}")))?;
        let status = response.status();
        let body: Value = response
            .json()
            .await
            .map_err(|e| StorageError::Unavailable(format!("embedder: {e}")))?;
        if !status.is_success() {
            return Err(StorageError::Unavailable(format!(
                "embedder: {status} {body}"
            )));
        }
        let data = body["data"]
            .as_array()
            .ok_or_else(|| StorageError::Unavailable("embedder: no data in response".into()))?;
        let mut out = vec![Vec::new(); texts.len()];
        for (i, item) in data.iter().enumerate() {
            let index = item["index"].as_u64().map_or(i, |n| n as usize);
            let mut v: Vec<f32> = item["embedding"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_f64)
                        .map(|x| x as f32)
                        .collect()
                })
                .unwrap_or_default();
            normalize(&mut v);
            if index < out.len() {
                out[index] = v;
            }
        }
        if out.iter().any(Vec::is_empty) {
            return Err(StorageError::Unavailable(
                "embedder: missing embeddings".into(),
            ));
        }
        Ok(out)
    }
}
