//! Registry of external backends: records from the metadata store, with
//! their secrets unsealed in memory only, and ready clients.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use storage_auth::SecretSealer;
use storage_backends::{S3Backend, S3BackendConfig};
use storage_core::errors::{Result, StorageError};
use storage_core::ports::{BackendRecord, MetadataStore};

/// Associated data that binds a sealed backend secret to its backend.
pub fn seal_aad(id: &str) -> String {
    format!("backend:{id}")
}

pub struct BackendRegistry {
    meta: Arc<dyn MetadataStore>,
    sealer: Arc<SecretSealer>,
    clients: RwLock<HashMap<String, (Arc<S3Backend>, BackendRecord)>>,
}

pub fn client_for(record: &BackendRecord, secret: String) -> Result<S3Backend> {
    S3Backend::new(S3BackendConfig {
        region: record.region.clone(),
        prefix: record.prefix.clone(),
        path_style: record.path_style,
        timeout: Duration::from_secs(120),
        ..S3BackendConfig::new(&record.endpoint, &record.bucket, &record.access_key, secret)
    })
}

impl BackendRegistry {
    pub fn new(meta: Arc<dyn MetadataStore>, sealer: Arc<SecretSealer>) -> Self {
        Self {
            meta,
            sealer,
            clients: RwLock::new(HashMap::new()),
        }
    }

    pub fn sealer(&self) -> &SecretSealer {
        &self.sealer
    }

    /// A client for the backend (cached).
    pub async fn get(&self, id: &str) -> Result<(Arc<S3Backend>, BackendRecord)> {
        if let Some(hit) = self
            .clients
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .get(id)
        {
            return Ok(hit.clone());
        }
        let record = self
            .meta
            .get_backend(id)
            .await?
            .ok_or_else(|| StorageError::internal(format!("unknown backend {id}")))?;
        let secret = self
            .sealer
            .open(&seal_aad(&record.id), &record.sealed_secret)?;
        let client = Arc::new(client_for(&record, secret)?);
        self.clients
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .insert(record.id.clone(), (client.clone(), record.clone()));
        Ok((client, record))
    }

    /// Forget a cached client (after the backend changed).
    pub fn invalidate(&self, id: &str) {
        self.clients
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .remove(id);
    }
}
