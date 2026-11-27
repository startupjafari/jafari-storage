//! Object graph resources: edges, traversal and safe deletion.
//!
//! Authorization (S3 actions):
//!
//! * reading edges, traversing and planning: `s3:GetObject` on the object;
//!   nodes the caller may not read are left out of traversals;
//! * adding or removing an edge: `s3:PutObject` on the source and
//!   `s3:GetObject` on the target;
//! * executing a deletion plan: `s3:DeleteObject` on every object in it.

use std::collections::HashSet;
use std::sync::Arc;

use axum::extract::{Path, Query, Request, State};
use axum::response::Response;
use http::StatusCode;
use serde::Deserialize;
use serde_json::json;
use storage_auth::S3Action;
use storage_core::graph::{Direction, ObjectRef, RelationType};
use storage_core::ports::EdgeDirection;
use storage_s3::S3State;

use crate::{JtpError, JtpResult, caller, json, json_body, new_request_id, respond};

fn relation_type(raw: &str) -> JtpResult<RelationType> {
    RelationType::parse(raw).ok_or_else(|| {
        JtpError::bad_request(format!(
            "unknown relation '{raw}'; one of: {}",
            RelationType::ALL.map(RelationType::as_str).join(", ")
        ))
    })
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListQuery {
    /// `out` (default) or `in`.
    direction: Option<String>,
    relation: Option<String>,
    after: Option<i64>,
    limit: Option<u32>,
}

pub async fn list(
    State(state): State<Arc<S3State>>,
    Path((bucket, key)): Path<(String, String)>,
    Query(query): Query<ListQuery>,
    request: Request,
) -> Response {
    let rid = new_request_id();
    let result = async {
        let (caller, _) = caller(&state, request, &rid).await?;
        let auth = caller
            .authorize(S3Action::GetObject, &bucket, Some(&key))
            .await?;
        let direction = match query.direction.as_deref() {
            None | Some("out") => EdgeDirection::Outgoing,
            Some("in") => EdgeDirection::Incoming,
            Some(other) => {
                return Err(JtpError::bad_request(format!(
                    "direction must be in or out, not '{other}'"
                )));
            }
        };
        let relation = query.relation.as_deref().map(relation_type).transpose()?;
        let (edges, next) = state
            .core
            .list_relations(
                &auth.rc,
                &ObjectRef { bucket, key },
                direction,
                relation,
                query.after.unwrap_or(0),
                query.limit.unwrap_or(100),
            )
            .await?;
        Ok(json(
            StatusCode::OK,
            &json!({ "relations": edges, "next": next }),
        ))
    }
    .await;
    respond(&rid, result)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AddBody {
    relation: String,
    target: ObjectBody,
    metadata: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObjectBody {
    bucket: String,
    key: String,
}

pub async fn add(
    State(state): State<Arc<S3State>>,
    Path((bucket, key)): Path<(String, String)>,
    request: Request,
) -> Response {
    let rid = new_request_id();
    let result = async {
        let (caller, body) = caller(&state, request, &rid).await?;
        let auth = caller
            .authorize(S3Action::PutObject, &bucket, Some(&key))
            .await?;
        let body: AddBody = json_body(body).await?;
        let relation = relation_type(&body.relation)?;
        caller
            .authorize(
                S3Action::GetObject,
                &body.target.bucket,
                Some(&body.target.key),
            )
            .await?;
        let edge = state
            .core
            .add_relation(
                &auth.rc,
                &ObjectRef { bucket, key },
                relation,
                &ObjectRef {
                    bucket: body.target.bucket,
                    key: body.target.key,
                },
                body.metadata,
            )
            .await?;
        Ok(json(StatusCode::OK, &edge))
    }
    .await;
    respond(&rid, result)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoveQuery {
    relation: String,
    target_bucket: String,
    target_key: String,
}

pub async fn remove(
    State(state): State<Arc<S3State>>,
    Path((bucket, key)): Path<(String, String)>,
    Query(query): Query<RemoveQuery>,
    request: Request,
) -> Response {
    let rid = new_request_id();
    let result = async {
        let (caller, _) = caller(&state, request, &rid).await?;
        let auth = caller
            .authorize(S3Action::PutObject, &bucket, Some(&key))
            .await?;
        let relation = relation_type(&query.relation)?;
        let removed = state
            .core
            .remove_relation(
                &auth.rc,
                &ObjectRef { bucket, key },
                relation,
                &ObjectRef {
                    bucket: query.target_bucket,
                    key: query.target_key,
                },
            )
            .await?;
        if !removed {
            return Err(JtpError::not_found("no such relation"));
        }
        Ok(axum::response::IntoResponse::into_response(
            StatusCode::NO_CONTENT,
        ))
    }
    .await;
    respond(&rid, result)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphQuery {
    /// `out`, `in` or `both` (default).
    direction: Option<String>,
    /// Comma-separated relation types (default: all).
    relations: Option<String>,
    depth: Option<u32>,
    max_nodes: Option<usize>,
}

pub async fn graph(
    State(state): State<Arc<S3State>>,
    Path((bucket, key)): Path<(String, String)>,
    Query(query): Query<GraphQuery>,
    request: Request,
) -> Response {
    let rid = new_request_id();
    let result = async {
        let (caller, _) = caller(&state, request, &rid).await?;
        let auth = caller
            .authorize(S3Action::GetObject, &bucket, Some(&key))
            .await?;
        let direction = match query.direction.as_deref() {
            None | Some("both") => Direction::Both,
            Some("out") => Direction::Outgoing,
            Some("in") => Direction::Incoming,
            Some(other) => {
                return Err(JtpError::bad_request(format!(
                    "direction must be in, out or both, not '{other}'"
                )));
            }
        };
        let relations: Vec<RelationType> = query
            .relations
            .as_deref()
            .map(|raw| {
                raw.split(',')
                    .filter(|s| !s.is_empty())
                    .map(relation_type)
                    .collect::<JtpResult<Vec<_>>>()
            })
            .transpose()?
            .unwrap_or_default();
        let mut traversal = state
            .core
            .traverse(
                &auth.rc,
                &ObjectRef { bucket, key },
                direction,
                &relations,
                query.depth.unwrap_or(3),
                query.max_nodes.unwrap_or(200),
            )
            .await?;
        // Never reveal objects the caller may not read.
        let mut hidden = HashSet::new();
        for node in &traversal.nodes {
            if !caller
                .may(S3Action::GetObject, &node.bucket, Some(&node.key))
                .await
            {
                hidden.insert(ObjectRef {
                    bucket: node.bucket.clone(),
                    key: node.key.clone(),
                });
            }
        }
        let redacted = !hidden.is_empty();
        traversal.nodes.retain(|n| {
            !hidden.contains(&ObjectRef {
                bucket: n.bucket.clone(),
                key: n.key.clone(),
            })
        });
        traversal
            .edges
            .retain(|e| !hidden.contains(&e.source) && !hidden.contains(&e.target));
        Ok(json(
            StatusCode::OK,
            &json!({
                "nodes": traversal.nodes,
                "edges": traversal.edges,
                "truncated": traversal.truncated,
                "redacted": redacted,
            }),
        ))
    }
    .await;
    respond(&rid, result)
}

pub async fn plan(
    State(state): State<Arc<S3State>>,
    Path((bucket, key)): Path<(String, String)>,
    request: Request,
) -> Response {
    let rid = new_request_id();
    let result = async {
        let (caller, _) = caller(&state, request, &rid).await?;
        let auth = caller
            .authorize(S3Action::GetObject, &bucket, Some(&key))
            .await?;
        let plan = state
            .core
            .plan_delete(&auth.rc, &ObjectRef { bucket, key })
            .await?;
        Ok(json(StatusCode::OK, &plan))
    }
    .await;
    respond(&rid, result)
}

#[derive(Debug, Deserialize)]
pub struct ExecuteQuery {
    force: Option<bool>,
}

pub async fn execute_plan(
    State(state): State<Arc<S3State>>,
    Path((bucket, key)): Path<(String, String)>,
    Query(query): Query<ExecuteQuery>,
    request: Request,
) -> Response {
    let rid = new_request_id();
    let result = async {
        let (caller, _) = caller(&state, request, &rid).await?;
        let auth = caller
            .authorize(S3Action::DeleteObject, &bucket, Some(&key))
            .await?;
        // Re-plan now: the graph may have changed since a dry run.
        let plan = state
            .core
            .plan_delete(&auth.rc, &ObjectRef { bucket, key })
            .await?;
        let force = query.force.unwrap_or(false);
        if !plan.executable(force) {
            let why = if plan.truncated {
                "the plan exceeds the traversal bounds; delete in smaller steps"
            } else {
                "other objects reference objects in the plan; pass force=true to leave them dangling"
            };
            return Err(JtpError::conflict("DeletePlanBlocked", why));
        }
        for object in &plan.delete {
            caller
                .authorize(S3Action::DeleteObject, &object.bucket, Some(&object.key))
                .await?;
        }
        let deleted = state.core.execute_delete_plan(&auth.rc, &plan).await?;
        Ok(json(
            StatusCode::OK,
            &json!({ "deleted": deleted, "plan": plan }),
        ))
    }
    .await;
    respond(&rid, result)
}
