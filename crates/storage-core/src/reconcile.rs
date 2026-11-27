//! Background reconciliation of the blob registry.
//!
//! * **Reference counts**: every active blob's `ref_count` is compared with
//!   the references that exist (version segments, multipart parts,
//!   renditions) and corrected with a compare-and-set. The counts are
//!   maintained transactionally, so a mismatch means a bug or manual
//!   tampering; it is logged and counted.
//! * **Duplicates**: identical content stored twice within a tenant (two
//!   uploads that raced past deduplication, or data written before it was
//!   enabled) is merged — every reference moves to one blob in a single
//!   transaction and the other is left for GC.

use serde::Serialize;

use crate::StorageCore;
use crate::errors::Result;
use crate::types::BlobId;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReconcileReport {
    pub blobs_scanned: u64,
    pub refcounts_fixed: u64,
    pub duplicates_merged: u64,
    /// Bytes that become reclaimable by merging duplicates.
    pub bytes_reclaimable: u64,
}

impl StorageCore {
    pub async fn reconcile(&self, max_blobs: u64) -> Result<ReconcileReport> {
        let mut report = ReconcileReport::default();
        let mut after: Option<BlobId> = None;
        while report.blobs_scanned < max_blobs {
            let page = self
                .meta
                .blob_references_count(after.as_ref(), 1000)
                .await?;
            let Some((last, ..)) = page.last() else { break };
            after = Some(last.clone());
            for (id, stored, actual) in page {
                report.blobs_scanned += 1;
                if stored != actual && self.meta.fix_ref_count(&id, stored, actual).await? {
                    tracing::warn!(blob_id = %id, stored, actual, "corrected a blob reference count");
                    report.refcounts_fixed += 1;
                }
            }
        }
        for group in self.meta.duplicate_blobs(1000).await? {
            let mut members = group.into_iter();
            let Some(keep) = members.next() else { continue };
            for duplicate in members {
                if self.meta.merge_blob(&keep.id, &duplicate.id).await? > 0
                    || duplicate.ref_count == 0
                {
                    report.duplicates_merged += 1;
                    report.bytes_reclaimable += duplicate.size;
                }
            }
        }
        metrics::counter!("jafari_reconcile_refcounts_fixed_total")
            .increment(report.refcounts_fixed);
        metrics::counter!("jafari_reconcile_duplicates_merged_total")
            .increment(report.duplicates_merged);
        if report.refcounts_fixed + report.duplicates_merged > 0 {
            tracing::info!(?report, "reconciliation pass");
        }
        Ok(report)
    }
}
