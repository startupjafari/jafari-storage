//! Admin accounts outside the admin API: the bootstrap account from
//! configuration and the `jafari-storage admin-user` commands.
//!
//! The rules are the API's: normalized usernames, the password policy,
//! argon2id hashes, roles granted as `admin-user` bindings, and an audit
//! entry for every change.

use anyhow::{Context, bail};
use chrono::Utc;
use serde_json::json;
use storage_auth::passwords;
use storage_core::admin_users::{
    AdminUser, AdminUserCreated, MAX_ADMIN_USERS_PER_PAGE, normalize_display_name,
    normalize_username,
};
use storage_core::audit::{Actor, AuditEvent, actions};

use crate::Runtime;

/// The built-in role the bootstrap account gets.
pub const ADMIN_ROLE: &str = "admin";

/// What to create.
#[derive(Clone, Copy)]
pub struct NewAdminUser<'a> {
    pub username: &'a str,
    pub display_name: Option<&'a str>,
    pub password: &'a str,
    pub roles: &'a [String],
}

/// Create an admin account (and bind its roles), as `actor`.
pub async fn create_admin_user(
    rt: &Runtime,
    new: NewAdminUser<'_>,
    actor: Actor,
    source: &str,
) -> anyhow::Result<AdminUser> {
    let username = normalize_username(new.username)?;
    let display_name = normalize_display_name(new.display_name.unwrap_or(""), &username)?;
    passwords::check_policy(&username, new.password)?;
    let mut roles: Vec<String> = new.roles.iter().map(|r| r.trim().to_owned()).collect();
    roles.sort();
    roles.dedup();
    let hash = passwords::hash(new.password).await?;
    let now = Utc::now();
    let user = AdminUser {
        username: username.clone(),
        display_name,
        password_hash: hash,
        created_at: now,
        updated_at: now,
        password_changed_at: now,
        last_login_at: None,
        disabled: false,
        roles: Vec::new(),
    };
    let created_by = format!(
        "{}:{}",
        actor.kind.as_str(),
        actor.id.as_deref().unwrap_or("")
    );
    let created = match rt
        .metadata
        .create_admin_user(&user, &roles, Some(created_by.trim_end_matches(':')))
        .await?
    {
        AdminUserCreated::Created(user) => user,
        AdminUserCreated::Exists => bail!("an admin account named '{username}' exists"),
        AdminUserCreated::NoSuchRole(role) => bail!("role '{role}' does not exist"),
    };
    rt.audit
        .record(
            AuditEvent::success(actor, actions::ADMIN_USER_CREATE, &username).detail(json!({
                "displayName": created.display_name,
                "roles": created.roles,
                "source": source,
            })),
        )
        .await;
    Ok(created)
}

/// Set an account's password. Sessions opened with the old password end
/// at their next request, on every node.
pub async fn reset_admin_password(
    rt: &Runtime,
    username: &str,
    password: &str,
    actor: Actor,
) -> anyhow::Result<()> {
    let username = normalize_username(username)?;
    passwords::check_policy(&username, password)?;
    let hash = passwords::hash(password).await?;
    if !rt
        .metadata
        .set_admin_user_password(&username, &hash, Utc::now())
        .await?
    {
        bail!("no admin account named '{username}'");
    }
    rt.audit
        .record(AuditEvent::success(
            actor,
            actions::ADMIN_USER_PASSWORD,
            &username,
        ))
        .await;
    Ok(())
}

/// Every admin account, in username order.
pub async fn list_admin_users(rt: &Runtime) -> anyhow::Result<Vec<AdminUser>> {
    let mut all = Vec::new();
    let mut after: Option<String> = None;
    loop {
        let page = rt
            .metadata
            .list_admin_users(after.as_deref(), MAX_ADMIN_USERS_PER_PAGE)
            .await?;
        let full = page.len() == MAX_ADMIN_USERS_PER_PAGE as usize;
        after = page.last().map(|u| u.username.clone());
        all.extend(page);
        if !full {
            return Ok(all);
        }
    }
}

/// Create the configured bootstrap account (bound to `admin`) when no
/// admin account exists yet. Idempotent; never touches existing accounts.
pub async fn bootstrap_admin_user(rt: &Runtime) -> anyhow::Result<()> {
    let (Some(username), Some(password)) = (
        &rt.config.bootstrap.admin_username,
        &rt.config.bootstrap.admin_password,
    ) else {
        return Ok(());
    };
    if rt.metadata.admin_users_exist(false).await? {
        return Ok(());
    }
    let roles = [ADMIN_ROLE.to_owned()];
    let new = NewAdminUser {
        username,
        display_name: None,
        password: password.expose(),
        roles: &roles,
    };
    match create_admin_user(rt, new, Actor::system(), "bootstrap").await {
        Ok(user) => {
            tracing::info!(username = %user.username, "created the bootstrap admin account");
            Ok(())
        }
        // Another node of the cluster created it first.
        Err(_) if rt.metadata.admin_users_exist(false).await? => Ok(()),
        Err(e) => Err(e).context("cannot create the bootstrap admin account"),
    }
}
