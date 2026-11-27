//! This node's view of the cluster: the registered nodes, refreshed by the
//! heartbeat loop.

use std::sync::{Arc, RwLock};
use std::time::Duration;

use chrono::Utc;
use storage_core::ports::{NodeInfo, NodeState};

/// Identity and placement attributes of this node.
#[derive(Debug, Clone)]
pub struct NodeIdentity {
    pub id: String,
    /// Base URL of this node's internal API, as other nodes reach it.
    pub url: String,
    pub zone: String,
    pub jurisdiction: String,
    pub weight: u32,
}

#[derive(Clone)]
pub struct ClusterView {
    nodes: Arc<RwLock<Arc<Vec<NodeInfo>>>>,
    timeout: Duration,
}

impl ClusterView {
    pub fn new(timeout: Duration) -> Self {
        Self {
            nodes: Arc::new(RwLock::new(Arc::new(Vec::new()))),
            timeout,
        }
    }

    pub fn set(&self, nodes: Vec<NodeInfo>) {
        *self.nodes.write().unwrap_or_else(|p| p.into_inner()) = Arc::new(nodes);
    }

    pub fn all(&self) -> Arc<Vec<NodeInfo>> {
        self.nodes.read().unwrap_or_else(|p| p.into_inner()).clone()
    }

    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    pub fn is_live(&self, node: &NodeInfo) -> bool {
        node.state != NodeState::Removed
            && Utc::now()
                .signed_duration_since(node.heartbeat_at)
                .to_std()
                .unwrap_or_default()
                <= self.timeout
    }

    /// Live nodes (any administrative state but removed).
    pub fn live(&self) -> Vec<NodeInfo> {
        self.all()
            .iter()
            .filter(|n| self.is_live(n))
            .cloned()
            .collect()
    }

    pub fn get(&self, id: &str) -> Option<NodeInfo> {
        self.all().iter().find(|n| n.id == id).cloned()
    }

    pub fn live_node(&self, id: &str) -> Option<NodeInfo> {
        self.get(id).filter(|n| self.is_live(n))
    }
}
