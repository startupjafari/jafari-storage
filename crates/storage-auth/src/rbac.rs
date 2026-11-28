//! RBAC: the action vocabulary, permission validation and evaluation.
//!
//! # Vocabulary
//!
//! * **Data plane:** every S3 action the gateway authorizes
//!   ([`S3Action::ALL`], e.g. `s3:GetObject`), which JTP resources map to.
//! * **Admin plane:** [`AdminAction`] (`admin:Read`, `admin:ReadAudit`,
//!   `admin:ManageAccessKeys`, …), one per group of admin endpoints.
//!
//! A permission's action is an exact name or a pattern ending in `*`
//! (`*`, `s3:*`, `admin:*`, `s3:Get*`), compared case-insensitively. A
//! pattern must match at least one known action.
//!
//! # Resource scoping (data plane only)
//!
//! * `bucket`: the request must address that bucket, or one whose name
//!   starts with the part before a trailing `*` (`*` alone: any bucket).
//!   Bucket-scoped permissions never grant `s3:ListAllMyBuckets`.
//! * `prefix`: object actions must address a key with this prefix; bucket
//!   listings (`s3:ListBucket`, `s3:ListBucketVersions`,
//!   `s3:ListBucketMultipartUploads`) must ask for a `prefix` that starts
//!   with it. Other bucket-level actions are not granted by a
//!   prefix-scoped permission.
//!
//! Admin-plane permissions cannot be scoped. Permissions only ever add
//! rights: the access key's bucket scope and explicit `Deny` statements of
//! bucket policies still apply on top.

use storage_core::errors::{Result, StorageError};
use storage_core::rbac::{Permission, validate_role_shape};

use crate::policy::S3Action;

/// Groups of admin-plane endpoints.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AdminAction {
    /// Every read (`GET`) endpoint except the audit log.
    Read,
    /// `GET /admin/v1/audit`.
    ReadAudit,
    /// Create, enable, disable and delete access keys.
    ManageAccessKeys,
    /// Create, change and delete roles and bindings. Whoever holds it can
    /// grant themselves anything: treat it as full administration.
    ManageRoles,
    /// Bucket and tenant quotas.
    ManageQuotas,
    /// Intent policies and job retries.
    ManageIntents,
    /// KEK rotation and re-wrapping.
    ManageEncryption,
    /// Cluster nodes, backends, migrations, residency, cache, search index.
    ManageCluster,
    /// Lifecycle runs and reconciliation.
    RunMaintenance,
    /// Revoke temporary credentials (STS sessions).
    ManageStsSessions,
    /// Create, change, disable and delete admin accounts and set their
    /// passwords. Roles are still granted through bindings
    /// (`ManageRoles`).
    ManageUsers,
}

impl AdminAction {
    pub const ALL: [AdminAction; 11] = [
        Self::Read,
        Self::ReadAudit,
        Self::ManageAccessKeys,
        Self::ManageRoles,
        Self::ManageQuotas,
        Self::ManageIntents,
        Self::ManageEncryption,
        Self::ManageCluster,
        Self::RunMaintenance,
        Self::ManageStsSessions,
        Self::ManageUsers,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Read => "admin:Read",
            Self::ReadAudit => "admin:ReadAudit",
            Self::ManageAccessKeys => "admin:ManageAccessKeys",
            Self::ManageRoles => "admin:ManageRoles",
            Self::ManageQuotas => "admin:ManageQuotas",
            Self::ManageIntents => "admin:ManageIntents",
            Self::ManageEncryption => "admin:ManageEncryption",
            Self::ManageCluster => "admin:ManageCluster",
            Self::RunMaintenance => "admin:RunMaintenance",
            Self::ManageStsSessions => "admin:ManageStsSessions",
            Self::ManageUsers => "admin:ManageUsers",
        }
    }
}

/// Every known action name, data plane first.
pub fn known_actions() -> impl Iterator<Item = &'static str> {
    S3Action::ALL
        .iter()
        .map(|a| a.as_str())
        .chain(AdminAction::ALL.iter().map(|a| a.as_str()))
}

/// Patterns worth offering in a user interface (they appear in built-in
/// roles), besides the exact names.
pub const COMMON_PATTERNS: [&str; 5] = ["*", "admin:*", "s3:*", "s3:Get*", "s3:List*"];

const MAX_ACTION_LEN: usize = 128;

/// Whether the action pattern matches the action name.
pub fn action_matches(pattern: &str, action: &str) -> bool {
    match pattern.strip_suffix('*') {
        Some(prefix) => {
            action.len() >= prefix.len()
                && action.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
        }
        None => pattern.eq_ignore_ascii_case(action),
    }
}

fn bucket_matches(pattern: &str, bucket: &str) -> bool {
    match pattern.strip_suffix('*') {
        Some(prefix) => bucket.starts_with(prefix),
        None => pattern == bucket,
    }
}

fn is_admin(action: &str) -> bool {
    !action.starts_with("s3:")
}

/// Check a role definition: shape limits, the vocabulary and scoping rules.
pub fn validate_permissions(description: Option<&str>, permissions: &[Permission]) -> Result<()> {
    validate_role_shape(description, permissions)?;
    for p in permissions {
        validate_permission(p)?;
    }
    Ok(())
}

fn invalid(message: String) -> StorageError {
    StorageError::InvalidArgument(message)
}

fn validate_permission(p: &Permission) -> Result<()> {
    let action = p.action.as_str();
    let stars = action.matches('*').count();
    if action.is_empty()
        || action.len() > MAX_ACTION_LEN
        || stars > 1
        || (stars == 1 && !action.ends_with('*'))
    {
        return Err(invalid(format!(
            "'{action}' is not an action name or a pattern ending in '*'"
        )));
    }
    let mut matched = known_actions().filter(|known| action_matches(action, known));
    let Some(first) = matched.next() else {
        return Err(invalid(format!("'{action}' matches no known action")));
    };
    let touches_admin = is_admin(first) || matched.any(is_admin);
    if p.bucket.is_none() && p.prefix.is_none() {
        return Ok(());
    }
    if touches_admin {
        return Err(invalid(format!(
            "'{action}' covers admin-plane actions, which cannot be scoped to a bucket or prefix"
        )));
    }
    if let Some(bucket) = &p.bucket {
        let name = bucket.strip_suffix('*').unwrap_or(bucket);
        let valid = name.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-' | b'_')
        }) && (bucket.ends_with('*') || !name.is_empty());
        if !valid {
            return Err(invalid(format!(
                "bucket '{bucket}' must be a bucket name or a pattern ending in '*'"
            )));
        }
    }
    if p.prefix.as_deref() == Some("") {
        return Err(invalid("an empty prefix covers every key: omit it".into()));
    }
    Ok(())
}

/// What a data-plane request addresses.
#[derive(Debug, Clone, Copy, Default)]
pub struct S3Target<'a> {
    pub bucket: Option<&'a str>,
    /// Object key (object-level actions).
    pub key: Option<&'a str>,
    /// `prefix` parameter of a listing.
    pub list_prefix: Option<&'a str>,
}

fn is_listing(action: S3Action) -> bool {
    matches!(
        action,
        S3Action::ListBucket | S3Action::ListBucketVersions | S3Action::ListBucketMultipartUploads
    )
}

/// Permissions granted through role bindings, ready to evaluate.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Grants {
    permissions: Vec<Permission>,
    roles: Vec<String>,
}

impl Grants {
    /// From `(role, permission)` rows. Entries that fail validation (a
    /// row written by a newer version, say) are skipped, never widened.
    pub fn from_rows(rows: Vec<(String, Permission)>) -> Self {
        let mut grants = Self::default();
        for (role, permission) in rows {
            if validate_permission(&permission).is_err() {
                tracing::warn!(role, action = %permission.action, "ignoring an invalid stored permission");
                continue;
            }
            if !grants.roles.contains(&role) {
                grants.roles.push(role);
            }
            grants.permissions.push(permission);
        }
        grants
    }

    pub fn is_empty(&self) -> bool {
        self.permissions.is_empty()
    }

    /// The roles the permissions come from.
    pub fn roles(&self) -> &[String] {
        &self.roles
    }

    pub fn permissions(&self) -> &[Permission] {
        &self.permissions
    }

    pub fn allows_s3(&self, action: S3Action, target: S3Target<'_>) -> bool {
        self.permissions
            .iter()
            .any(|p| permission_allows_s3(p, action, target))
    }

    pub fn allows_admin(&self, action: AdminAction) -> bool {
        self.permissions.iter().any(|p| {
            p.bucket.is_none() && p.prefix.is_none() && action_matches(&p.action, action.as_str())
        })
    }

    /// Every admin action, including ones added later (`*` or `admin:*`).
    pub fn allows_all_admin(&self) -> bool {
        self.permissions.iter().any(|p| {
            p.bucket.is_none() && p.prefix.is_none() && matches!(p.action.as_str(), "*" | "admin:*")
        })
    }
}

fn permission_allows_s3(p: &Permission, action: S3Action, target: S3Target<'_>) -> bool {
    if !action_matches(&p.action, action.as_str()) {
        return false;
    }
    if let Some(pattern) = &p.bucket {
        match target.bucket {
            Some(bucket) if bucket_matches(pattern, bucket) => {}
            _ => return false,
        }
    }
    let Some(prefix) = &p.prefix else {
        return true;
    };
    if action.is_object_level() {
        target
            .key
            .is_some_and(|key| key.starts_with(prefix.as_str()))
    } else if is_listing(action) {
        target
            .list_prefix
            .is_some_and(|asked| asked.starts_with(prefix.as_str()))
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use storage_core::types::Role;

    use super::*;
    use crate::policy::role_allows;

    fn p(action: &str, bucket: Option<&str>, prefix: Option<&str>) -> Permission {
        Permission {
            action: action.into(),
            bucket: bucket.map(str::to_owned),
            prefix: prefix.map(str::to_owned),
        }
    }

    fn grants(perms: &[Permission]) -> Grants {
        Grants::from_rows(perms.iter().map(|p| ("r".to_owned(), p.clone())).collect())
    }

    /// The seeded built-in roles (migrations 0013 and 0018), checked
    /// against the access-key roles they stand for.
    fn builtin(role: Role) -> Vec<Permission> {
        let names: &[&str] = match role {
            Role::Owner => &["s3:*"],
            Role::ReadWrite => &[
                "s3:Get*",
                "s3:List*",
                "s3:PutObject",
                "s3:PutObjectTagging",
                "s3:DeleteObject",
                "s3:DeleteObjectVersion",
                "s3:DeleteObjectTagging",
                "s3:AbortMultipartUpload",
                "s3:RestoreObject",
            ],
            Role::ReadOnly => &["s3:Get*", "s3:List*"],
        };
        names.iter().map(|n| p(n, None, None)).collect()
    }

    #[test]
    fn builtin_data_roles_match_access_key_roles() {
        for role in [Role::Owner, Role::ReadWrite, Role::ReadOnly] {
            let g = grants(&builtin(role));
            for action in S3Action::ALL {
                assert_eq!(
                    g.allows_s3(
                        action,
                        S3Target {
                            bucket: Some("b"),
                            key: Some("k"),
                            list_prefix: None
                        }
                    ),
                    role_allows(role, action),
                    "{} / {}",
                    role.as_str(),
                    action.as_str()
                );
            }
            assert!(!g.allows_admin(AdminAction::Read));
        }
    }

    #[test]
    fn patterns() {
        assert!(action_matches("*", "admin:Read"));
        assert!(action_matches("s3:get*", "s3:GetObject"));
        assert!(action_matches("S3:GETOBJECT", "s3:GetObject"));
        assert!(!action_matches("s3:Get", "s3:GetObject"));
        assert!(!action_matches("admin:*", "s3:GetObject"));
    }

    #[test]
    fn validation() {
        let ok = [
            p("*", None, None),
            p("admin:ReadAudit", None, None),
            p("s3:Get*", Some("media"), Some("public/")),
            p("s3:*", Some("team-*"), None),
            p("s3:PutObject", Some("*"), None),
        ];
        for perm in &ok {
            assert!(
                validate_permissions(None, std::slice::from_ref(perm)).is_ok(),
                "{perm:?}"
            );
        }
        let bad = [
            p("", None, None),
            p("s3:Nope", None, None),
            p("s3:*Object", None, None),
            p("**", None, None),
            p("*", Some("b"), None),
            p("admin:Read", None, Some("x/")),
            p("s3:GetObject", Some("Bad Name"), None),
            p("s3:GetObject", Some(""), None),
            p("s3:GetObject", None, Some("")),
        ];
        for perm in &bad {
            assert!(
                validate_permissions(None, std::slice::from_ref(perm)).is_err(),
                "{perm:?}"
            );
        }
    }

    #[test]
    fn scoping() {
        let g = grants(&[
            p("s3:GetObject", Some("media"), Some("public/")),
            p("s3:List*", Some("logs-*"), Some("2026/")),
        ]);
        let get = |bucket, key| {
            g.allows_s3(
                S3Action::GetObject,
                S3Target {
                    bucket: Some(bucket),
                    key: Some(key),
                    list_prefix: None,
                },
            )
        };
        assert!(get("media", "public/a.jpg"));
        assert!(!get("media", "private/a.jpg"));
        assert!(!get("other", "public/a.jpg"));
        let list = |bucket, prefix| {
            g.allows_s3(
                S3Action::ListBucket,
                S3Target {
                    bucket: Some(bucket),
                    key: None,
                    list_prefix: prefix,
                },
            )
        };
        assert!(list("logs-eu", Some("2026/11/")));
        assert!(!list("logs-eu", Some("2025/")));
        assert!(
            !list("logs-eu", None),
            "a listing of everything is wider than the prefix"
        );
        assert!(!list("media", Some("2026/")));
        assert!(!g.allows_s3(S3Action::ListAllMyBuckets, S3Target::default()));
        assert!(!g.allows_s3(
            S3Action::GetBucketLocation,
            S3Target {
                bucket: Some("logs-eu"),
                ..Default::default()
            }
        ));
    }

    #[test]
    fn admin_grants() {
        let viewer = grants(&[p("admin:Read", None, None)]);
        assert!(viewer.allows_admin(AdminAction::Read));
        assert!(!viewer.allows_admin(AdminAction::ReadAudit));
        assert!(!viewer.allows_all_admin());
        let all = grants(&[p("admin:*", None, None)]);
        assert!(AdminAction::ALL.iter().all(|a| all.allows_admin(*a)));
        assert!(all.allows_all_admin());
        assert!(!all.allows_s3(S3Action::GetObject, S3Target::default()));
        let invalid = Grants::from_rows(vec![("r".into(), p("*", Some("b"), None))]);
        assert!(invalid.is_empty(), "invalid stored rows are skipped");
    }
}
