//! SQLite implementation of the admin account table (migration 0018).

use std::collections::HashMap;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::sqlite::SqliteRow;
use sqlx::{AssertSqlSafe, Row};
use storage_core::admin_users::{
    AdminUser, AdminUserCreated, AdminUserDeleted, AdminUserUpdate, MAX_ADMIN_USERS_PER_PAGE,
};
use storage_core::errors::Result;
use storage_core::ports::AdminUserStore;

use super::rows::ts;
use super::{SqliteMetadataStore, db};

const COLUMNS: &str = "username, display_name, password_hash, created_at, updated_at, \
                       password_changed_at, last_login_at, disabled";

fn user_from_row(row: &SqliteRow) -> Result<AdminUser> {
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
        disabled: row.try_get::<i64, _>("disabled").map_err(db)? != 0,
        roles: Vec::new(),
    })
}

/// Fill in the roles bound to each account.
async fn load_roles(conn: &mut sqlx::SqliteConnection, users: &mut [AdminUser]) -> Result<()> {
    if users.is_empty() {
        return Ok(());
    }
    let sql = format!(
        "SELECT principal_id, role FROM rbac_bindings
         WHERE principal_kind = 'admin-user' AND principal_id IN ({})
         ORDER BY principal_id, role",
        vec!["?"; users.len()].join(", ")
    );
    let mut query = sqlx::query(AssertSqlSafe(sql));
    for user in users.iter() {
        query = query.bind(user.username.as_str());
    }
    let mut by_user: HashMap<String, Vec<String>> = HashMap::new();
    for row in query.fetch_all(&mut *conn).await.map_err(db)? {
        by_user
            .entry(row.try_get("principal_id").map_err(db)?)
            .or_default()
            .push(row.try_get("role").map_err(db)?);
    }
    for user in users {
        user.roles = by_user.remove(&user.username).unwrap_or_default();
    }
    Ok(())
}

async fn fetch_user(
    conn: &mut sqlx::SqliteConnection,
    username: &str,
) -> Result<Option<AdminUser>> {
    let row = sqlx::query(AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM admin_users WHERE username = ?"
    )))
    .bind(username)
    .fetch_optional(&mut *conn)
    .await
    .map_err(db)?;
    let Some(row) = row else {
        return Ok(None);
    };
    let mut users = [user_from_row(&row)?];
    load_roles(conn, &mut users).await?;
    let [user] = users;
    Ok(Some(user))
}

#[async_trait]
impl AdminUserStore for SqliteMetadataStore {
    async fn create_admin_user(
        &self,
        user: &AdminUser,
        roles: &[String],
        created_by: Option<&str>,
    ) -> Result<AdminUserCreated> {
        let mut tx = self.begin().await?;
        for role in roles {
            let exists: Option<i64> = sqlx::query_scalar("SELECT 1 FROM rbac_roles WHERE name = ?")
                .bind(role)
                .fetch_optional(&mut *tx)
                .await
                .map_err(db)?;
            if exists.is_none() {
                return Ok(AdminUserCreated::NoSuchRole(role.clone()));
            }
        }
        let inserted = sqlx::query(
            "INSERT INTO admin_users (username, display_name, password_hash, created_at,
                 updated_at, password_changed_at, last_login_at, disabled)
             VALUES (?, ?, ?, ?, ?, ?, NULL, ?)
             ON CONFLICT (username) DO NOTHING",
        )
        .bind(&user.username)
        .bind(&user.display_name)
        .bind(&user.password_hash)
        .bind(user.created_at.timestamp_millis())
        .bind(user.updated_at.timestamp_millis())
        .bind(user.password_changed_at.timestamp_millis())
        .bind(i64::from(user.disabled))
        .execute(&mut *tx)
        .await
        .map_err(db)?
        .rows_affected();
        if inserted == 0 {
            return Ok(AdminUserCreated::Exists);
        }
        // DO NOTHING: a role named twice is bound once.
        for role in roles {
            sqlx::query(
                "INSERT INTO rbac_bindings (role, principal_kind, principal_id, created_at,
                     created_by)
                 VALUES (?, 'admin-user', ?, ?, ?)
                 ON CONFLICT (principal_kind, principal_id, role) DO NOTHING",
            )
            .bind(role)
            .bind(&user.username)
            .bind(user.created_at.timestamp_millis())
            .bind(created_by)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        }
        let created = fetch_user(&mut tx, &user.username).await?;
        tx.commit().await.map_err(db)?;
        Ok(match created {
            Some(user) => AdminUserCreated::Created(user),
            None => AdminUserCreated::Exists,
        })
    }

    async fn get_admin_user(&self, username: &str) -> Result<Option<AdminUser>> {
        let mut tx = self.reader.begin().await.map_err(db)?;
        let user = fetch_user(&mut tx, username).await?;
        tx.commit().await.map_err(db)?;
        Ok(user)
    }

    async fn list_admin_users(&self, after: Option<&str>, limit: u32) -> Result<Vec<AdminUser>> {
        let mut tx = self.reader.begin().await.map_err(db)?;
        let rows = sqlx::query(AssertSqlSafe(format!(
            "SELECT {COLUMNS} FROM admin_users
             WHERE ? IS NULL OR username > ? ORDER BY username LIMIT ?"
        )))
        .bind(after)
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
        let found: Option<i64> =
            sqlx::query_scalar("SELECT 1 FROM admin_users WHERE ? = 0 OR disabled = 0 LIMIT 1")
                .bind(i64::from(enabled_only))
                .fetch_optional(&self.reader)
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
        let mut tx = self.begin().await?;
        let changed = sqlx::query(
            "UPDATE admin_users
             SET display_name = COALESCE(?, display_name),
                 disabled = COALESCE(?, disabled),
                 updated_at = ?
             WHERE username = ?",
        )
        .bind(update.display_name.as_deref())
        .bind(update.disabled.map(i64::from))
        .bind(at.timestamp_millis())
        .bind(username)
        .execute(&mut *tx)
        .await
        .map_err(db)?
        .rows_affected();
        if changed == 0 {
            return Ok(None);
        }
        let user = fetch_user(&mut tx, username).await?;
        tx.commit().await.map_err(db)?;
        Ok(user)
    }

    async fn set_admin_user_password(
        &self,
        username: &str,
        password_hash: &str,
        at: DateTime<Utc>,
    ) -> Result<bool> {
        let at = at.timestamp_millis();
        let changed = sqlx::query(
            "UPDATE admin_users SET password_hash = ?, password_changed_at = ?, updated_at = ?
             WHERE username = ?",
        )
        .bind(password_hash)
        .bind(at)
        .bind(at)
        .bind(username)
        .execute(&self.writer)
        .await
        .map_err(db)?
        .rows_affected();
        Ok(changed > 0)
    }

    async fn record_admin_login(&self, username: &str, at: DateTime<Utc>) -> Result<()> {
        sqlx::query("UPDATE admin_users SET last_login_at = ? WHERE username = ?")
            .bind(at.timestamp_millis())
            .bind(username)
            .execute(&self.writer)
            .await
            .map_err(db)?;
        Ok(())
    }

    async fn delete_admin_user(
        &self,
        username: &str,
        protected_role: &str,
    ) -> Result<AdminUserDeleted> {
        let mut tx = self.begin().await?;
        let Some(user) = fetch_user(&mut tx, username).await? else {
            return Ok(AdminUserDeleted::NotFound);
        };
        if !user.disabled && user.roles.iter().any(|r| r == protected_role) {
            let others: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM rbac_bindings b
                 JOIN admin_users u ON u.username = b.principal_id
                 WHERE b.principal_kind = 'admin-user' AND b.role = ?
                   AND u.disabled = 0 AND u.username <> ?",
            )
            .bind(protected_role)
            .bind(username)
            .fetch_one(&mut *tx)
            .await
            .map_err(db)?;
            if others == 0 {
                return Ok(AdminUserDeleted::LastAdmin);
            }
        }
        sqlx::query("DELETE FROM admin_users WHERE username = ?")
            .bind(username)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        // The account's bindings go with it (a later account with the same
        // name must not inherit them).
        sqlx::query(
            "DELETE FROM rbac_bindings WHERE principal_kind = 'admin-user' AND principal_id = ?",
        )
        .bind(username)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
        tx.commit().await.map_err(db)?;
        Ok(AdminUserDeleted::Deleted(user))
    }
}
