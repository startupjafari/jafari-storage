//! PostgreSQL implementation of the RBAC tables (mirrors `sqlite/rbac.rs`).
//! Writes go through the SERIALIZABLE + retry helper.

use std::collections::HashMap;

use async_trait::async_trait;
use sqlx::postgres::PgRow;
use sqlx::{AssertSqlSafe, Row};
use storage_core::errors::{Result, StorageError};
use storage_core::ports::{MAX_PERMISSIONS_PER_LOOKUP, MAX_PRINCIPALS_PER_LOOKUP, RbacStore};
use storage_core::rbac::{
    BindingCreated, BindingFilter, Permission, PrincipalKind, PrincipalRef, RoleBinding,
    RoleChange, RoleRecord,
};

use super::rows::ts;
use super::{PgMetadataStore, PgResult, PgTx, db, now_ms};

const BINDING_COLUMNS: &str = "id, role, principal_kind, principal_id, created_at, created_by";
const ROLE_COLUMNS: &str = "name, description, builtin, created_at, updated_at";

fn binding_from_row(row: &PgRow) -> Result<RoleBinding> {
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

fn permission_from_row(row: &PgRow) -> Result<Permission> {
    Ok(Permission {
        action: row.try_get("action").map_err(db)?,
        bucket: row.try_get("bucket").map_err(db)?,
        prefix: row.try_get("prefix").map_err(db)?,
    })
}

/// `$from, $from+1, …` for `n` parameters.
fn placeholders(from: usize, n: usize) -> String {
    (from..from + n)
        .map(|i| format!("${i}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Roles (in the given order) with their permissions.
async fn load_roles(tx: &mut PgTx, rows: Vec<PgRow>) -> Result<Vec<RoleRecord>> {
    let mut roles = Vec::with_capacity(rows.len());
    for row in &rows {
        roles.push(RoleRecord {
            name: row.try_get("name").map_err(db)?,
            description: row.try_get("description").map_err(db)?,
            builtin: row.try_get("builtin").map_err(db)?,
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
        placeholders(1, roles.len())
    );
    let mut query = sqlx::query(AssertSqlSafe(sql));
    for role in &roles {
        query = query.bind(role.name.as_str());
    }
    let mut by_role: HashMap<String, Vec<Permission>> = HashMap::new();
    for row in query.fetch_all(&mut **tx).await.map_err(db)? {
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

async fn insert_permissions(tx: &mut PgTx, role: &str, permissions: &[Permission]) -> PgResult<()> {
    for (position, p) in permissions.iter().enumerate() {
        sqlx::query(
            "INSERT INTO rbac_permissions (role, position, action, bucket, prefix)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(role)
        .bind(position as i32)
        .bind(&p.action)
        .bind(&p.bucket)
        .bind(&p.prefix)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

/// `Some(builtin)` when the role exists.
async fn role_builtin(tx: &mut PgTx, name: &str) -> PgResult<Option<bool>> {
    Ok(
        sqlx::query_scalar("SELECT builtin FROM rbac_roles WHERE name = $1")
            .bind(name)
            .fetch_optional(&mut **tx)
            .await?,
    )
}

#[async_trait]
impl RbacStore for PgMetadataStore {
    async fn list_roles(&self, after: Option<&str>, limit: u32) -> Result<Vec<RoleRecord>> {
        let mut tx = self.begin_snapshot().await?;
        let rows = sqlx::query(AssertSqlSafe(format!(
            "SELECT {ROLE_COLUMNS} FROM rbac_roles
             WHERE $1::TEXT IS NULL OR name > $1 ORDER BY name LIMIT $2"
        )))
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
        let mut tx = self.begin_snapshot().await?;
        let rows = sqlx::query(AssertSqlSafe(format!(
            "SELECT {ROLE_COLUMNS} FROM rbac_roles WHERE name = $1"
        )))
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
        write_tx!(self, |tx| {
            let now = now_ms();
            let inserted = sqlx::query(
                "INSERT INTO rbac_roles (name, description, builtin, created_at, updated_at)
                 VALUES ($1, $2, FALSE, $3, $3) ON CONFLICT (name) DO NOTHING",
            )
            .bind(name)
            .bind(description)
            .bind(now)
            .execute(&mut *tx)
            .await?
            .rows_affected();
            if inserted == 0 {
                return Ok(false);
            }
            insert_permissions(&mut tx, name, permissions).await?;
            Ok(true)
        })
    }

    async fn update_role(
        &self,
        name: &str,
        description: Option<&str>,
        permissions: &[Permission],
    ) -> Result<RoleChange> {
        write_tx!(self, |tx| {
            match role_builtin(&mut tx, name).await? {
                None => return Ok(RoleChange::NotFound),
                Some(true) => return Ok(RoleChange::Builtin),
                Some(false) => {}
            }
            sqlx::query("UPDATE rbac_roles SET description = $1, updated_at = $2 WHERE name = $3")
                .bind(description)
                .bind(now_ms())
                .bind(name)
                .execute(&mut *tx)
                .await?;
            sqlx::query("DELETE FROM rbac_permissions WHERE role = $1")
                .bind(name)
                .execute(&mut *tx)
                .await?;
            insert_permissions(&mut tx, name, permissions).await?;
            Ok(RoleChange::Done)
        })
    }

    async fn delete_role(&self, name: &str) -> Result<RoleChange> {
        write_tx!(self, |tx| {
            match role_builtin(&mut tx, name).await? {
                None => return Ok(RoleChange::NotFound),
                Some(true) => return Ok(RoleChange::Builtin),
                Some(false) => {}
            }
            let bound: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM rbac_bindings WHERE role = $1")
                    .bind(name)
                    .fetch_one(&mut *tx)
                    .await?;
            if bound > 0 {
                return Ok(RoleChange::InUse(bound as u64));
            }
            sqlx::query("DELETE FROM rbac_roles WHERE name = $1")
                .bind(name)
                .execute(&mut *tx)
                .await?;
            Ok(RoleChange::Done)
        })
    }

    async fn create_binding(
        &self,
        role: &str,
        principal: &PrincipalRef,
        created_by: Option<&str>,
    ) -> Result<BindingCreated> {
        write_tx!(self, |tx| {
            if role_builtin(&mut tx, role).await?.is_none() {
                return Ok(BindingCreated::NoSuchRole);
            }
            let created_at = now_ms();
            let id: Option<i64> = sqlx::query_scalar(
                "INSERT INTO rbac_bindings (role, principal_kind, principal_id, created_at, created_by)
                 VALUES ($1, $2, $3, $4, $5)
                 ON CONFLICT (principal_kind, principal_id, role) DO NOTHING
                 RETURNING id",
            )
            .bind(role)
            .bind(principal.kind.as_str())
            .bind(&principal.id)
            .bind(created_at)
            .bind(created_by)
            .fetch_optional(&mut *tx)
            .await?;
            Ok(match id {
                None => BindingCreated::Exists,
                Some(id) => BindingCreated::Created(RoleBinding {
                    id,
                    role: role.to_owned(),
                    principal: principal.clone(),
                    created_at: ts(created_at),
                    created_by: created_by.map(str::to_owned),
                }),
            })
        })
    }

    async fn delete_binding(&self, id: i64) -> Result<Option<RoleBinding>> {
        let row = write_tx!(self, |tx| {
            Ok(sqlx::query(AssertSqlSafe(format!(
                "DELETE FROM rbac_bindings WHERE id = $1 RETURNING {BINDING_COLUMNS}"
            )))
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?)
        })?;
        row.map(|row| binding_from_row(&row)).transpose()
    }

    async fn list_bindings(&self, filter: &BindingFilter) -> Result<Vec<RoleBinding>> {
        let kind = filter.principal_kind.map(PrincipalKind::as_str);
        sqlx::query(AssertSqlSafe(format!(
            "SELECT {BINDING_COLUMNS} FROM rbac_bindings
             WHERE id > $1
               AND ($2::TEXT IS NULL OR role = $2)
               AND ($3::TEXT IS NULL OR principal_kind = $3)
               AND ($4::TEXT IS NULL OR principal_id = $4)
             ORDER BY id LIMIT $5"
        )))
        .bind(filter.after_id)
        .bind(&filter.role)
        .bind(kind)
        .bind(&filter.principal_id)
        .bind(i64::from(filter.limit.clamp(1, 1000)))
        .fetch_all(&self.pool)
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
        let pairs = (0..principals.len())
            .map(|i| format!("(${}::TEXT, ${}::TEXT)", 2 * i + 1, 2 * i + 2))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "SELECT DISTINCT b.role, p.position, p.action, p.bucket, p.prefix
             FROM rbac_bindings b JOIN rbac_permissions p ON p.role = b.role
             WHERE (b.principal_kind, b.principal_id) IN (VALUES {pairs})
             ORDER BY b.role, p.position LIMIT ${}",
            2 * principals.len() + 1
        );
        let mut query = sqlx::query(AssertSqlSafe(sql));
        for principal in principals {
            query = query.bind(principal.kind.as_str()).bind(&principal.id);
        }
        query
            .bind(i64::from(MAX_PERMISSIONS_PER_LOOKUP))
            .fetch_all(&self.pool)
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
             WHERE role IN ({}) ORDER BY role, position LIMIT ${}",
            placeholders(1, roles.len()),
            roles.len() + 1
        );
        let mut query = sqlx::query(AssertSqlSafe(sql));
        for role in roles {
            query = query.bind(role.as_str());
        }
        query
            .bind(i64::from(MAX_PERMISSIONS_PER_LOOKUP))
            .fetch_all(&self.pool)
            .await
            .map_err(db)?
            .iter()
            .map(|row| Ok((row.try_get("role").map_err(db)?, permission_from_row(row)?)))
            .collect()
    }
}
