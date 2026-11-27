//! Authorization: S3 actions and role / bucket-scope checks.
//!
//! Evaluation order (deny wins):
//! 1. the key must be active,
//! 2. a bucket-scoped key may only touch its buckets,
//! 3. the role must grant the action.
//!
//! Bucket policies and explicit-deny statements plug in here in later
//! releases; tenant isolation is additionally enforced by the core.

use storage_core::types::{Role, TenantId, UserId};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum S3Action {
    ListAllMyBuckets,
    CreateBucket,
    DeleteBucket,
    ListBucket,
    ListBucketVersions,
    ListBucketMultipartUploads,
    GetBucketLocation,
    GetBucketVersioning,
    PutBucketVersioning,
    GetBucketCors,
    PutBucketCors,
    GetBucketPolicy,
    PutBucketPolicy,
    DeleteBucketPolicy,
    GetLifecycleConfiguration,
    PutLifecycleConfiguration,
    GetObject,
    GetObjectVersion,
    PutObject,
    DeleteObject,
    DeleteObjectVersion,
    GetObjectTagging,
    PutObjectTagging,
    DeleteObjectTagging,
    AbortMultipartUpload,
    ListMultipartUploadParts,
}

impl S3Action {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ListAllMyBuckets => "s3:ListAllMyBuckets",
            Self::CreateBucket => "s3:CreateBucket",
            Self::DeleteBucket => "s3:DeleteBucket",
            Self::ListBucket => "s3:ListBucket",
            Self::ListBucketVersions => "s3:ListBucketVersions",
            Self::ListBucketMultipartUploads => "s3:ListBucketMultipartUploads",
            Self::GetBucketLocation => "s3:GetBucketLocation",
            Self::GetBucketVersioning => "s3:GetBucketVersioning",
            Self::PutBucketVersioning => "s3:PutBucketVersioning",
            Self::GetBucketCors => "s3:GetBucketCORS",
            Self::PutBucketCors => "s3:PutBucketCORS",
            Self::GetBucketPolicy => "s3:GetBucketPolicy",
            Self::PutBucketPolicy => "s3:PutBucketPolicy",
            Self::DeleteBucketPolicy => "s3:DeleteBucketPolicy",
            Self::GetLifecycleConfiguration => "s3:GetLifecycleConfiguration",
            Self::PutLifecycleConfiguration => "s3:PutLifecycleConfiguration",
            Self::GetObject => "s3:GetObject",
            Self::GetObjectVersion => "s3:GetObjectVersion",
            Self::PutObject => "s3:PutObject",
            Self::DeleteObject => "s3:DeleteObject",
            Self::DeleteObjectVersion => "s3:DeleteObjectVersion",
            Self::GetObjectTagging => "s3:GetObjectTagging",
            Self::PutObjectTagging => "s3:PutObjectTagging",
            Self::DeleteObjectTagging => "s3:DeleteObjectTagging",
            Self::AbortMultipartUpload => "s3:AbortMultipartUpload",
            Self::ListMultipartUploadParts => "s3:ListMultipartUploadParts",
        }
    }

    /// Read-only actions never change state.
    pub fn is_read_only(self) -> bool {
        matches!(
            self,
            Self::ListAllMyBuckets
                | Self::ListBucket
                | Self::ListBucketVersions
                | Self::ListBucketMultipartUploads
                | Self::GetBucketLocation
                | Self::GetBucketVersioning
                | Self::GetBucketCors
                | Self::GetBucketPolicy
                | Self::GetLifecycleConfiguration
                | Self::GetObject
                | Self::GetObjectVersion
                | Self::GetObjectTagging
                | Self::ListMultipartUploadParts
        )
    }

    /// Bucket-level administration (reserved for owners).
    pub fn is_bucket_admin(self) -> bool {
        matches!(
            self,
            Self::CreateBucket
                | Self::DeleteBucket
                | Self::PutBucketVersioning
                | Self::PutBucketCors
                | Self::PutBucketPolicy
                | Self::DeleteBucketPolicy
                | Self::PutLifecycleConfiguration
        )
    }

    /// Managing the bucket policy itself. Owners keep these permissions even
    /// when a policy denies them, so a policy can never lock them out.
    pub fn is_policy_management(self) -> bool {
        matches!(
            self,
            Self::GetBucketPolicy | Self::PutBucketPolicy | Self::DeleteBucketPolicy
        )
    }

    /// Actions on objects (resource `arn:aws:s3:::bucket/key`); the others
    /// act on the bucket (`arn:aws:s3:::bucket`).
    pub fn is_object_level(self) -> bool {
        matches!(
            self,
            Self::GetObject
                | Self::GetObjectVersion
                | Self::PutObject
                | Self::DeleteObject
                | Self::DeleteObjectVersion
                | Self::GetObjectTagging
                | Self::PutObjectTagging
                | Self::DeleteObjectTagging
                | Self::AbortMultipartUpload
                | Self::ListMultipartUploadParts
        )
    }
}

/// An authenticated caller.
#[derive(Debug, Clone)]
pub struct Principal {
    pub access_key_id: String,
    pub tenant_id: TenantId,
    pub user_id: UserId,
    pub role: Role,
    pub bucket_scope: Option<Vec<String>>,
}

pub fn role_allows(role: Role, action: S3Action) -> bool {
    match role {
        Role::Owner => true,
        Role::ReadWrite => !action.is_bucket_admin(),
        Role::ReadOnly => action.is_read_only(),
    }
}

/// Decide whether `principal` may perform `action` on `bucket`.
pub fn authorize(
    principal: &Principal,
    action: S3Action,
    bucket: Option<&str>,
) -> Result<(), String> {
    if let (Some(scope), Some(bucket)) = (&principal.bucket_scope, bucket)
        && !scope.iter().any(|b| b == bucket)
    {
        return Err(format!(
            "access key is not permitted to access bucket '{bucket}'"
        ));
    }
    if !role_allows(principal.role, action) {
        return Err(format!(
            "role '{}' does not grant {}",
            principal.role.as_str(),
            action.as_str()
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn principal(role: Role, scope: Option<Vec<&str>>) -> Principal {
        Principal {
            access_key_id: "JS".into(),
            tenant_id: TenantId::from_raw("ten"),
            user_id: UserId::from_raw("usr"),
            role,
            bucket_scope: scope.map(|s| s.into_iter().map(String::from).collect()),
        }
    }

    #[test]
    fn roles() {
        let ro = principal(Role::ReadOnly, None);
        assert!(authorize(&ro, S3Action::GetObject, Some("b")).is_ok());
        assert!(authorize(&ro, S3Action::PutObject, Some("b")).is_err());
        let rw = principal(Role::ReadWrite, None);
        assert!(authorize(&rw, S3Action::PutObject, Some("b")).is_ok());
        assert!(authorize(&rw, S3Action::DeleteBucket, Some("b")).is_err());
        let owner = principal(Role::Owner, None);
        assert!(authorize(&owner, S3Action::DeleteBucket, Some("b")).is_ok());
    }

    #[test]
    fn bucket_scope() {
        let scoped = principal(Role::Owner, Some(vec!["media"]));
        assert!(authorize(&scoped, S3Action::PutObject, Some("media")).is_ok());
        assert!(authorize(&scoped, S3Action::PutObject, Some("other")).is_err());
        assert!(authorize(&scoped, S3Action::ListAllMyBuckets, None).is_ok());
    }
}
