//! Role-based access control: roles, their permissions and the bindings
//! that grant roles to principals.
//!
//! * A **role** is a named, ordered list of [`Permission`]s. Built-in roles
//!   are seeded by the schema and immutable; custom roles are created by
//!   administrators.
//! * A **permission** names an action (or a pattern of actions, see
//!   `storage_auth::rbac` for the vocabulary) and, for data-plane actions,
//!   optionally a bucket (pattern) and a key prefix.
//! * A **binding** grants one role to one principal: an access key, an
//!   OpenID Connect user (by subject), an OpenID Connect group or an admin
//!   account (by username).
//!
//! This module only holds the data model and its shape limits; the action
//! vocabulary and the evaluation live in `storage-auth`, which owns the
//! request-time decisions.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::errors::{Result, StorageError};

/// Most permissions in one role.
pub const MAX_PERMISSIONS: usize = 64;
/// Longest role description (characters).
pub const MAX_DESCRIPTION: usize = 512;
/// Longest principal id (access key id, OIDC subject or group name).
pub const MAX_PRINCIPAL_ID: usize = 256;
/// Longest bucket pattern or key prefix in a permission.
pub const MAX_RESOURCE: usize = 1024;

/// Who a binding grants a role to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PrincipalKind {
    /// An S3 access key (by access key id).
    AccessKey,
    /// An OpenID Connect user (by the configured user claim, `sub` by default).
    OidcUser,
    /// An OpenID Connect group (from the configured groups claim).
    OidcGroup,
    /// An admin account signing in with username and password (by username).
    AdminUser,
}

impl PrincipalKind {
    pub const ALL: [PrincipalKind; 4] = [
        Self::AccessKey,
        Self::OidcUser,
        Self::OidcGroup,
        Self::AdminUser,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::AccessKey => "access-key",
            Self::OidcUser => "oidc-user",
            Self::OidcGroup => "oidc-group",
            Self::AdminUser => "admin-user",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.as_str() == raw)
    }
}

/// One principal: kind and id.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PrincipalRef {
    pub kind: PrincipalKind,
    pub id: String,
}

impl PrincipalRef {
    pub fn new(kind: PrincipalKind, id: impl Into<String>) -> Self {
        Self {
            kind,
            id: id.into(),
        }
    }

    pub fn validate(&self) -> Result<()> {
        if self.id.is_empty() || self.id.chars().count() > MAX_PRINCIPAL_ID {
            return Err(StorageError::invalid_argument(format!(
                "principal id must be 1 to {MAX_PRINCIPAL_ID} characters"
            )));
        }
        if self.id.chars().any(char::is_control) {
            return Err(StorageError::invalid_argument(
                "principal id must not contain control characters",
            ));
        }
        Ok(())
    }
}

/// One grant of a role.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Permission {
    /// Action name or pattern (`s3:GetObject`, `s3:Get*`, `admin:Read`, `*`).
    pub action: String,
    /// Bucket name, or a pattern ending in `*`; `None` = every bucket.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bucket: Option<String>,
    /// Key prefix; `None` = every key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix: Option<String>,
}

impl Permission {
    pub fn action(action: impl Into<String>) -> Self {
        Self {
            action: action.into(),
            bucket: None,
            prefix: None,
        }
    }
}

/// A role with its permissions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleRecord {
    pub name: String,
    pub description: Option<String>,
    /// Seeded by the schema; cannot be changed or deleted.
    pub builtin: bool,
    pub permissions: Vec<Permission>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// A role granted to a principal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleBinding {
    pub id: i64,
    pub role: String,
    pub principal: PrincipalRef,
    pub created_at: DateTime<Utc>,
    /// Who created it (audit actor id), if known.
    pub created_by: Option<String>,
}

/// Filter for listing bindings, ordered by id.
#[derive(Debug, Clone, Default)]
pub struct BindingFilter {
    pub role: Option<String>,
    pub principal_kind: Option<PrincipalKind>,
    pub principal_id: Option<String>,
    /// Continue after this binding id (cursor).
    pub after_id: i64,
    pub limit: u32,
}

/// Result of changing or deleting a role.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoleChange {
    Done,
    NotFound,
    /// Built-in roles are immutable.
    Builtin,
    /// The role is still bound to this many principals (delete only).
    InUse(u64),
}

/// Result of creating a binding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BindingCreated {
    Created(RoleBinding),
    NoSuchRole,
    /// The same role is already bound to the principal.
    Exists,
}

/// Role names: lowercase letters, digits, `.`, `_` and `-`, starting with a
/// letter or digit, at most 63 characters.
pub fn validate_role_name(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name.len() <= 63
        && name
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && name.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
        });
    if ok {
        Ok(())
    } else {
        Err(StorageError::invalid_argument(
            "role names are 1 to 63 lowercase letters, digits, '.', '_' or '-', \
             starting with a letter or digit",
        ))
    }
}

/// Shape limits of a role definition (the action vocabulary is checked by
/// the authorization layer).
pub fn validate_role_shape(description: Option<&str>, permissions: &[Permission]) -> Result<()> {
    if description.is_some_and(|d| d.chars().count() > MAX_DESCRIPTION) {
        return Err(StorageError::invalid_argument(format!(
            "description is longer than {MAX_DESCRIPTION} characters"
        )));
    }
    if permissions.len() > MAX_PERMISSIONS {
        return Err(StorageError::invalid_argument(format!(
            "a role has at most {MAX_PERMISSIONS} permissions"
        )));
    }
    for p in permissions {
        for value in [p.bucket.as_deref(), p.prefix.as_deref()]
            .into_iter()
            .flatten()
        {
            if value.len() > MAX_RESOURCE || value.chars().any(char::is_control) {
                return Err(StorageError::invalid_argument(format!(
                    "bucket and prefix are at most {MAX_RESOURCE} bytes without control characters"
                )));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn role_names() {
        for good in ["admin", "read-only", "team.media_2", "0ps"] {
            assert!(validate_role_name(good).is_ok(), "{good}");
        }
        for bad in ["", "Admin", "-x", "a b", "x/y", &"a".repeat(64)] {
            assert!(validate_role_name(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn principal_kinds_round_trip() {
        for kind in PrincipalKind::ALL {
            assert_eq!(PrincipalKind::parse(kind.as_str()), Some(kind));
        }
        assert!(
            PrincipalRef::new(PrincipalKind::OidcUser, "")
                .validate()
                .is_err()
        );
        assert!(
            PrincipalRef::new(PrincipalKind::OidcGroup, "a\nb")
                .validate()
                .is_err()
        );
    }

    #[test]
    fn shape_limits() {
        let many = vec![Permission::action("s3:GetObject"); MAX_PERMISSIONS + 1];
        assert!(validate_role_shape(None, &many).is_err());
        assert!(validate_role_shape(Some(&"x".repeat(MAX_DESCRIPTION + 1)), &[]).is_err());
        assert!(validate_role_shape(Some("ok"), &many[..2]).is_ok());
    }
}
