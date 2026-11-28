//! RBAC port: roles, permissions and role bindings (migration 0013).
//!
//! Every mutation is one transaction. Built-in roles are seeded by the
//! schema and never changed through this port.

use async_trait::async_trait;

use crate::errors::Result;
use crate::rbac::{
    BindingCreated, BindingFilter, Permission, PrincipalRef, RoleBinding, RoleChange, RoleRecord,
};

/// Most principals in one [`RbacStore::permissions_for`] call.
pub const MAX_PRINCIPALS_PER_LOOKUP: usize = 256;
/// Most permissions one lookup returns.
pub const MAX_PERMISSIONS_PER_LOOKUP: u32 = 10_000;

#[async_trait]
pub trait RbacStore: Send + Sync {
    /// Roles by name after `after`, built-in and custom alike.
    async fn list_roles(&self, after: Option<&str>, limit: u32) -> Result<Vec<RoleRecord>>;
    async fn get_role(&self, name: &str) -> Result<Option<RoleRecord>>;
    /// Create a custom role. Returns false (and changes nothing) when a role
    /// with this name exists.
    async fn create_role(
        &self,
        name: &str,
        description: Option<&str>,
        permissions: &[Permission],
    ) -> Result<bool>;
    /// Replace the description and permissions of a custom role.
    async fn update_role(
        &self,
        name: &str,
        description: Option<&str>,
        permissions: &[Permission],
    ) -> Result<RoleChange>;
    /// Delete a custom role that no binding refers to.
    async fn delete_role(&self, name: &str) -> Result<RoleChange>;
    async fn create_binding(
        &self,
        role: &str,
        principal: &PrincipalRef,
        created_by: Option<&str>,
    ) -> Result<BindingCreated>;
    /// Returns the removed binding.
    async fn delete_binding(&self, id: i64) -> Result<Option<RoleBinding>>;
    async fn list_bindings(&self, filter: &BindingFilter) -> Result<Vec<RoleBinding>>;
    /// Every permission granted to any of `principals` through bindings, as
    /// `(role, permission)` (at most [`MAX_PERMISSIONS_PER_LOOKUP`]).
    async fn permissions_for(
        &self,
        principals: &[PrincipalRef],
    ) -> Result<Vec<(String, Permission)>>;
    /// Permissions of the named roles (config-defined bindings), as
    /// `(role, permission)`; unknown names are ignored.
    async fn role_permissions(&self, roles: &[String]) -> Result<Vec<(String, Permission)>>;
}
