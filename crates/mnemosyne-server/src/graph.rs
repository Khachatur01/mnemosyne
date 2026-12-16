//! The knowledge graph: entries as nodes and wikilinks as edges, across the
//! spaces a caller may read. Links resolve the way the entry view resolves
//! them: by path (with or without `.md`), else by file name when exactly one
//! entry has it. A link to nothing becomes a `missing` node. An archived inbox
//! proposal that was merged is joined to the entry it went into.

use std::collections::{BTreeMap, BTreeSet};

use mnemosyne_core::{LifecycleStatus, SpaceId, resolve_link_target};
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

/// Where each entry of one space is, by path and by file name.
struct SpaceIndex {
    by_path: BTreeMap<String, (String, bool)>,
    by_name: BTreeMap<String, Vec<String>>,
}

fn without_extension(path: &str) -> String {
    path.strip_suffix(".md").unwrap_or(path).to_owned()
}

impl SpaceIndex {
    /// The entry a link names in this space, and whether it is shown.
    fn resolve(&self, target: &str) -> Option<(String, bool)> {
        let target = without_extension(target);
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

/// Nodes and edges of the spaces in view. A `[[space/path]]` link joins two
/// spaces when both are in view; a link into a space outside the view is
/// left out, since the reader may not be able to read it. `known_spaces` are
/// all configured spaces, so such links are not mistaken for folders.
pub fn build_graph(
    spaces: Vec<(SpaceId, SpaceGraph)>,
    known_spaces: &[SpaceId],
    options: GraphOptions,
) -> (Vec<GraphNode>, Vec<GraphEdge>) {
    let mut indexes: BTreeMap<SpaceId, SpaceIndex> = BTreeMap::new();
    let mut nodes = Vec::new();
    for (space_id, graph) in &spaces {
        // Every entry, shown or not, so a link to a hidden entry is not "missing".
        let mut index = SpaceIndex {
            by_path: BTreeMap::new(),
            by_name: BTreeMap::new(),
        };
        for entry in &graph.entries {
            let path = entry.path.as_str().to_owned();
            let shown = shows(&entry.status, options);
            let stem = without_extension(&path);
            let name = stem.rsplit('/').next().unwrap_or(&stem).to_owned();
            index.by_name.entry(name).or_default().push(path.clone());
            index.by_path.insert(stem, (path.clone(), shown));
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
        indexes.insert(space_id.clone(), index);
    }
    let shown_ids: BTreeSet<String> = nodes.iter().map(|node| node.id.clone()).collect();

    let mut edges = BTreeSet::new();
    let mut missing = BTreeSet::new();
    for (space_id, graph) in &spaces {
        for link in &graph.links {
            let source_id = node_id(space_id, link.source.as_str());
            if !shown_ids.contains(&source_id) {
                continue;
            }
            let target = resolve_link_target(&link.target, space_id, |candidate| {
                known_spaces.iter().any(|known| known.as_str() == candidate)
            });
            let target_space = target.space;
            let Some(index) = indexes.get(&target_space) else {
                continue;
            };
            let target_id = match index.resolve(target.path) {
                Some((_, false)) => continue,
                Some((path, true)) => node_id(&target_space, &path),
                None => {
                    let path = without_extension(target.path);
                    missing.insert((target_space.clone(), path.clone()));
                    node_id(&target_space, &path)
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
    }
    // A merged proposal points at the entry it went into; one that is hidden
    // or gone adds nothing.
    for (space_id, graph) in &spaces {
        let Some(index) = indexes.get(space_id) else {
            continue;
        };
        for entry in &graph.entries {
            let Some(merged_into) = entry.merged_into.as_deref() else {
                continue;
            };
            let source_id = node_id(space_id, entry.path.as_str());
            if !shown_ids.contains(&source_id) {
                continue;
            }
            if let Some((path, true)) = index.resolve(merged_into) {
                let target_id = node_id(space_id, &path);
                if target_id != source_id {
                    edges.insert(GraphEdge {
                        source: source_id,
                        target: target_id,
                        kind: EdgeKind::MergedInto,
                    });
                }
            }
        }
    }
    nodes.extend(missing.into_iter().map(|(space_id, path)| GraphNode {
        id: node_id(&space_id, &path),
        space_id,
        path,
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

        let mut graphs = Vec::with_capacity(spaces.len());
        for space_id in &spaces {
            graphs.push((space_id.clone(), self.index.graph(space_id).await?));
        }
        let known_spaces = self.runtime().space_ids.clone();
        let (mut nodes, mut edges) = build_graph(graphs, &known_spaces, options);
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
    fn links_join_spaces_in_view_and_skip_the_rest() {
        let home = SpaceId::new("home").unwrap();
        let work = SpaceId::new("work").unwrap();
        let home_graph = SpaceGraph {
            entries: vec![entry("notes/plan.md", "active")],
            links: vec![
                link("notes/plan.md", "work/decisions/use-turso"),
                link("notes/plan.md", "work/ghost"),
                link("notes/plan.md", "vault/secret"),
                link("notes/plan.md", "home/notes/plan"),
            ],
        };
        let work_graph = SpaceGraph {
            entries: vec![entry("decisions/use-turso.md", "active")],
            links: vec![],
        };
        let known = [home.clone(), work.clone(), SpaceId::new("vault").unwrap()];
        let (nodes, edges) = build_graph(
            vec![(home, home_graph), (work, work_graph)],
            &known,
            GraphOptions::default(),
        );
        let ids: Vec<&str> = nodes.iter().map(|node| node.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "home:notes/plan.md",
                "work:decisions/use-turso.md",
                "work:ghost"
            ]
        );
        let targets: Vec<&str> = edges.iter().map(|edge| edge.target.as_str()).collect();
        assert_eq!(
            targets,
            ["work:decisions/use-turso.md", "work:ghost"],
            "the space outside the view is left out, and a full link to itself is no edge"
        );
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
        let (nodes, edges) = build_graph(
            vec![(space.clone(), graph)],
            std::slice::from_ref(&space),
            GraphOptions::default(),
        );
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
        let (nodes, edges) = build_graph(
            vec![(space.clone(), graph)],
            std::slice::from_ref(&space),
            with_hidden,
        );
        assert_eq!(nodes.len(), 2);
        assert_eq!(edges.len(), 1);
    }

    #[test]
    fn a_merged_proposal_joins_the_entry_it_went_into() {
        let space = SpaceId::new("home").unwrap();
        let merged = |path: &str, into: &str| GraphEntry {
            merged_into: Some(into.to_owned()),
            ..entry(path, "archived")
        };
        let graph = || SpaceGraph {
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
        let (nodes, edges) = build_graph(
            vec![(space.clone(), graph())],
            std::slice::from_ref(&space),
            with_archived,
        );
        assert_eq!(
            nodes.len(),
            3,
            "a merge target that is gone is not a missing node"
        );
        assert_eq!(
            edges,
            [GraphEdge {
                source: "home:archive/inbox/idea.md".to_owned(),
                target: "home:projects/memory.md".to_owned(),
                kind: EdgeKind::MergedInto,
            }]
        );

        let (nodes, edges) = build_graph(
            vec![(space.clone(), graph())],
            std::slice::from_ref(&space),
            GraphOptions::default(),
        );
        assert_eq!(nodes.len(), 1);
        assert!(edges.is_empty(), "hidden proposals add no edges");
    }
}
