//! The knowledge graph: entries (`entries`) as nodes and links (`entry_links`)
//! as edges, queried directly from `memory.turso`.

use std::collections::BTreeSet;

use mnemosyne_core::EntryId;
use mnemosyne_store::{GraphQueryOptions, MemoryGraph};
use serde::{Deserialize, Serialize};

use crate::error::ServerError;
use crate::service::MnemosyneService;

/// The most nodes one graph holds; beyond it the answer says `truncated`.
pub const MAX_GRAPH_NODES: usize = 5000;

/// Which entries a graph shows besides active/contested/stale ones (`GET /v1/graph`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GraphOptions {
    #[serde(default)]
    pub include_archived: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphNode {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_id: Option<EntryId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
    pub title: Option<String>,
    pub entry_type: Option<String>,
    pub is_entity: bool,
    pub status: Option<String>,
    pub missing: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct GraphEdge {
    pub source: String,
    pub target: String,
    pub link_kind: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphView {
    pub nodes: Vec<GraphNode>,
    pub edges: Vec<GraphEdge>,
    pub truncated: bool,
}

pub fn build_graph(graph: MemoryGraph) -> GraphView {
    let total_nodes = graph.nodes.len();
    let truncated = total_nodes > MAX_GRAPH_NODES;

    let mut nodes: Vec<GraphNode> = graph
        .nodes
        .into_iter()
        .take(MAX_GRAPH_NODES)
        .map(|node| GraphNode {
            id: node.id,
            entry_id: node.entry_id,
            slug: node.slug,
            title: node.title,
            entry_type: node.entry_type,
            is_entity: node.is_entity,
            status: node.status,
            missing: node.missing,
        })
        .collect();

    let kept: BTreeSet<&str> = nodes.iter().map(|node| node.id.as_str()).collect();
    let edges: Vec<GraphEdge> = graph
        .edges
        .into_iter()
        .filter(|edge| {
            !truncated
                || (kept.contains(edge.source.as_str()) && kept.contains(edge.target.as_str()))
        })
        .map(|edge| GraphEdge {
            source: edge.source,
            target: edge.target,
            link_kind: edge.link_kind,
        })
        .collect();

    if truncated {
        nodes.truncate(MAX_GRAPH_NODES);
    }

    GraphView {
        nodes,
        edges,
        truncated,
    }
}

impl MnemosyneService {
    /// Entries in `memory.turso` and their links.
    pub async fn knowledge_graph(
        &self,
        raw_token: Option<&str>,
        options: GraphOptions,
    ) -> Result<GraphView, ServerError> {
        self.authenticate(raw_token)?;
        let graph = self
            .memory
            .graph(GraphQueryOptions {
                include_archived: options.include_archived,
            })
            .await?;
        Ok(build_graph(graph))
    }
}
