//! Authorization: S3 actions and role / bucket-scope checks.
//!
//! Evaluation order (deny wins):
//! 1. the key must be active,
//! 2. a bucket-scoped key may only touch its buckets,
//! 3. the role, or a role bound to the key (RBAC), must grant the action.
//!
//! Bucket policies and their explicit-deny statements are combined with this
//! in `storage-s3`; tenant isolation is additionally enforced by the core.

use std::sync::Arc;

use storage_core::types::{Role, TenantId, UserId};

use crate::rbac::{Grants, S3Target};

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
    RestoreObject,
}

impl S3Action {
    /// Every action, in vocabulary order.
    pub const ALL: [S3Action; 27] = [
        Self::ListAllMyBuckets,
        Self::CreateBucket,
        Self::DeleteBucket,
        Self::ListBucket,
        Self::ListBucketVersions,
        Self::ListBucketMultipartUploads,
        Self::GetBucketLocation,
        Self::GetBucketVersioning,
        Self::PutBucketVersioning,
        Self::GetBucketCors,
        Self::PutBucketCors,
        Self::GetBucketPolicy,
        Self::PutBucketPolicy,
        Self::DeleteBucketPolicy,
        Self::GetLifecycleConfiguration,
        Self::PutLifecycleConfiguration,
        Self::GetObject,
        Self::GetObjectVersion,
        Self::PutObject,
        Self::DeleteObject,
        Self::DeleteObjectVersion,
        Self::GetObjectTagging,
        Self::PutObjectTagging,
        Self::DeleteObjectTagging,
        Self::AbortMultipartUpload,
        Self::ListMultipartUploadParts,
        Self::RestoreObject,
    ];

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
            Self::RestoreObject => "s3:RestoreObject",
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
                | Self::RestoreObject
        )
    }
}

/// An authenticated caller.
#[derive(Debug, Clone)]
pub struct Principal {
    pub access_key_id: String,
    pub tenant_id: TenantId,
    pub user_id: UserId,
    /// The key's own role (`access_keys.role`), always granted. `None` for
    /// temporary credentials, which act with their assumed role only.
    pub role: Option<Role>,
    pub bucket_scope: Option<Vec<String>>,
    /// Further permissions: role bindings of the key (RBAC), or the
    /// assumed role of temporary credentials.
    pub grants: Arc<Grants>,
    /// Set for temporary credentials issued by the STS endpoint.
    pub session: Option<Arc<AssumedRole>>,
}

/// Who temporary credentials act for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssumedRole {
    /// The RBAC role.
    pub role: String,
    /// `arn:jafari:iam::<tenant>:role/<role>` (bucket policy principal and
    /// `aws:PrincipalArn`).
    pub role_arn: String,
    /// `arn:jafari:sts::<tenant>:assumed-role/<role>/<session name>`.
    pub arn: String,
    /// `iss` and `sub` of the web identity token.
    pub issuer: String,
    pub subject: String,
    pub session_name: String,
}

impl Principal {
    /// Whether the key's role or one of its bound roles grants `action` on
    /// `target` (bucket scope and bucket policies are checked separately).
    pub fn allows(&self, action: S3Action, target: S3Target<'_>) -> bool {
        self.role.is_some_and(|role| role_allows(role, action))
            || self.grants.allows_s3(action, target)
    }

    /// The role named in denials.
    fn role_name(&self) -> &str {
        match (&self.session, self.role) {
            (Some(session), _) => &session.role,
            (None, Some(role)) => role.as_str(),
            (None, None) => "-",
        }
    }
}

pub fn role_allows(role: Role, action: S3Action) -> bool {
    match role {
        Role::Owner => true,
        Role::ReadWrite => !action.is_bucket_admin(),
        Role::ReadOnly => action.is_read_only(),
    }
}

/// Decide whether `principal` may perform `action` on `bucket` (and `key`).
pub fn authorize(
    principal: &Principal,
    action: S3Action,
    bucket: Option<&str>,
    key: Option<&str>,
) -> Result<(), String> {
    if let (Some(scope), Some(bucket)) = (&principal.bucket_scope, bucket)
        && !scope.iter().any(|b| b == bucket)
    {
        return Err(format!(
            "access key is not permitted to access bucket '{bucket}'"
        ));
    }
    if !principal.allows(
        action,
        S3Target {
            bucket,
            key,
            list_prefix: None,
        },
    ) {
        return Err(format!(
            "role '{}' does not grant {}",
            principal.role_name(),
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
            role: Some(role),
            bucket_scope: scope.map(|s| s.into_iter().map(String::from).collect()),
            grants: Arc::default(),
            session: None,
        }
    }

    #[test]
    fn roles() {
        let ro = principal(Role::ReadOnly, None);
        assert!(authorize(&ro, S3Action::GetObject, Some("b"), None).is_ok());
        assert!(authorize(&ro, S3Action::PutObject, Some("b"), None).is_err());
        let rw = principal(Role::ReadWrite, None);
        assert!(authorize(&rw, S3Action::PutObject, Some("b"), None).is_ok());
        assert!(authorize(&rw, S3Action::DeleteBucket, Some("b"), None).is_err());
        let owner = principal(Role::Owner, None);
        assert!(authorize(&owner, S3Action::DeleteBucket, Some("b"), None).is_ok());
        // A restore changes state: writers may, readers may not.
        assert!(authorize(&rw, S3Action::RestoreObject, Some("b"), Some("k")).is_ok());
        assert!(authorize(&ro, S3Action::RestoreObject, Some("b"), Some("k")).is_err());
        assert!(S3Action::RestoreObject.is_object_level());
    }

    #[test]
    fn bucket_scope() {
        let scoped = principal(Role::Owner, Some(vec!["media"]));
        assert!(authorize(&scoped, S3Action::PutObject, Some("media"), None).is_ok());
        assert!(authorize(&scoped, S3Action::PutObject, Some("other"), None).is_err());
        assert!(authorize(&scoped, S3Action::ListAllMyBuckets, None, None).is_ok());
    }

    #[test]
    fn bound_roles_add_permissions() {
        use storage_core::rbac::Permission;
        let mut reader = principal(Role::ReadOnly, None);
        assert!(authorize(&reader, S3Action::PutObject, Some("media"), Some("up/a")).is_err());
        reader.grants = Arc::new(Grants::from_rows(vec![(
            "uploader".into(),
            Permission {
                action: "s3:PutObject".into(),
                bucket: Some("media".into()),
                prefix: Some("up/".into()),
            },
        )]));
        assert!(authorize(&reader, S3Action::PutObject, Some("media"), Some("up/a")).is_ok());
        assert!(authorize(&reader, S3Action::PutObject, Some("media"), Some("other")).is_err());
        assert!(authorize(&reader, S3Action::DeleteObject, Some("media"), Some("up/a")).is_err());
    }
}
