//! The knowledge graph: entries as nodes and wikilinks as edges, across the
//! spaces a caller may read. Links resolve the way the entry view resolves
//! them: by path (with or without `.md`), else by file name when exactly one
//! entry has it. A link to nothing becomes a `missing` node.

use std::collections::{BTreeMap, BTreeSet};

use mnemosyne_core::{LifecycleStatus, SpaceId};
use mnemosyne_index::SpaceGraph;
use mnemosyne_policy::Operation;
use serde::{Deserialize, Serialize};

use crate::error::ServerError;
use crate::service::MnemosyneService;

/// The most nodes one graph holds; beyond it the answer says `truncated`.
pub const MAX_GRAPH_NODES: usize = 5000;

/// Which entries a graph shows besides live ones.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GraphOptions {
    #[serde(default)]
    pub include_inbox: bool,
    #[serde(default)]
    pub include_archived: bool,
}

/// `GET /v1/graph` parameters.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GraphQueryParams {
    /// Comma-separated space ids; default: every space the caller can read.
    #[serde(default)]
    pub spaces: Option<String>,
    #[serde(default)]
    pub include_inbox: bool,
    #[serde(default)]
    pub include_archived: bool,
}

impl GraphQueryParams {
    pub fn spaces(&self) -> Result<Vec<SpaceId>, ServerError> {
        let mut spaces = Vec::new();
        for raw in self.spaces.iter().flat_map(|csv| csv.split(',')) {
            let raw = raw.trim();
            if raw.is_empty() {
                continue;
            }
            let space_id = SpaceId::new(raw)?;
            if !spaces.contains(&space_id) {
                spaces.push(space_id);
            }
        }
        Ok(spaces)
    }

    pub fn options(&self) -> GraphOptions {
        GraphOptions {
            include_inbox: self.include_inbox,
            include_archived: self.include_archived,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphNode {
    /// `space:path`, unique across spaces.
    pub id: String,
    pub space_id: SpaceId,
    /// The entry path; for a missing node, the link target as written.
    pub path: String,
    pub title: Option<String>,
    pub entry_type: Option<String>,
    pub status: Option<String>,
    /// No entry has this name yet: only links point at it.
    pub missing: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct GraphEdge {
    pub source: String,
    pub target: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphView {
    pub spaces: Vec<SpaceId>,
    pub nodes: Vec<GraphNode>,
    pub edges: Vec<GraphEdge>,
    /// More than [`MAX_GRAPH_NODES`] nodes: the rest are left out.
    pub truncated: bool,
}

fn node_id(space_id: &SpaceId, path: &str) -> String {
    format!("{space_id}:{path}")
}

fn shows(status: &str, options: GraphOptions) -> bool {
    if status == LifecycleStatus::Inbox.as_str() {
        options.include_inbox
    } else if status == LifecycleStatus::Archived.as_str() {
        options.include_archived
    } else {
        true
    }
}

/// Nodes and edges of one space.
pub fn space_graph(
    space_id: &SpaceId,
    graph: SpaceGraph,
    options: GraphOptions,
) -> (Vec<GraphNode>, Vec<GraphEdge>) {
    let without_extension = |path: &str| path.strip_suffix(".md").unwrap_or(path).to_owned();
    // Every entry, shown or not, so a link to a hidden entry is not "missing".
    let mut by_path: BTreeMap<String, (String, bool)> = BTreeMap::new();
    let mut by_name: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut nodes = Vec::new();
    for entry in &graph.entries {
        let path = entry.path.as_str().to_owned();
        let shown = shows(&entry.status, options);
        let stem = without_extension(&path);
        let name = stem.rsplit('/').next().unwrap_or(&stem).to_owned();
        by_name.entry(name).or_default().push(path.clone());
        by_path.insert(stem, (path.clone(), shown));
        if shown {
            nodes.push(GraphNode {
                id: node_id(space_id, &path),
                space_id: space_id.clone(),
                path,
                title: entry.title.clone(),
                entry_type: Some(entry.entry_type.clone()),
                status: Some(entry.status.clone()),
                missing: false,
            });
        }
    }
    let shown_paths: BTreeSet<&str> = nodes.iter().map(|node| node.path.as_str()).collect();

    let mut edges = BTreeSet::new();
    let mut missing = BTreeSet::new();
    for link in &graph.links {
        let source = link.source.as_str();
        if !shown_paths.contains(source) {
            continue;
        }
        let target = without_extension(&link.target);
        let resolved = by_path.get(&target).cloned().or_else(|| {
            match by_name.get(&target).map(Vec::as_slice) {
                Some([only]) if !target.contains('/') => {
                    by_path.get(&without_extension(only)).cloned()
                }
                _ => None,
            }
        });
        let target_id = match resolved {
            Some((_, false)) => continue,
            Some((path, true)) if path == source => continue,
            Some((path, true)) => node_id(space_id, &path),
            None => {
                missing.insert(target.clone());
                node_id(space_id, &target)
            }
        };
        edges.insert(GraphEdge {
            source: node_id(space_id, source),
            target: target_id,
        });
    }
    nodes.extend(missing.into_iter().map(|target| GraphNode {
        id: node_id(space_id, &target),
        space_id: space_id.clone(),
        path: target,
        title: None,
        entry_type: None,
        status: None,
        missing: true,
    }));
    (nodes, edges.into_iter().collect())
}

impl MnemosyneService {
    /// Entries and their wikilinks across the spaces the caller may read.
    pub async fn knowledge_graph(
        &self,
        raw_token: Option<&str>,
        requested_spaces: &[SpaceId],
        options: GraphOptions,
    ) -> Result<GraphView, ServerError> {
        let authenticated = self
            .policy
            .authenticate(
                raw_token,
                Operation::Read,
                requested_spaces.first(),
                Some("graph"),
            )
            .await?;
        let explicit = (!requested_spaces.is_empty()).then_some(requested_spaces);
        let spaces = self
            .policy
            .authorize_spaces(
                &authenticated,
                explicit,
                &self.runtime().space_ids,
                Operation::Read,
                Some("graph"),
            )
            .await?;

        let mut nodes = Vec::new();
        let mut edges = Vec::new();
        for space_id in &spaces {
            let graph = self.index.graph(space_id).await?;
            let (space_nodes, space_edges) = space_graph(space_id, graph, options);
            nodes.extend(space_nodes);
            edges.extend(space_edges);
        }
        let truncated = nodes.len() > MAX_GRAPH_NODES;
        if truncated {
            nodes.truncate(MAX_GRAPH_NODES);
            let kept: BTreeSet<&str> = nodes.iter().map(|node| node.id.as_str()).collect();
            edges.retain(|edge| {
                kept.contains(edge.source.as_str()) && kept.contains(edge.target.as_str())
            });
        }
        Ok(GraphView {
            spaces,
            nodes,
            edges,
            truncated,
        })
    }
}

#[cfg(test)]
mod tests {
    use mnemosyne_index::{GraphEntry, GraphLink};
    use mnemosyne_store::EntryPath;

    use super::*;

    fn entry(path: &str, status: &str) -> GraphEntry {
        GraphEntry {
            path: EntryPath::new(path).unwrap(),
            entry_type: "decision".to_owned(),
            title: Some(path.to_owned()),
            status: status.to_owned(),
        }
    }

    fn link(source: &str, target: &str) -> GraphLink {
        GraphLink {
            source: EntryPath::new(source).unwrap(),
            target: target.to_owned(),
        }
    }

    #[test]
    fn links_resolve_by_path_or_unique_name_and_the_rest_are_missing() {
        let space = SpaceId::new("home").unwrap();
        let graph = SpaceGraph {
            entries: vec![
                entry("decisions/use-turso.md", "active"),
                entry("people/sam.md", "active"),
                entry("notes/sam.md", "active"),
                entry("projects/memory.md", "active"),
                entry("inbox/draft.md", "inbox"),
                entry("archive/old.md", "archived"),
            ],
            links: vec![
                link("decisions/use-turso.md", "projects/memory"),
                link("decisions/use-turso.md", "memory"),
                link("decisions/use-turso.md", "sam"),
                link("decisions/use-turso.md", "people/sam"),
                link("decisions/use-turso.md", "nowhere"),
                link("decisions/use-turso.md", "archive/old"),
                link("decisions/use-turso.md", "decisions/use-turso"),
                link("inbox/draft.md", "people/sam"),
            ],
        };
        let (nodes, edges) = space_graph(&space, graph, GraphOptions::default());
        let ids: Vec<&str> = nodes.iter().map(|node| node.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "home:decisions/use-turso.md",
                "home:people/sam.md",
                "home:notes/sam.md",
                "home:projects/memory.md",
                "home:nowhere",
                "home:sam",
            ]
        );
        assert!(
            nodes[4].missing && nodes[5].missing,
            "ambiguous names are missing too"
        );
        let targets: Vec<&str> = edges.iter().map(|edge| edge.target.as_str()).collect();
        assert_eq!(
            targets,
            [
                "home:nowhere",
                "home:people/sam.md",
                "home:projects/memory.md",
                "home:sam",
            ],
            "duplicates, self links, and links to hidden entries are dropped"
        );

        let with_hidden = GraphOptions {
            include_inbox: true,
            include_archived: true,
        };
        let graph = SpaceGraph {
            entries: vec![
                entry("inbox/draft.md", "inbox"),
                entry("people/sam.md", "active"),
            ],
            links: vec![link("inbox/draft.md", "people/sam.md")],
        };
        let (nodes, edges) = space_graph(&space, graph, with_hidden);
        assert_eq!(nodes.len(), 2);
        assert_eq!(edges.len(), 1);
    }
}
