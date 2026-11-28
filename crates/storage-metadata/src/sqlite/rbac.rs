//! SQLite implementation of the RBAC tables (migration 0013).

use std::collections::HashMap;

use async_trait::async_trait;
use sqlx::sqlite::SqliteRow;
use sqlx::{AssertSqlSafe, Row};
use storage_core::errors::{Result, StorageError};
use storage_core::ports::{MAX_PERMISSIONS_PER_LOOKUP, MAX_PRINCIPALS_PER_LOOKUP, RbacStore};
use storage_core::rbac::{
    BindingCreated, BindingFilter, Permission, PrincipalKind, PrincipalRef, RoleBinding,
    RoleChange, RoleRecord,
};

use super::rows::ts;
use super::{SqliteMetadataStore, Tx, db, now_ms};

const BINDING_COLUMNS: &str = "id, role, principal_kind, principal_id, created_at, created_by";

fn binding_from_row(row: &SqliteRow) -> Result<RoleBinding> {
    let kind: String = row.try_get("principal_kind").map_err(db)?;
    Ok(RoleBinding {
        id: row.try_get("id").map_err(db)?,
        role: row.try_get("role").map_err(db)?,
        principal: PrincipalRef {
            kind: PrincipalKind::parse(&kind)
                .ok_or_else(|| StorageError::Metadata("corrupt principal kind".into()))?,
            id: row.try_get("principal_id").map_err(db)?,
        },
        created_at: ts(row.try_get("created_at").map_err(db)?),
        created_by: row.try_get("created_by").map_err(db)?,
    })
}

fn permission_from_row(row: &SqliteRow) -> Result<Permission> {
    Ok(Permission {
        action: row.try_get("action").map_err(db)?,
        bucket: row.try_get("bucket").map_err(db)?,
        prefix: row.try_get("prefix").map_err(db)?,
    })
}

fn placeholders(n: usize) -> String {
    vec!["?"; n.max(1)].join(", ")
}

/// Roles (in the given order) with their permissions, read in one snapshot.
async fn load_roles(
    conn: &mut sqlx::SqliteConnection,
    rows: Vec<SqliteRow>,
) -> Result<Vec<RoleRecord>> {
    let mut roles = Vec::with_capacity(rows.len());
    for row in &rows {
        roles.push(RoleRecord {
            name: row.try_get("name").map_err(db)?,
            description: row.try_get("description").map_err(db)?,
            builtin: row.try_get::<i64, _>("builtin").map_err(db)? != 0,
            permissions: Vec::new(),
            created_at: ts(row.try_get("created_at").map_err(db)?),
            updated_at: ts(row.try_get("updated_at").map_err(db)?),
        });
    }
    if roles.is_empty() {
        return Ok(roles);
    }
    let sql = format!(
        "SELECT role, action, bucket, prefix FROM rbac_permissions
         WHERE role IN ({}) ORDER BY role, position",
        placeholders(roles.len())
    );
    let mut query = sqlx::query(AssertSqlSafe(sql));
    for role in &roles {
        query = query.bind(role.name.as_str());
    }
    let mut by_role: HashMap<String, Vec<Permission>> = HashMap::new();
    for row in query.fetch_all(&mut *conn).await.map_err(db)? {
        by_role
            .entry(row.try_get("role").map_err(db)?)
            .or_default()
            .push(permission_from_row(&row)?);
    }
    for role in &mut roles {
        role.permissions = by_role.remove(&role.name).unwrap_or_default();
    }
    Ok(roles)
}

async fn insert_permissions(tx: &mut Tx, role: &str, permissions: &[Permission]) -> Result<()> {
    for (position, p) in permissions.iter().enumerate() {
        sqlx::query(
            "INSERT INTO rbac_permissions (role, position, action, bucket, prefix)
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(role)
        .bind(position as i64)
        .bind(&p.action)
        .bind(&p.bucket)
        .bind(&p.prefix)
        .execute(&mut **tx)
        .await
        .map_err(db)?;
    }
    Ok(())
}

/// `Some(builtin)` when the role exists.
async fn role_builtin(tx: &mut Tx, name: &str) -> Result<Option<bool>> {
    let builtin: Option<i64> = sqlx::query_scalar("SELECT builtin FROM rbac_roles WHERE name = ?")
        .bind(name)
        .fetch_optional(&mut **tx)
        .await
        .map_err(db)?;
    Ok(builtin.map(|b| b != 0))
}

#[async_trait]
impl RbacStore for SqliteMetadataStore {
    async fn list_roles(&self, after: Option<&str>, limit: u32) -> Result<Vec<RoleRecord>> {
        let mut tx = self.reader.begin().await.map_err(db)?;
        let rows = sqlx::query(
            "SELECT name, description, builtin, created_at, updated_at FROM rbac_roles
             WHERE ? IS NULL OR name > ? ORDER BY name LIMIT ?",
        )
        .bind(after)
        .bind(after)
        .bind(i64::from(limit.clamp(1, 1000)))
        .fetch_all(&mut *tx)
        .await
        .map_err(db)?;
        let roles = load_roles(&mut tx, rows).await?;
        tx.commit().await.map_err(db)?;
        Ok(roles)
    }

    async fn get_role(&self, name: &str) -> Result<Option<RoleRecord>> {
        let mut tx = self.reader.begin().await.map_err(db)?;
        let rows = sqlx::query(
            "SELECT name, description, builtin, created_at, updated_at FROM rbac_roles
             WHERE name = ?",
        )
        .bind(name)
        .fetch_all(&mut *tx)
        .await
        .map_err(db)?;
        let role = load_roles(&mut tx, rows).await?.pop();
        tx.commit().await.map_err(db)?;
        Ok(role)
    }

    async fn create_role(
        &self,
        name: &str,
        description: Option<&str>,
        permissions: &[Permission],
    ) -> Result<bool> {
        let mut tx = self.begin().await?;
        let now = now_ms();
        let inserted = sqlx::query(
            "INSERT INTO rbac_roles (name, description, builtin, created_at, updated_at)
             VALUES (?, ?, 0, ?, ?) ON CONFLICT (name) DO NOTHING",
        )
        .bind(name)
        .bind(description)
        .bind(now)
        .bind(now)
        .execute(&mut *tx)
        .await
        .map_err(db)?
        .rows_affected();
        if inserted == 0 {
            return Ok(false);
        }
        insert_permissions(&mut tx, name, permissions).await?;
        tx.commit().await.map_err(db)?;
        Ok(true)
    }

    async fn update_role(
        &self,
        name: &str,
        description: Option<&str>,
        permissions: &[Permission],
    ) -> Result<RoleChange> {
        let mut tx = self.begin().await?;
        match role_builtin(&mut tx, name).await? {
            None => return Ok(RoleChange::NotFound),
            Some(true) => return Ok(RoleChange::Builtin),
            Some(false) => {}
        }
        sqlx::query("UPDATE rbac_roles SET description = ?, updated_at = ? WHERE name = ?")
            .bind(description)
            .bind(now_ms())
            .bind(name)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        sqlx::query("DELETE FROM rbac_permissions WHERE role = ?")
            .bind(name)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        insert_permissions(&mut tx, name, permissions).await?;
        tx.commit().await.map_err(db)?;
        Ok(RoleChange::Done)
    }

    async fn delete_role(&self, name: &str) -> Result<RoleChange> {
        let mut tx = self.begin().await?;
        match role_builtin(&mut tx, name).await? {
            None => return Ok(RoleChange::NotFound),
            Some(true) => return Ok(RoleChange::Builtin),
            Some(false) => {}
        }
        let bound: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM rbac_bindings WHERE role = ?")
            .bind(name)
            .fetch_one(&mut *tx)
            .await
            .map_err(db)?;
        if bound > 0 {
            return Ok(RoleChange::InUse(bound as u64));
        }
        sqlx::query("DELETE FROM rbac_roles WHERE name = ?")
            .bind(name)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        tx.commit().await.map_err(db)?;
        Ok(RoleChange::Done)
    }

    async fn create_binding(
        &self,
        role: &str,
        principal: &PrincipalRef,
        created_by: Option<&str>,
    ) -> Result<BindingCreated> {
        let mut tx = self.begin().await?;
        if role_builtin(&mut tx, role).await?.is_none() {
            return Ok(BindingCreated::NoSuchRole);
        }
        let created_at = now_ms();
        let id: Option<i64> = sqlx::query_scalar(
            "INSERT INTO rbac_bindings (role, principal_kind, principal_id, created_at, created_by)
             VALUES (?, ?, ?, ?, ?)
             ON CONFLICT (principal_kind, principal_id, role) DO NOTHING
             RETURNING id",
        )
        .bind(role)
        .bind(principal.kind.as_str())
        .bind(&principal.id)
        .bind(created_at)
        .bind(created_by)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db)?;
        let Some(id) = id else {
            return Ok(BindingCreated::Exists);
        };
        tx.commit().await.map_err(db)?;
        Ok(BindingCreated::Created(RoleBinding {
            id,
            role: role.to_owned(),
            principal: principal.clone(),
            created_at: ts(created_at),
            created_by: created_by.map(str::to_owned),
        }))
    }

    async fn delete_binding(&self, id: i64) -> Result<Option<RoleBinding>> {
        let mut tx = self.begin().await?;
        let row = sqlx::query(AssertSqlSafe(format!(
            "DELETE FROM rbac_bindings WHERE id = ? RETURNING {BINDING_COLUMNS}"
        )))
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db)?;
        let binding = row.map(|row| binding_from_row(&row)).transpose()?;
        tx.commit().await.map_err(db)?;
        Ok(binding)
    }

    async fn list_bindings(&self, filter: &BindingFilter) -> Result<Vec<RoleBinding>> {
        let kind = filter.principal_kind.map(PrincipalKind::as_str);
        sqlx::query(AssertSqlSafe(format!(
            "SELECT {BINDING_COLUMNS} FROM rbac_bindings
             WHERE id > ?
               AND (? IS NULL OR role = ?)
               AND (? IS NULL OR principal_kind = ?)
               AND (? IS NULL OR principal_id = ?)
             ORDER BY id LIMIT ?"
        )))
        .bind(filter.after_id)
        .bind(&filter.role)
        .bind(&filter.role)
        .bind(kind)
        .bind(kind)
        .bind(&filter.principal_id)
        .bind(&filter.principal_id)
        .bind(i64::from(filter.limit.clamp(1, 1000)))
        .fetch_all(&self.reader)
        .await
        .map_err(db)?
        .iter()
        .map(binding_from_row)
        .collect()
    }

    async fn permissions_for(
        &self,
        principals: &[PrincipalRef],
    ) -> Result<Vec<(String, Permission)>> {
        if principals.is_empty() {
            return Ok(Vec::new());
        }
        if principals.len() > MAX_PRINCIPALS_PER_LOOKUP {
            return Err(StorageError::invalid_argument(format!(
                "at most {MAX_PRINCIPALS_PER_LOOKUP} principals per lookup"
            )));
        }
        let sql = format!(
            "SELECT DISTINCT b.role, p.position, p.action, p.bucket, p.prefix
             FROM rbac_bindings b JOIN rbac_permissions p ON p.role = b.role
             WHERE (b.principal_kind, b.principal_id) IN (VALUES {})
             ORDER BY b.role, p.position LIMIT ?",
            vec!["(?, ?)"; principals.len()].join(", ")
        );
        let mut query = sqlx::query(AssertSqlSafe(sql));
        for principal in principals {
            query = query.bind(principal.kind.as_str()).bind(&principal.id);
        }
        query
            .bind(i64::from(MAX_PERMISSIONS_PER_LOOKUP))
            .fetch_all(&self.reader)
            .await
            .map_err(db)?
            .iter()
            .map(|row| Ok((row.try_get("role").map_err(db)?, permission_from_row(row)?)))
            .collect()
    }

    async fn role_permissions(&self, roles: &[String]) -> Result<Vec<(String, Permission)>> {
        if roles.is_empty() {
            return Ok(Vec::new());
        }
        if roles.len() > MAX_PRINCIPALS_PER_LOOKUP {
            return Err(StorageError::invalid_argument(format!(
                "at most {MAX_PRINCIPALS_PER_LOOKUP} roles per lookup"
            )));
        }
        let sql = format!(
            "SELECT role, action, bucket, prefix FROM rbac_permissions
             WHERE role IN ({}) ORDER BY role, position LIMIT ?",
            placeholders(roles.len())
        );
        let mut query = sqlx::query(AssertSqlSafe(sql));
        for role in roles {
            query = query.bind(role.as_str());
        }
        query
            .bind(i64::from(MAX_PERMISSIONS_PER_LOOKUP))
            .fetch_all(&self.reader)
            .await
            .map_err(db)?
            .iter()
            .map(|row| Ok((row.try_get("role").map_err(db)?, permission_from_row(row)?)))
            .collect()
    }
}
