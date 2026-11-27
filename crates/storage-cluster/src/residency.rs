//! Residency rules: where copies of a bucket's data may live.
//!
//! A bucket's rule (bucket configuration `residency`) lists the allowed
//! jurisdictions, e.g. `{"allowed": ["kz"]}`. Nodes and backends carry a
//! jurisdiction label. A blob shared by several buckets (deduplication)
//! may only live where **every** referencing bucket allows.

use std::collections::HashMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use storage_core::errors::{Result, StorageError};
use storage_core::ports::{BucketConfigKind, MetadataStore};
use storage_core::types::{BlobId, BucketId};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResidencyRule {
    pub allowed: Vec<String>,
}

pub fn valid_label(label: &str) -> bool {
    (1..=32).contains(&label.len())
        && label
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

impl ResidencyRule {
    pub fn parse(document: &str) -> Result<Self> {
        let rule: Self = serde_json::from_str(document)
            .map_err(|e| StorageError::invalid_argument(format!("residency rule: {e}")))?;
        if rule.allowed.is_empty() || rule.allowed.len() > 32 {
            return Err(StorageError::invalid_argument(
                "residency rule: 1 to 32 allowed jurisdictions",
            ));
        }
        if let Some(bad) = rule.allowed.iter().find(|l| !valid_label(l)) {
            return Err(StorageError::invalid_argument(format!(
                "residency rule: invalid jurisdiction {bad:?} (1-32 of [a-z0-9-])"
            )));
        }
        Ok(rule)
    }

    pub fn allows(&self, jurisdiction: &str) -> bool {
        self.allowed.iter().any(|a| a == jurisdiction)
    }
}

/// Every bucket's rule, loaded once per maintenance pass.
#[derive(Default, Clone)]
pub struct ResidencyIndex {
    rules: HashMap<BucketId, ResidencyRule>,
}

impl ResidencyIndex {
    pub async fn load(meta: &Arc<dyn MetadataStore>) -> Result<Self> {
        let mut rules = HashMap::new();
        for bucket in meta.list_buckets(None).await? {
            if let Some(doc) = meta
                .get_bucket_config(&bucket.id, BucketConfigKind::Residency)
                .await?
            {
                match ResidencyRule::parse(&doc) {
                    Ok(rule) => {
                        rules.insert(bucket.id, rule);
                    }
                    Err(err) => tracing::error!(bucket = %bucket.name, error = %err,
                        "ignoring an invalid residency rule"),
                }
            }
        }
        Ok(Self { rules })
    }

    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    pub fn bucket(&self, bucket: &BucketId) -> Option<&ResidencyRule> {
        self.rules.get(bucket)
    }

    /// Allowed jurisdictions for a blob (`None`: anywhere).
    pub async fn for_blob(
        &self,
        meta: &Arc<dyn MetadataStore>,
        blob: &BlobId,
    ) -> Result<Option<Vec<String>>> {
        if self.rules.is_empty() {
            return Ok(None);
        }
        let mut allowed: Option<Vec<String>> = None;
        for bucket in meta.blob_buckets(blob).await? {
            if let Some(rule) = self.rules.get(&bucket) {
                allowed = Some(match allowed {
                    None => rule.allowed.clone(),
                    Some(prev) => prev.into_iter().filter(|j| rule.allows(j)).collect(),
                });
            }
        }
        Ok(allowed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_validate() {
        let rule = ResidencyRule::parse(r#"{"allowed":["kz","eu-west"]}"#).unwrap();
        assert!(rule.allows("kz") && !rule.allows("us"));
        assert!(ResidencyRule::parse(r#"{"allowed":[]}"#).is_err());
        assert!(ResidencyRule::parse(r#"{"allowed":["KZ"]}"#).is_err());
        assert!(ResidencyRule::parse(r#"{"allowed":["kz"],"x":1}"#).is_err());
    }
}
