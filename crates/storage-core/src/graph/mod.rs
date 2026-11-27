//! Object graph: typed relations between objects, bounded traversal, cycle
//! checks and safe-deletion planning.
//!
//! An edge `source --relation--> target` links two keys of one tenant. The
//! relation type decides what deleting the *target* means for the source:
//!
//! | Relation | Meaning (source … target) | Acyclic | Deleting the target |
//! |---|---|---|---|
//! | `derived_from` | was computed from | yes | deletes the source too (cascade) |
//! | `thumbnail_of` | is a thumbnail of | yes | cascade |
//! | `variant_of` | is a rendition of | yes | cascade |
//! | `part_of` | is a part of | yes | cascade |
//! | `attachment_of` | is attached to | yes | cascade |
//! | `references` | points at | no | blocked (would dangle) unless forced |
//! | `related_to` | is related to | no | edge is just removed |
//!
//! Every traversal is bounded in depth and node count, and every list is
//! paginated; a plan that hits a bound is marked truncated and is never
//! executed.

use std::collections::{HashMap, HashSet, VecDeque};

use chrono::Utc;
use serde::Serialize;

use crate::StorageCore;
use crate::errors::{Result, StorageError};
use crate::ports::{EdgeDirection, NodeRef, RelationRecord};
use crate::types::{Bucket, BucketId, RequestContext};

/// Outgoing edges per object.
pub const MAX_EDGES_PER_OBJECT: u64 = 1000;
pub const MAX_DEPTH: u32 = 8;
pub const MAX_NODES: usize = 1000;
/// Nodes visited when checking a new edge for cycles.
const CYCLE_CHECK_NODES: usize = 10_000;
const PAGE: u32 = 500;
const MAX_METADATA_BYTES: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RelationType {
    DerivedFrom,
    ThumbnailOf,
    VariantOf,
    PartOf,
    AttachmentOf,
    References,
    RelatedTo,
}

impl RelationType {
    pub const ALL: [RelationType; 7] = [
        Self::DerivedFrom,
        Self::ThumbnailOf,
        Self::VariantOf,
        Self::PartOf,
        Self::AttachmentOf,
        Self::References,
        Self::RelatedTo,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::DerivedFrom => "derived_from",
            Self::ThumbnailOf => "thumbnail_of",
            Self::VariantOf => "variant_of",
            Self::PartOf => "part_of",
            Self::AttachmentOf => "attachment_of",
            Self::References => "references",
            Self::RelatedTo => "related_to",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|r| r.as_str() == raw)
    }

    /// Dependency relations: the source cannot outlive the target, and they
    /// may not form cycles.
    pub fn cascades(self) -> bool {
        matches!(
            self,
            Self::DerivedFrom
                | Self::ThumbnailOf
                | Self::VariantOf
                | Self::PartOf
                | Self::AttachmentOf
        )
    }
}

/// An object as the API names it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
pub struct ObjectRef {
    pub bucket: String,
    pub key: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Relation {
    pub source: ObjectRef,
    pub relation: RelationType,
    pub target: ObjectRef,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<serde_json::Value>,
    pub created_at: chrono::DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_by: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Outgoing,
    Incoming,
    Both,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphNode {
    pub bucket: String,
    pub key: String,
    pub depth: u32,
    /// The object currently exists (latest version is not a delete marker).
    pub exists: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Traversal {
    pub nodes: Vec<GraphNode>,
    pub edges: Vec<Relation>,
    /// A bound (depth, nodes) stopped the traversal early.
    pub truncated: bool,
}

/// What deleting an object would do.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeletePlan {
    pub root: ObjectRef,
    /// Objects to delete, dependents before what they depend on (the root
    /// last).
    pub delete: Vec<ObjectRef>,
    /// Edges removed with them.
    pub edges_removed: usize,
    /// `references` edges from objects that stay: deleting would leave them
    /// dangling.
    pub blocked_by: Vec<Relation>,
    pub truncated: bool,
}

impl DeletePlan {
    pub fn executable(&self, force: bool) -> bool {
        !self.truncated && (force || self.blocked_by.is_empty())
    }
}

/// Resolves bucket ids to names (and checks tenant membership) once per
/// request.
struct Buckets<'a> {
    core: &'a StorageCore,
    ctx: &'a RequestContext,
    by_id: HashMap<BucketId, Bucket>,
}

impl<'a> Buckets<'a> {
    fn new(core: &'a StorageCore, ctx: &'a RequestContext) -> Self {
        Self {
            core,
            ctx,
            by_id: HashMap::new(),
        }
    }

    async fn by_name(&mut self, name: &str) -> Result<Bucket> {
        let bucket = self.core.bucket_for(self.ctx, name).await?;
        self.by_id.insert(bucket.id.clone(), bucket.clone());
        Ok(bucket)
    }

    async fn name_of(&mut self, id: &BucketId) -> Result<String> {
        if let Some(bucket) = self.by_id.get(id) {
            return Ok(bucket.name.clone());
        }
        let bucket = self
            .core
            .meta
            .list_buckets(Some(&self.ctx.tenant_id))
            .await?
            .into_iter()
            .find(|b| &b.id == id)
            .ok_or_else(|| StorageError::internal("relation points at an unknown bucket"))?;
        let name = bucket.name.clone();
        self.by_id.insert(bucket.id.clone(), bucket);
        Ok(name)
    }

    async fn object_ref(&mut self, node: &NodeRef) -> Result<ObjectRef> {
        Ok(ObjectRef {
            bucket: self.name_of(&node.bucket_id).await?,
            key: node.key.clone(),
        })
    }

    async fn relation(&mut self, record: &RelationRecord) -> Result<Relation> {
        Ok(Relation {
            source: self.object_ref(&record.source).await?,
            relation: RelationType::parse(&record.relation)
                .ok_or_else(|| StorageError::internal("unknown relation type stored"))?,
            target: self.object_ref(&record.target).await?,
            metadata: record.metadata.clone(),
            created_at: record.created_at,
            created_by: record.created_by.clone(),
        })
    }
}

impl StorageCore {
    async fn node_exists(&self, node: &NodeRef) -> Result<bool> {
        Ok(self
            .meta
            .get_version(&node.bucket_id, &node.key, None)
            .await?
            .is_some_and(|v| !v.is_delete_marker))
    }

    async fn all_edges(
        &self,
        node: &NodeRef,
        direction: EdgeDirection,
        relation: Option<&str>,
        budget: usize,
    ) -> Result<(Vec<RelationRecord>, bool)> {
        let mut edges = Vec::new();
        let mut after = 0;
        loop {
            let page = self
                .meta
                .list_relations(node, direction, relation, after, PAGE)
                .await?;
            let full = page.len() == PAGE as usize;
            after = page.last().map_or(after, |r| r.id);
            edges.extend(page);
            if edges.len() > budget {
                edges.truncate(budget);
                return Ok((edges, true));
            }
            if !full {
                return Ok((edges, false));
            }
        }
    }

    /// Create `source --relation--> target`. Both objects must exist in the
    /// caller's tenant. Idempotent: an identical edge is returned as is.
    pub async fn add_relation(
        &self,
        ctx: &RequestContext,
        source: &ObjectRef,
        relation: RelationType,
        target: &ObjectRef,
        metadata: Option<serde_json::Value>,
    ) -> Result<Relation> {
        if let Some(m) = &metadata
            && (!m.is_object() || m.to_string().len() > MAX_METADATA_BYTES)
        {
            return Err(StorageError::invalid_argument(format!(
                "relation metadata must be a JSON object of at most {MAX_METADATA_BYTES} bytes"
            )));
        }
        if source == target {
            return Err(StorageError::invalid_argument(
                "an object cannot be related to itself",
            ));
        }
        let mut buckets = Buckets::new(self, ctx);
        let source_node = NodeRef {
            bucket_id: buckets.by_name(&source.bucket).await?.id,
            key: source.key.clone(),
        };
        let target_node = NodeRef {
            bucket_id: buckets.by_name(&target.bucket).await?.id,
            key: target.key.clone(),
        };
        for (node, name) in [(&source_node, source), (&target_node, target)] {
            if !self.node_exists(node).await? {
                return Err(StorageError::NoSuchKey {
                    bucket: name.bucket.clone(),
                    key: name.key.clone(),
                    delete_marker_version: None,
                });
            }
        }
        if self
            .meta
            .count_relations(&source_node, EdgeDirection::Outgoing)
            .await?
            >= MAX_EDGES_PER_OBJECT
        {
            return Err(StorageError::invalid_argument(format!(
                "an object may have at most {MAX_EDGES_PER_OBJECT} outgoing relations"
            )));
        }
        if relation.cascades() && self.reaches(&target_node, &source_node).await? {
            return Err(StorageError::InvalidRequest(format!(
                "{} would create a dependency cycle",
                relation.as_str()
            )));
        }
        let record = RelationRecord {
            id: 0,
            tenant_id: ctx.tenant_id.clone(),
            source: source_node.clone(),
            relation: relation.as_str().to_owned(),
            target: target_node.clone(),
            metadata,
            created_at: Utc::now(),
            created_by: ctx.access_key_id.clone(),
        };
        if self.meta.insert_relation(&record).await?.is_none() {
            // Already there: return the stored edge.
            let existing = self
                .meta
                .list_relations(
                    &source_node,
                    EdgeDirection::Outgoing,
                    Some(relation.as_str()),
                    0,
                    PAGE,
                )
                .await?
                .into_iter()
                .find(|r| r.target == target_node)
                .unwrap_or(record);
            return buckets.relation(&existing).await;
        }
        buckets.relation(&record).await
    }

    /// Whether `from` reaches `to` over dependency edges (bounded; an
    /// unverifiable graph counts as reaching, so that no cycle slips in).
    async fn reaches(&self, from: &NodeRef, to: &NodeRef) -> Result<bool> {
        let mut seen = HashSet::from([from.clone()]);
        let mut queue = VecDeque::from([from.clone()]);
        while let Some(node) = queue.pop_front() {
            if &node == to {
                return Ok(true);
            }
            let (edges, _) = self
                .all_edges(&node, EdgeDirection::Outgoing, None, CYCLE_CHECK_NODES)
                .await?;
            for edge in edges {
                if RelationType::parse(&edge.relation).is_some_and(RelationType::cascades)
                    && seen.insert(edge.target.clone())
                {
                    if seen.len() > CYCLE_CHECK_NODES {
                        return Ok(true);
                    }
                    queue.push_back(edge.target);
                }
            }
        }
        Ok(false)
    }

    pub async fn remove_relation(
        &self,
        ctx: &RequestContext,
        source: &ObjectRef,
        relation: RelationType,
        target: &ObjectRef,
    ) -> Result<bool> {
        let mut buckets = Buckets::new(self, ctx);
        let source = NodeRef {
            bucket_id: buckets.by_name(&source.bucket).await?.id,
            key: source.key.clone(),
        };
        let target = NodeRef {
            bucket_id: buckets.by_name(&target.bucket).await?.id,
            key: target.key.clone(),
        };
        self.meta
            .delete_relation(&source, relation.as_str(), &target)
            .await
    }

    /// One page of a node's edges.
    pub async fn list_relations(
        &self,
        ctx: &RequestContext,
        node: &ObjectRef,
        direction: EdgeDirection,
        relation: Option<RelationType>,
        after_id: i64,
        limit: u32,
    ) -> Result<(Vec<Relation>, Option<i64>)> {
        let mut buckets = Buckets::new(self, ctx);
        let node = NodeRef {
            bucket_id: buckets.by_name(&node.bucket).await?.id,
            key: node.key.clone(),
        };
        let limit = limit.clamp(1, 1000);
        let records = self
            .meta
            .list_relations(
                &node,
                direction,
                relation.map(RelationType::as_str),
                after_id,
                limit,
            )
            .await?;
        let next = (records.len() == limit as usize)
            .then(|| records.last().map(|r| r.id))
            .flatten();
        let mut out = Vec::with_capacity(records.len());
        for record in &records {
            out.push(buckets.relation(record).await?);
        }
        Ok((out, next))
    }

    /// Breadth-first traversal from `root`, bounded by `max_depth` and
    /// `max_nodes`.
    pub async fn traverse(
        &self,
        ctx: &RequestContext,
        root: &ObjectRef,
        direction: Direction,
        relations: &[RelationType],
        max_depth: u32,
        max_nodes: usize,
    ) -> Result<Traversal> {
        let max_depth = max_depth.min(MAX_DEPTH);
        let max_nodes = max_nodes.clamp(1, MAX_NODES);
        let mut buckets = Buckets::new(self, ctx);
        let root_node = NodeRef {
            bucket_id: buckets.by_name(&root.bucket).await?.id,
            key: root.key.clone(),
        };
        let wanted = |r: &RelationRecord| {
            relations.is_empty()
                || RelationType::parse(&r.relation).is_some_and(|t| relations.contains(&t))
        };
        let mut depth_of: HashMap<NodeRef, u32> = HashMap::from([(root_node.clone(), 0)]);
        let mut order = vec![root_node.clone()];
        let mut queue = VecDeque::from([root_node]);
        let mut edges = Vec::new();
        let mut edge_ids = HashSet::new();
        let mut truncated = false;
        while let Some(node) = queue.pop_front() {
            let depth = depth_of[&node];
            if depth >= max_depth {
                // Unvisited neighbours beyond the depth bound?
                for (dir, enabled) in [
                    (EdgeDirection::Outgoing, direction != Direction::Incoming),
                    (EdgeDirection::Incoming, direction != Direction::Outgoing),
                ] {
                    if !enabled || truncated {
                        continue;
                    }
                    let (page, cut) = self.all_edges(&node, dir, None, max_nodes).await?;
                    truncated |= cut
                        || page.iter().filter(|e| wanted(e)).any(|e| {
                            let next = match dir {
                                EdgeDirection::Outgoing => &e.target,
                                EdgeDirection::Incoming => &e.source,
                            };
                            !depth_of.contains_key(next)
                        });
                }
                continue;
            }
            let mut found = Vec::new();
            for (dir, enabled) in [
                (EdgeDirection::Outgoing, direction != Direction::Incoming),
                (EdgeDirection::Incoming, direction != Direction::Outgoing),
            ] {
                if !enabled {
                    continue;
                }
                let (page, cut) = self.all_edges(&node, dir, None, max_nodes).await?;
                truncated |= cut;
                for edge in page.into_iter().filter(|e| wanted(e)) {
                    let next = match dir {
                        EdgeDirection::Outgoing => edge.target.clone(),
                        EdgeDirection::Incoming => edge.source.clone(),
                    };
                    found.push((edge, next));
                }
            }
            for (edge, next) in found {
                if edge_ids.insert(edge.id) {
                    edges.push(edge);
                }
                if !depth_of.contains_key(&next) {
                    if depth_of.len() >= max_nodes {
                        truncated = true;
                        continue;
                    }
                    depth_of.insert(next.clone(), depth + 1);
                    order.push(next.clone());
                    queue.push_back(next);
                }
            }
        }
        let mut nodes = Vec::with_capacity(order.len());
        for node in &order {
            let name = buckets.object_ref(node).await?;
            nodes.push(GraphNode {
                bucket: name.bucket,
                key: name.key,
                depth: depth_of[node],
                exists: self.node_exists(node).await?,
            });
        }
        let mut out_edges = Vec::with_capacity(edges.len());
        for edge in &edges {
            out_edges.push(buckets.relation(edge).await?);
        }
        Ok(Traversal {
            nodes,
            edges: out_edges,
            truncated,
        })
    }

    /// Plan deleting `root`: everything that depends on it (transitively,
    /// over cascading relations) goes with it; `references` from objects
    /// that stay block the plan.
    pub async fn plan_delete(&self, ctx: &RequestContext, root: &ObjectRef) -> Result<DeletePlan> {
        let mut buckets = Buckets::new(self, ctx);
        let root_node = NodeRef {
            bucket_id: buckets.by_name(&root.bucket).await?.id,
            key: root.key.clone(),
        };
        // Dependents first: collect by BFS over incoming cascading edges,
        // then reverse so that leaves are deleted before their sources.
        let mut members = vec![root_node.clone()];
        let mut seen = HashSet::from([root_node.clone()]);
        let mut queue = VecDeque::from([(root_node, 0u32)]);
        let mut incoming: Vec<RelationRecord> = Vec::new();
        let mut truncated = false;
        while let Some((node, depth)) = queue.pop_front() {
            let (edges, cut) = self
                .all_edges(&node, EdgeDirection::Incoming, None, MAX_NODES)
                .await?;
            truncated |= cut;
            for edge in edges {
                let cascades =
                    RelationType::parse(&edge.relation).is_some_and(RelationType::cascades);
                if cascades && !seen.contains(&edge.source) {
                    if seen.len() >= MAX_NODES || depth + 1 > MAX_DEPTH {
                        truncated = true;
                    } else {
                        seen.insert(edge.source.clone());
                        members.push(edge.source.clone());
                        queue.push_back((edge.source.clone(), depth + 1));
                    }
                }
                incoming.push(edge);
            }
        }
        let mut edges_removed: HashSet<i64> = incoming.iter().map(|e| e.id).collect();
        for member in &members {
            let (edges, cut) = self
                .all_edges(member, EdgeDirection::Outgoing, None, MAX_NODES)
                .await?;
            truncated |= cut;
            edges_removed.extend(edges.iter().map(|e| e.id));
        }
        let mut blocked_by = Vec::new();
        for edge in &incoming {
            if edge.relation == RelationType::References.as_str() && !seen.contains(&edge.source) {
                blocked_by.push(buckets.relation(edge).await?);
            }
        }
        let mut delete = Vec::with_capacity(members.len());
        for member in members.iter().rev() {
            delete.push(buckets.object_ref(member).await?);
        }
        Ok(DeletePlan {
            root: root.clone(),
            delete,
            edges_removed: edges_removed.len(),
            blocked_by,
            truncated,
        })
    }

    /// Delete the latest version of every object in the plan (dependents
    /// first) and drop their edges. The caller re-plans immediately before,
    /// authorizes every object, and checks [`DeletePlan::executable`].
    pub async fn execute_delete_plan(
        &self,
        ctx: &RequestContext,
        plan: &DeletePlan,
    ) -> Result<usize> {
        let mut buckets = Buckets::new(self, ctx);
        let mut deleted = 0;
        for object in &plan.delete {
            let bucket = buckets.by_name(&object.bucket).await?;
            let node = NodeRef {
                bucket_id: bucket.id.clone(),
                key: object.key.clone(),
            };
            if self.node_exists(&node).await? {
                self.delete_object_in(ctx, &bucket, &object.key, None)
                    .await?;
                deleted += 1;
            }
            self.meta.delete_relations_of(&node).await?;
        }
        Ok(deleted)
    }

    /// Drop edges whose source object no longer exists (maintenance).
    pub async fn prune_relations(&self, limit: usize) -> Result<u64> {
        let mut pruned = 0;
        let mut after = 0;
        let mut checked: HashMap<NodeRef, bool> = HashMap::new();
        let mut scanned = 0;
        loop {
            let page = self.meta.scan_relations(after, PAGE).await?;
            let Some(last) = page.last() else { break };
            after = last.id;
            for edge in &page {
                scanned += 1;
                let exists = match checked.get(&edge.source) {
                    Some(&e) => e,
                    None => {
                        let e = self.node_exists(&edge.source).await?;
                        checked.insert(edge.source.clone(), e);
                        e
                    }
                };
                if !exists
                    && self
                        .meta
                        .delete_relation(&edge.source, &edge.relation, &edge.target)
                        .await?
                {
                    pruned += 1;
                }
            }
            if scanned >= limit {
                break;
            }
        }
        Ok(pruned)
    }
}
