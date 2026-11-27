//! Key rotation: re-wrapping data keys under the current KEK.
//!
//! Rotating a KEK creates a new version; new blobs use it at once. Older
//! blobs keep working (their KEK version stays available) and a background
//! pass re-wraps their data keys — unwrap with the old KEK, wrap with the
//! current one, compare-and-set in the metadata store. Object data is never
//! rewritten.

use serde::Serialize;

use crate::StorageCore;
use crate::errors::Result;
use crate::ports::KeyProvider;
use crate::types::BlobId;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RewrapReport {
    pub current_key_id: String,
    pub rewrapped: u64,
    pub failed: u64,
    /// More blobs remain (the pass stopped at its limit).
    pub remaining: bool,
}

impl StorageCore {
    /// Re-wrap up to `limit` data keys that use an older KEK.
    pub async fn rewrap_keys(&self, keys: &dyn KeyProvider, limit: u64) -> Result<RewrapReport> {
        let current = keys.current_key_id().await?;
        let mut report = RewrapReport {
            current_key_id: current.clone(),
            ..Default::default()
        };
        let mut after: Option<BlobId> = None;
        loop {
            let page = self
                .meta
                .blobs_with_other_key(&current, after.as_ref(), 500)
                .await?;
            let Some(last) = page.last() else { break };
            after = Some(last.id.clone());
            for blob in page {
                if report.rewrapped + report.failed >= limit {
                    report.remaining = true;
                    return Ok(report);
                }
                let Some(old) = &blob.key else { continue };
                let aad = blob.id.as_str().as_bytes();
                let result = async {
                    let data_key = keys.unwrap(old, aad).await?;
                    let new = keys.wrap(&data_key, aad).await?;
                    self.meta.set_blob_key(&blob.id, &old.key_id, &new).await
                }
                .await;
                match result {
                    Ok(_) => report.rewrapped += 1,
                    Err(err) => {
                        tracing::error!(blob_id = %blob.id, key_id = %old.key_id, error = %err, "cannot re-wrap data key");
                        report.failed += 1;
                    }
                }
            }
        }
        if report.rewrapped > 0 {
            metrics::counter!("jafari_keys_rewrapped_total").increment(report.rewrapped);
            tracing::info!(?report, "re-wrapped data keys");
        }
        Ok(report)
    }
}
