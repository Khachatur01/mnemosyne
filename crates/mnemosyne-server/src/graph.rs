//! The knowledge graph: entries as nodes and wikilinks as edges. Links
//! resolve the way the entry view resolves them: by path (with or without
//! `.md`), else by file name when exactly one entry has it. A link to nothing
//! becomes a `missing` node. An archived inbox proposal that was merged is
//! joined to the entry it went into.

use std::collections::{BTreeMap, BTreeSet};

use mnemosyne_core::LifecycleStatus;
use mnemosyne_index::VaultGraph;
use serde::{Deserialize, Serialize};

use crate::error::ServerError;
use crate::service::MnemosyneService;

/// The most nodes one graph holds; beyond it the answer says `truncated`.
pub const MAX_GRAPH_NODES: usize = 5000;

/// Which entries a graph shows besides live ones (`GET /v1/graph` parameters).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GraphOptions {
    #[serde(default)]
    pub include_inbox: bool,
    #[serde(default)]
    pub include_archived: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphNode {
    /// The entry path; for a missing node, the link target as written,
    /// without `.md`.
    pub id: String,
    pub title: Option<String>,
    pub entry_type: Option<String>,
    pub status: Option<String>,
    /// No entry has this name yet: only links point at it.
    pub missing: bool,
}

/// Why two entries are joined.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EdgeKind {
    /// A wikilink in the source's text.
    #[default]
    Link,
    /// The source is an archived inbox proposal merged into the target.
    MergedInto,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct GraphEdge {
    pub source: String,
    pub target: String,
    #[serde(default)]
    pub kind: EdgeKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphView {
    pub nodes: Vec<GraphNode>,
    pub edges: Vec<GraphEdge>,
    /// More than [`MAX_GRAPH_NODES`] nodes: the rest are left out.
    pub truncated: bool,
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

fn without_extension(path: &str) -> String {
    path.strip_suffix(".md").unwrap_or(path).to_owned()
}

/// Where each entry is, by path and by file name.
struct EntryIndex {
    by_path: BTreeMap<String, (String, bool)>,
    by_name: BTreeMap<String, Vec<String>>,
}

impl EntryIndex {
    /// The entry a link names, and whether it is shown.
    fn resolve(&self, target: &str) -> Option<(String, bool)> {
        let target = without_extension(target.trim());
        self.by_path.get(&target).cloned().or_else(|| {
            match self.by_name.get(&target).map(Vec::as_slice) {
                Some([only]) if !target.contains('/') => {
                    self.by_path.get(&without_extension(only)).cloned()
                }
                _ => None,
            }
        })
    }
}

/// Nodes and edges of the vault.
pub fn build_graph(graph: &VaultGraph, options: GraphOptions) -> (Vec<GraphNode>, Vec<GraphEdge>) {
    // Every entry, shown or not, so a link to a hidden entry is not "missing".
    let mut index = EntryIndex {
        by_path: BTreeMap::new(),
        by_name: BTreeMap::new(),
    };
    let mut nodes = Vec::new();
    for entry in &graph.entries {
        let path = entry.path.as_str().to_owned();
        let shown = shows(&entry.status, options);
        let stem = without_extension(&path);
        let name = stem.rsplit('/').next().unwrap_or(&stem).to_owned();
        index.by_name.entry(name).or_default().push(path.clone());
        index.by_path.insert(stem, (path.clone(), shown));
        if shown {
            nodes.push(GraphNode {
                id: path,
                title: entry.title.clone(),
                entry_type: Some(entry.entry_type.clone()),
                status: Some(entry.status.clone()),
                missing: false,
            });
        }
    }
    let shown_ids: BTreeSet<String> = nodes.iter().map(|node| node.id.clone()).collect();

    let mut edges = BTreeSet::new();
    let mut missing = BTreeSet::new();
    for link in &graph.links {
        let source_id = link.source.as_str().to_owned();
        if !shown_ids.contains(&source_id) {
            continue;
        }
        let target_id = match index.resolve(&link.target) {
            Some((_, false)) => continue,
            Some((path, true)) => path,
            None => {
                let path = without_extension(link.target.trim());
                missing.insert(path.clone());
                path
            }
        };
        if target_id != source_id {
            edges.insert(GraphEdge {
                source: source_id,
                target: target_id,
                kind: EdgeKind::Link,
            });
        }
    }
    // A merged proposal points at the entry it went into; one that is hidden
    // or gone adds nothing.
    for entry in &graph.entries {
        let Some(merged_into) = entry.merged_into.as_deref() else {
            continue;
        };
        let source_id = entry.path.as_str().to_owned();
        if !shown_ids.contains(&source_id) {
            continue;
        }
        if let Some((target_id, true)) = index.resolve(merged_into)
            && target_id != source_id
        {
            edges.insert(GraphEdge {
                source: source_id,
                target: target_id,
                kind: EdgeKind::MergedInto,
            });
        }
    }
    nodes.extend(missing.into_iter().map(|path| GraphNode {
        id: path,
        title: None,
        entry_type: None,
        status: None,
        missing: true,
    }));
    (nodes, edges.into_iter().collect())
}

impl MnemosyneService {
    /// Entries of the vault and their wikilinks.
    pub async fn knowledge_graph(
        &self,
        raw_token: Option<&str>,
        options: GraphOptions,
    ) -> Result<GraphView, ServerError> {
        self.authenticate(raw_token)?;
        let graph = self.index.graph().await?;
        let (mut nodes, mut edges) = build_graph(&graph, options);
        let truncated = nodes.len() > MAX_GRAPH_NODES;
        if truncated {
            nodes.truncate(MAX_GRAPH_NODES);
            let kept: BTreeSet<&str> = nodes.iter().map(|node| node.id.as_str()).collect();
            edges.retain(|edge| {
                kept.contains(edge.source.as_str()) && kept.contains(edge.target.as_str())
            });
        }
        Ok(GraphView {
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
            merged_into: None,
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
        let graph = VaultGraph {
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
        let (nodes, edges) = build_graph(&graph, GraphOptions::default());
        let ids: Vec<&str> = nodes.iter().map(|node| node.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "decisions/use-turso.md",
                "people/sam.md",
                "notes/sam.md",
                "projects/memory.md",
                "nowhere",
                "sam",
            ]
        );
        assert!(
            nodes[4].missing && nodes[5].missing,
            "ambiguous names are missing too"
        );
        let targets: Vec<&str> = edges.iter().map(|edge| edge.target.as_str()).collect();
        assert_eq!(
            targets,
            ["nowhere", "people/sam.md", "projects/memory.md", "sam"],
            "duplicates, self links, and links to hidden entries are dropped"
        );

        let with_hidden = GraphOptions {
            include_inbox: true,
            include_archived: true,
        };
        let graph = VaultGraph {
            entries: vec![
                entry("inbox/draft.md", "inbox"),
                entry("people/sam.md", "active"),
            ],
            links: vec![link("inbox/draft.md", "people/sam.md")],
        };
        let (nodes, edges) = build_graph(&graph, with_hidden);
        assert_eq!(nodes.len(), 2);
        assert_eq!(edges.len(), 1);
    }

    #[test]
    fn a_merged_proposal_joins_the_entry_it_went_into() {
        let merged = |path: &str, into: &str| GraphEntry {
            merged_into: Some(into.to_owned()),
            ..entry(path, "archived")
        };
        let graph = VaultGraph {
            entries: vec![
                merged("archive/inbox/idea.md", "projects/memory.md"),
                merged("archive/inbox/lost.md", "projects/gone.md"),
                entry("projects/memory.md", "active"),
            ],
            links: vec![],
        };
        let with_archived = GraphOptions {
            include_inbox: false,
            include_archived: true,
        };
        let (nodes, edges) = build_graph(&graph, with_archived);
        assert_eq!(
            nodes.len(),
            3,
            "a merge target that is gone is not a missing node"
        );
        assert_eq!(
            edges,
            [GraphEdge {
                source: "archive/inbox/idea.md".to_owned(),
                target: "projects/memory.md".to_owned(),
                kind: EdgeKind::MergedInto,
            }]
        );

        let (nodes, edges) = build_graph(&graph, GraphOptions::default());
        assert_eq!(nodes.len(), 1);
        assert!(edges.is_empty(), "hidden proposals add no edges");
    }
}
