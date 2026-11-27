//! Bucket operations.

pub mod cors;
pub mod lifecycle;

use chrono::Utc;
use serde::Serialize;
use serde::de::DeserializeOwned;

use self::cors::CorsConfiguration;
use crate::errors::{Result, StorageError};
use crate::ports::BucketConfigKind;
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

    // ---- CORS ---------------------------------------------------------------

    pub async fn get_bucket_cors(
        &self,
        ctx: &RequestContext,
        name: &str,
    ) -> Result<Option<CorsConfiguration>> {
        let bucket = self.bucket_for(ctx, name).await?;
        self.load_config(&bucket.id, BucketConfigKind::Cors).await
    }

    pub async fn put_bucket_cors(
        &self,
        ctx: &RequestContext,
        name: &str,
        config: &CorsConfiguration,
    ) -> Result<()> {
        config.validate()?;
        let bucket = self.bucket_for(ctx, name).await?;
        self.store_config(&bucket.id, BucketConfigKind::Cors, config)
            .await?;
        tracing::info!(
            bucket = name,
            rules = config.rules.len(),
            "bucket CORS configured"
        );
        Ok(())
    }

    pub async fn delete_bucket_cors(&self, ctx: &RequestContext, name: &str) -> Result<()> {
        let bucket = self.bucket_for(ctx, name).await?;
        self.meta
            .delete_bucket_config(&bucket.id, BucketConfigKind::Cors)
            .await?;
        Ok(())
    }

    /// CORS configuration for evaluating a browser request.
    ///
    /// Deliberately *not* tenant-checked: preflight requests never carry
    /// credentials, and S3 evaluates CORS before authentication. The result
    /// only decides which `Access-Control-*` headers are sent; it never grants
    /// access by itself.
    pub async fn cors_for_request(&self, name: &str) -> Result<Option<CorsConfiguration>> {
        let bucket =
            self.meta
                .get_bucket(name)
                .await?
                .ok_or_else(|| StorageError::NoSuchBucket {
                    bucket: name.to_owned(),
                })?;
        self.load_config(&bucket.id, BucketConfigKind::Cors).await
    }

    // ---- policy -------------------------------------------------------------

    /// The stored policy document, exactly as it was put.
    pub async fn get_bucket_policy(
        &self,
        ctx: &RequestContext,
        name: &str,
    ) -> Result<Option<String>> {
        let bucket = self.bucket_for(ctx, name).await?;
        self.meta
            .get_bucket_config(&bucket.id, BucketConfigKind::Policy)
            .await
    }

    /// Store a policy document. The caller validates it first: the policy
    /// language belongs to the protocol layer, not to the core.
    pub async fn put_bucket_policy(
        &self,
        ctx: &RequestContext,
        name: &str,
        document: &str,
    ) -> Result<()> {
        let bucket = self.bucket_for(ctx, name).await?;
        self.meta
            .put_bucket_config(&bucket.id, BucketConfigKind::Policy, document)
            .await?;
        tracing::info!(bucket = name, "bucket policy stored");
        Ok(())
    }

    pub async fn delete_bucket_policy(&self, ctx: &RequestContext, name: &str) -> Result<()> {
        let bucket = self.bucket_for(ctx, name).await?;
        self.meta
            .delete_bucket_config(&bucket.id, BucketConfigKind::Policy)
            .await?;
        Ok(())
    }

    /// The bucket and its policy document for authorizing a request.
    ///
    /// Like [`Self::cors_for_request`], deliberately *not* tenant-checked: it
    /// runs before the caller is known to be allowed anything, and only feeds
    /// the authorization decision.
    pub async fn policy_for_request(&self, name: &str) -> Result<Option<(Bucket, Option<String>)>> {
        let Some(bucket) = self.meta.get_bucket(name).await? else {
            return Ok(None);
        };
        let policy = self
            .meta
            .get_bucket_config(&bucket.id, BucketConfigKind::Policy)
            .await?;
        Ok(Some((bucket, policy)))
    }

    async fn load_config<T: DeserializeOwned>(
        &self,
        bucket_id: &BucketId,
        kind: BucketConfigKind,
    ) -> Result<Option<T>> {
        let Some(document) = self.meta.get_bucket_config(bucket_id, kind).await? else {
            return Ok(None);
        };
        serde_json::from_str(&document).map(Some).map_err(|err| {
            StorageError::internal(format!(
                "stored {} configuration of bucket {bucket_id} is unreadable: {err}",
                kind.as_str()
            ))
        })
    }

    async fn store_config<T: Serialize>(
        &self,
        bucket_id: &BucketId,
        kind: BucketConfigKind,
        value: &T,
    ) -> Result<()> {
        let document = serde_json::to_string(value)
            .map_err(|err| StorageError::internal(format!("cannot encode configuration: {err}")))?;
        self.meta
            .put_bucket_config(bucket_id, kind, &document)
            .await
    }
}
