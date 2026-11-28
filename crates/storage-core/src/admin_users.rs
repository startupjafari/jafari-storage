//! Admin accounts: people who sign in to the admin plane with a username
//! and a password (migration 0018).
//!
//! An account carries no permissions of its own: like OpenID Connect users,
//! it gets them from RBAC bindings of the principal `admin-user:<username>`.
//! Only the password's PHC string (argon2id) is stored; hashing and the
//! password policy live in `storage-auth`, which owns credentials.
//!
//! Usernames are case-insensitive: they are normalized to lowercase before
//! they reach the store, which keeps them unique.

use chrono::{DateTime, Utc};

use crate::errors::{Result, StorageError};

/// Shortest and longest username.
pub const MIN_USERNAME: usize = 3;
pub const MAX_USERNAME: usize = 64;
/// Longest display name (characters).
pub const MAX_DISPLAY_NAME: usize = 128;
/// Most roles granted when an account is created.
pub const MAX_INITIAL_ROLES: usize = 16;
/// Most accounts one listing returns.
pub const MAX_ADMIN_USERS_PER_PAGE: u32 = 1000;

/// One admin account.
#[derive(Clone, PartialEq, Eq)]
pub struct AdminUser {
    /// Lowercase `[a-z0-9._-]{3,64}`.
    pub username: String,
    pub display_name: String,
    /// PHC string of the password (argon2id). Never leaves the server.
    pub password_hash: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub password_changed_at: DateTime<Utc>,
    pub last_login_at: Option<DateTime<Utc>>,
    /// Disabled accounts cannot sign in.
    pub disabled: bool,
    /// Roles bound to the account, by name (read side; ignored on create).
    pub roles: Vec<String>,
}

impl std::fmt::Debug for AdminUser {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AdminUser")
            .field("username", &self.username)
            .field("display_name", &self.display_name)
            .field("disabled", &self.disabled)
            .field("roles", &self.roles)
            .field("password_changed_at", &self.password_changed_at)
            .finish_non_exhaustive()
    }
}

/// Result of creating an account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdminUserCreated {
    Created(AdminUser),
    /// An account with this username exists.
    Exists,
    /// One of the initial roles does not exist (nothing was created).
    NoSuchRole(String),
}

/// Changes to an account's profile and state (`None`: unchanged).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AdminUserUpdate {
    pub display_name: Option<String>,
    pub disabled: Option<bool>,
}

/// Result of deleting an account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdminUserDeleted {
    /// Deleted, together with its role bindings.
    Deleted(AdminUser),
    NotFound,
    /// It is the last enabled account bound to the protected role.
    LastAdmin,
}

/// Normalize and check a username: lowercase letters, digits, `.`, `_` and
/// `-`, 3 to 64 characters. Input is case-insensitive (`Alice` is `alice`).
pub fn normalize_username(raw: &str) -> Result<String> {
    let name = raw.trim().to_ascii_lowercase();
    let ok = (MIN_USERNAME..=MAX_USERNAME).contains(&name.len())
        && name.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
        });
    if ok {
        Ok(name)
    } else {
        Err(StorageError::invalid_argument(format!(
            "usernames are {MIN_USERNAME} to {MAX_USERNAME} letters, digits, '.', '_' or '-'"
        )))
    }
}

/// Trim and check a display name; empty means "use the username".
pub fn normalize_display_name(raw: &str, username: &str) -> Result<String> {
    let name = raw.trim();
    if name.chars().count() > MAX_DISPLAY_NAME {
        return Err(StorageError::invalid_argument(format!(
            "display names are at most {MAX_DISPLAY_NAME} characters"
        )));
    }
    if name.chars().any(char::is_control) {
        return Err(StorageError::invalid_argument(
            "display names must not contain control characters",
        ));
    }
    Ok(if name.is_empty() {
        username.to_owned()
    } else {
        name.to_owned()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usernames() {
        assert_eq!(normalize_username(" Alice.Ops ").unwrap(), "alice.ops");
        for good in ["abc", "a-b_c.d", "007", &"x".repeat(64)] {
            assert!(normalize_username(good).is_ok(), "{good}");
        }
        for bad in ["", "ab", "a b", "ali@ce", "émile", "a/b", &"x".repeat(65)] {
            assert!(normalize_username(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn display_names() {
        assert_eq!(normalize_display_name("  ", "alice").unwrap(), "alice");
        assert_eq!(
            normalize_display_name(" Alice A. ", "alice").unwrap(),
            "Alice A."
        );
        assert!(normalize_display_name(&"é".repeat(128), "a").is_ok());
        assert!(normalize_display_name(&"é".repeat(129), "a").is_err());
        assert!(normalize_display_name("a\nb", "a").is_err());
    }
}
