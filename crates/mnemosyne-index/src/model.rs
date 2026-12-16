use std::future::Future;
use std::pin::Pin;

use chrono::NaiveDate;
use mnemosyne_okf::Document;
use mnemosyne_store::{EntryPath, Vault};

use crate::error::IndexError;
use crate::ranking::ScoreBreakdown;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, IndexError>> + Send + 'a>>;

/// Embedding provider used during indexing or query construction. Keeps LLM
/// provider specifics out of `mnemosyne-index`; implementations may call the network.
pub trait TextEmbedder: Send + Sync {
    fn embed<'a>(&'a self, text: &'a str) -> BoxFuture<'a, Vec<f32>>;
}

/// Recorded state of the index after a full rebuild of the vault.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Watermark {
    pub head_revision: String,
    pub entry_count: usize,
}

/// Parameters for a lexical, semantic, or hybrid search.
#[derive(Debug, Clone)]
pub struct SearchQuery {
    /// Free-text query for BM25 matching (may be empty for pure vector/filter queries).
    pub text: String,
    /// Optional dense vector for semantic/hybrid matching.
    pub query_embedding: Option<Vec<f32>>,
    /// Restrict to specific OKF `type` values when non-empty.
    pub entry_types: Vec<String>,
    /// Whether `inbox` items should be returned (default: `false`).
    pub include_inbox: bool,
    /// Whether `archived` items should be returned (default: `false`).
    pub include_archived: bool,
    /// Reference date for evaluating `stale_after` freshness decay.
    pub as_of_date: NaiveDate,
    /// Maximum number of hits to return.
    pub limit: usize,
}

impl SearchQuery {
    pub fn new(text: impl Into<String>, as_of_date: NaiveDate) -> Self {
        Self {
            text: text.into(),
            query_embedding: None,
            entry_types: Vec::new(),
            include_inbox: false,
            include_archived: false,
            as_of_date,
            limit: 20,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SearchHit {
    pub path: EntryPath,
    pub entry_type: String,
    pub title: Option<String>,
    pub status: String,
    pub stale_after: Option<NaiveDate>,
    pub snippet: String,
    pub score: f64,
    pub breakdown: ScoreBreakdown,
}

/// One link as stored: from an entry, with its target as written
/// (normalized, without `.md`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncomingLink {
    pub source: EntryPath,
    pub target: String,
}

/// Immediate outgoing links and incoming backlinks around one entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkNeighborhood {
    pub outgoing_targets: Vec<String>,
    /// Links whose target text could name this entry (its path, or its file
    /// name alone); callers decide which really do, since a bare name
    /// names an entry only when no other entry has it.
    pub incoming: Vec<IncomingLink>,
}

/// One indexed entry, as a knowledge graph shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphEntry {
    pub path: EntryPath,
    pub entry_type: String,
    pub title: Option<String>,
    pub status: String,
    /// For a merged inbox proposal, the entry it was merged into.
    pub merged_into: Option<String>,
}

/// A wikilink as written: from an entry to a normalized target, which may
/// name an entry by path or only by file name, or nothing at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphLink {
    pub source: EntryPath,
    pub target: String,
}

/// Every entry of the vault and every link between them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VaultGraph {
    pub entries: Vec<GraphEntry>,
    pub links: Vec<GraphLink>,
}

/// Engine-agnostic storage trait for the rebuildable knowledge index.
pub trait IndexStorage: Send + Sync {
    fn migrate(&self) -> BoxFuture<'_, ()>;

    fn index_entry<'a>(
        &'a self,
        path: &'a EntryPath,
        document: &'a Document,
        embedding: Option<&'a [f32]>,
    ) -> BoxFuture<'a, ()>;

    fn remove_entry<'a>(&'a self, path: &'a EntryPath) -> BoxFuture<'a, ()>;

    /// Indexes every entry of `vault` again, replacing what was there.
    fn rebuild<'a>(
        &'a self,
        vault: &'a Vault,
        embedder: Option<&'a dyn TextEmbedder>,
    ) -> BoxFuture<'a, Watermark>;

    fn watermark(&self) -> BoxFuture<'_, Option<Watermark>>;

    fn search<'a>(&'a self, query: &'a SearchQuery) -> BoxFuture<'a, Vec<SearchHit>>;

    fn outgoing_links<'a>(&'a self, path: &'a EntryPath) -> BoxFuture<'a, Vec<String>>;

    /// Entries whose links have exactly this target text.
    fn backlinks<'a>(&'a self, target: &'a str) -> BoxFuture<'a, Vec<EntryPath>>;

    fn neighborhood<'a>(&'a self, path: &'a EntryPath) -> BoxFuture<'a, LinkNeighborhood>;

    /// Links whose target text could name `path`: its path or its file name.
    fn links_to<'a>(&'a self, path: &'a EntryPath) -> BoxFuture<'a, Vec<IncomingLink>>;

    /// All entries and the links they write, for graph views.
    fn graph(&self) -> BoxFuture<'_, VaultGraph>;
}
