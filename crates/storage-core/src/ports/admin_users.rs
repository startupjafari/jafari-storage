//! Admin account port (migration 0018).
//!
//! Every mutation is one transaction. Usernames reach the store already
//! normalized (lowercase, see [`crate::admin_users::normalize_username`]).
//! An account's roles are its RBAC bindings with principal kind
//! `admin-user`; deleting the account removes them.

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use crate::admin_users::{AdminUser, AdminUserCreated, AdminUserDeleted, AdminUserUpdate};
use crate::errors::Result;

#[async_trait]
pub trait AdminUserStore: Send + Sync {
    /// Create an account and bind `roles` to it, atomically. Nothing is
    /// created when the username is taken or a role does not exist.
    async fn create_admin_user(
        &self,
        user: &AdminUser,
        roles: &[String],
        created_by: Option<&str>,
    ) -> Result<AdminUserCreated>;
    /// An account with its roles.
    async fn get_admin_user(&self, username: &str) -> Result<Option<AdminUser>>;
    /// Accounts by username after `after` (at most
    /// [`crate::admin_users::MAX_ADMIN_USERS_PER_PAGE`]), with their roles.
    async fn list_admin_users(&self, after: Option<&str>, limit: u32) -> Result<Vec<AdminUser>>;
    /// Whether any account exists (`enabled_only`: any enabled account).
    async fn admin_users_exist(&self, enabled_only: bool) -> Result<bool>;
    /// Change the display name and/or the disabled flag. Returns the
    /// updated account, `None` when it does not exist.
    async fn update_admin_user(
        &self,
        username: &str,
        update: &AdminUserUpdate,
        at: DateTime<Utc>,
    ) -> Result<Option<AdminUser>>;
    /// Replace the password hash (and `password_changed_at`). Returns false
    /// when the account does not exist.
    async fn set_admin_user_password(
        &self,
        username: &str,
        password_hash: &str,
        at: DateTime<Utc>,
    ) -> Result<bool>;
    /// Remember a successful sign-in.
    async fn record_admin_login(&self, username: &str, at: DateTime<Utc>) -> Result<()>;
    /// Delete an account and its bindings, unless it is the last enabled
    /// account bound to `protected_role` (the built-in `admin`).
    async fn delete_admin_user(
        &self,
        username: &str,
        protected_role: &str,
    ) -> Result<AdminUserDeleted>;
}
