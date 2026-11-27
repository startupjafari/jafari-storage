//! Bucket operations.

use chrono::Utc;

use crate::errors::{Result, StorageError};
use crate::service::StorageCore;
use crate::types::names::validate_bucket_name;
use crate::types::{Bucket, BucketId, RequestContext, VersioningState};

impl StorageCore {
    pub async fn create_bucket(
        &self,
        ctx: &RequestContext,
        name: &str,
        location_constraint: Option<&str>,
    ) -> Result<Bucket> {
        validate_bucket_name(name)?;
        if let Some(location) = location_constraint.filter(|l| !l.is_empty())
            && location != self.region
        {
            return Err(StorageError::InvalidLocationConstraint(format!(
                "the specified location-constraint '{location}' does not match this \
                 endpoint's region '{}'",
                self.region
            )));
        }
        let bucket = Bucket {
            id: BucketId::generate(),
            tenant_id: ctx.tenant_id.clone(),
            owner_id: ctx.user_id.clone(),
            name: name.to_owned(),
            region: self.region.clone(),
            versioning: VersioningState::Unversioned,
            created_at: Utc::now(),
        };
        self.meta.insert_bucket(&bucket).await?;
        tracing::info!(bucket = name, tenant = %ctx.tenant_id, "bucket created");
        Ok(bucket)
    }

    pub async fn delete_bucket(&self, ctx: &RequestContext, name: &str) -> Result<()> {
        let bucket = self.bucket_for(ctx, name).await?;
        self.meta.delete_bucket(&bucket).await?;
        tracing::info!(bucket = name, tenant = %ctx.tenant_id, "bucket deleted");
        Ok(())
    }

    pub async fn head_bucket(&self, ctx: &RequestContext, name: &str) -> Result<Bucket> {
        self.bucket_for(ctx, name).await
    }

    pub async fn list_buckets(&self, ctx: &RequestContext) -> Result<Vec<Bucket>> {
        let mut buckets = self.meta.list_buckets(Some(&ctx.tenant_id)).await?;
        buckets.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(buckets)
    }

    /// Enable or suspend versioning. Once enabled, a bucket can never return
    /// to the unversioned state (S3 semantics).
    pub async fn set_bucket_versioning(
        &self,
        ctx: &RequestContext,
        name: &str,
        state: VersioningState,
    ) -> Result<()> {
        if state == VersioningState::Unversioned {
            return Err(StorageError::invalid_argument(
                "versioning status must be Enabled or Suspended",
            ));
        }
        let bucket = self.bucket_for(ctx, name).await?;
        self.meta.set_bucket_versioning(&bucket.id, state).await
    }
}
