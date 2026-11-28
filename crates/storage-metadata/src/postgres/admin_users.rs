//! PostgreSQL implementation of the admin account table (mirrors
//! `sqlite/admin_users.rs`). Writes go through the SERIALIZABLE + retry
//! helper, so the last-admin check holds under concurrent deletes.

use std::collections::HashMap;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::postgres::PgRow;
use sqlx::{AssertSqlSafe, PgConnection, Row};
use storage_core::admin_users::{
    AdminUser, AdminUserCreated, AdminUserDeleted, AdminUserUpdate, MAX_ADMIN_USERS_PER_PAGE,
};
use storage_core::errors::Result;
use storage_core::ports::AdminUserStore;

use super::rows::ts;
use super::{PgMetadataStore, PgResult, db};

const COLUMNS: &str = "username, display_name, password_hash, created_at, updated_at, \
                       password_changed_at, last_login_at, disabled";

fn user_from_row(row: &PgRow) -> Result<AdminUser> {
    Ok(AdminUser {
        username: row.try_get("username").map_err(db)?,
        display_name: row.try_get("display_name").map_err(db)?,
        password_hash: row.try_get("password_hash").map_err(db)?,
        created_at: ts(row.try_get("created_at").map_err(db)?),
        updated_at: ts(row.try_get("updated_at").map_err(db)?),
        password_changed_at: ts(row.try_get("password_changed_at").map_err(db)?),
        last_login_at: row
            .try_get::<Option<i64>, _>("last_login_at")
            .map_err(db)?
            .map(ts),
        disabled: row.try_get("disabled").map_err(db)?,
        roles: Vec::new(),
    })
}

/// Fill in the roles bound to each account.
async fn load_roles(conn: &mut PgConnection, users: &mut [AdminUser]) -> PgResult<()> {
    if users.is_empty() {
        return Ok(());
    }
    let names: Vec<String> = users.iter().map(|u| u.username.clone()).collect();
    let rows = sqlx::query(
        "SELECT principal_id, role FROM rbac_bindings
         WHERE principal_kind = 'admin-user' AND principal_id = ANY($1)
         ORDER BY principal_id, role",
    )
    .bind(&names)
    .fetch_all(&mut *conn)
    .await?;
    let mut by_user: HashMap<String, Vec<String>> = HashMap::new();
    for row in rows {
        by_user
            .entry(row.try_get("principal_id")?)
            .or_default()
            .push(row.try_get("role")?);
    }
    for user in users {
        user.roles = by_user.remove(&user.username).unwrap_or_default();
    }
    Ok(())
}

async fn fetch_user(conn: &mut PgConnection, username: &str) -> PgResult<Option<AdminUser>> {
    let row = sqlx::query(AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM admin_users WHERE username = $1"
    )))
    .bind(username)
    .fetch_optional(&mut *conn)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let mut users = [user_from_row(&row)?];
    load_roles(conn, &mut users).await?;
    let [user] = users;
    Ok(Some(user))
}

#[async_trait]
impl AdminUserStore for PgMetadataStore {
    async fn create_admin_user(
        &self,
        user: &AdminUser,
        roles: &[String],
        created_by: Option<&str>,
    ) -> Result<AdminUserCreated> {
        write_tx!(self, |tx| {
            for role in roles {
                let exists: Option<i32> =
                    sqlx::query_scalar("SELECT 1 FROM rbac_roles WHERE name = $1")
                        .bind(role)
                        .fetch_optional(&mut *tx)
                        .await?;
                if exists.is_none() {
                    return Ok(AdminUserCreated::NoSuchRole(role.clone()));
                }
            }
            let inserted = sqlx::query(
                "INSERT INTO admin_users (username, display_name, password_hash, created_at,
                     updated_at, password_changed_at, last_login_at, disabled)
                 VALUES ($1, $2, $3, $4, $5, $6, NULL, $7)
                 ON CONFLICT (username) DO NOTHING",
            )
            .bind(&user.username)
            .bind(&user.display_name)
            .bind(&user.password_hash)
            .bind(user.created_at.timestamp_millis())
            .bind(user.updated_at.timestamp_millis())
            .bind(user.password_changed_at.timestamp_millis())
            .bind(user.disabled)
            .execute(&mut *tx)
            .await?
            .rows_affected();
            if inserted == 0 {
                return Ok(AdminUserCreated::Exists);
            }
            // DO NOTHING: a role named twice is bound once.
            for role in roles {
                sqlx::query(
                    "INSERT INTO rbac_bindings (role, principal_kind, principal_id, created_at,
                         created_by)
                     VALUES ($1, 'admin-user', $2, $3, $4)
                     ON CONFLICT (principal_kind, principal_id, role) DO NOTHING",
                )
                .bind(role)
                .bind(&user.username)
                .bind(user.created_at.timestamp_millis())
                .bind(created_by)
                .execute(&mut *tx)
                .await?;
            }
            Ok(match fetch_user(&mut tx, &user.username).await? {
                Some(user) => AdminUserCreated::Created(user),
                None => AdminUserCreated::Exists,
            })
        })
    }

    async fn get_admin_user(&self, username: &str) -> Result<Option<AdminUser>> {
        let mut tx = self.begin_snapshot().await?;
        let user = fetch_user(&mut tx, username).await?;
        tx.commit().await.map_err(db)?;
        Ok(user)
    }

    async fn list_admin_users(&self, after: Option<&str>, limit: u32) -> Result<Vec<AdminUser>> {
        let mut tx = self.begin_snapshot().await?;
        let rows = sqlx::query(AssertSqlSafe(format!(
            "SELECT {COLUMNS} FROM admin_users
             WHERE $1::TEXT IS NULL OR username > $1 ORDER BY username LIMIT $2"
        )))
        .bind(after)
        .bind(i64::from(limit.clamp(1, MAX_ADMIN_USERS_PER_PAGE)))
        .fetch_all(&mut *tx)
        .await
        .map_err(db)?;
        let mut users = rows.iter().map(user_from_row).collect::<Result<Vec<_>>>()?;
        load_roles(&mut tx, &mut users).await?;
        tx.commit().await.map_err(db)?;
        Ok(users)
    }

    async fn admin_users_exist(&self, enabled_only: bool) -> Result<bool> {
        let found: Option<i32> =
            sqlx::query_scalar("SELECT 1 FROM admin_users WHERE NOT $1 OR NOT disabled LIMIT 1")
                .bind(enabled_only)
                .fetch_optional(&self.pool)
                .await
                .map_err(db)?;
        Ok(found.is_some())
    }

    async fn update_admin_user(
        &self,
        username: &str,
        update: &AdminUserUpdate,
        at: DateTime<Utc>,
    ) -> Result<Option<AdminUser>> {
        write_tx!(self, |tx| {
            let changed = sqlx::query(
                "UPDATE admin_users
                 SET display_name = COALESCE($1, display_name),
                     disabled = COALESCE($2, disabled),
                     updated_at = $3
                 WHERE username = $4",
            )
            .bind(update.display_name.as_deref())
            .bind(update.disabled)
            .bind(at.timestamp_millis())
            .bind(username)
            .execute(&mut *tx)
            .await?
            .rows_affected();
            if changed == 0 {
                return Ok(None);
            }
            fetch_user(&mut tx, username).await
        })
    }

    async fn set_admin_user_password(
        &self,
        username: &str,
        password_hash: &str,
        at: DateTime<Utc>,
    ) -> Result<bool> {
        let at = at.timestamp_millis();
        write_tx!(self, |tx| {
            let changed = sqlx::query(
                "UPDATE admin_users
                 SET password_hash = $1, password_changed_at = $2, updated_at = $2
                 WHERE username = $3",
            )
            .bind(password_hash)
            .bind(at)
            .bind(username)
            .execute(&mut *tx)
            .await?
            .rows_affected();
            Ok(changed > 0)
        })
    }

    async fn record_admin_login(&self, username: &str, at: DateTime<Utc>) -> Result<()> {
        write_tx!(self, |tx| {
            sqlx::query("UPDATE admin_users SET last_login_at = $1 WHERE username = $2")
                .bind(at.timestamp_millis())
                .bind(username)
                .execute(&mut *tx)
                .await?;
            Ok(())
        })
    }

    async fn delete_admin_user(
        &self,
        username: &str,
        protected_role: &str,
    ) -> Result<AdminUserDeleted> {
        write_tx!(self, |tx| {
            let Some(user) = fetch_user(&mut tx, username).await? else {
                return Ok(AdminUserDeleted::NotFound);
            };
            if !user.disabled && user.roles.iter().any(|r| r == protected_role) {
                let others: i64 = sqlx::query_scalar(
                    "SELECT COUNT(*) FROM rbac_bindings b
                     JOIN admin_users u ON u.username = b.principal_id
                     WHERE b.principal_kind = 'admin-user' AND b.role = $1
                       AND NOT u.disabled AND u.username <> $2",
                )
                .bind(protected_role)
                .bind(username)
                .fetch_one(&mut *tx)
                .await?;
                if others == 0 {
                    return Ok(AdminUserDeleted::LastAdmin);
                }
            }
            sqlx::query("DELETE FROM admin_users WHERE username = $1")
                .bind(username)
                .execute(&mut *tx)
                .await?;
            // The account's bindings go with it (a later account with the
            // same name must not inherit them).
            sqlx::query(
                "DELETE FROM rbac_bindings WHERE principal_kind = 'admin-user' AND principal_id = $1",
            )
            .bind(username)
            .execute(&mut *tx)
            .await?;
            Ok(AdminUserDeleted::Deleted(user))
        })
    }
}
