use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;

use chrono::{DateTime, NaiveDate, Utc};
use mnemosyne_core::{
    ClaimAttribution, EntityAlias, EntryId, EntrySlug, EntryTypeName, FieldName, LifecycleStatus,
    Line,
};
use mnemosyne_tables::{ProjectedValueKind, RowId, TableRow, TableSchema, TableSlug};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::StoreError;
use crate::ranking::ScoreBreakdown;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, StoreError>> + Send + 'a>>;

/// Embedding provider used when indexing entries or running semantic queries.
pub trait TextEmbedder: Send + Sync {
    fn embed<'a>(&'a self, text: &'a str) -> BoxFuture<'a, Vec<f32>>;
}

/// Optional patch for nullable scalar fields on [`EntryUpdate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FieldPatch<T> {
    Set(T),
    Clear,
}

impl<T> FieldPatch<T> {
    pub fn apply(self, slot: &mut Option<T>) {
        match self {
            Self::Set(value) => *slot = Some(value),
            Self::Clear => *slot = None,
        }
    }
}

/// Full canonical entry record stored in `memory.turso`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EntryRecord {
    pub entry_id: EntryId,
    pub slug: Option<EntrySlug>,
    pub entry_type: EntryTypeName,
    pub is_entity: bool,
    pub title: String,
    pub status: LifecycleStatus,
    pub sensitive: bool,
    pub attribution: ClaimAttribution,
    pub author: Option<String>,
    pub stale_after: Option<NaiveDate>,
    pub fields: BTreeMap<String, Value>,
    pub sources: Vec<String>,
    pub aliases: Vec<String>,
    pub body: String,
    pub token_count: usize,
    pub merged_into: Option<EntryId>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// An outgoing link from an entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntryLinkView {
    pub target: String,
    pub resolved_id: Option<EntryId>,
    pub target_title: Option<String>,
    pub link_kind: String,
}

/// An incoming link pointing to an entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BacklinkView {
    pub source_id: EntryId,
    pub source_title: String,
    pub source_type: EntryTypeName,
    pub link_kind: String,
}

/// Entry record enriched with its immediate outgoing links and incoming backlinks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EntryDetail {
    pub entry: EntryRecord,
    pub outgoing_links: Vec<EntryLinkView>,
    pub backlinks: Vec<BacklinkView>,
}

/// Parameters for creating a new entry in [`crate::MemoryStore`].
#[derive(Debug, Clone)]
pub struct NewEntry {
    pub slug: Option<EntrySlug>,
    pub entry_type: EntryTypeName,
    pub title: Line,
    pub status: LifecycleStatus,
    pub sensitive: bool,
    pub attribution: ClaimAttribution,
    pub author: Option<Line>,
    pub stale_after: Option<NaiveDate>,
    pub fields: BTreeMap<FieldName, Value>,
    pub sources: Vec<Line>,
    pub aliases: Vec<EntityAlias>,
    pub body: String,
    pub recorded_at: Option<DateTime<Utc>>,
    pub valid_from: Option<NaiveDate>,
}

/// Partial update to an existing entry in [`crate::MemoryStore`].
#[derive(Debug, Clone, Default)]
pub struct EntryUpdate {
    pub slug: Option<FieldPatch<EntrySlug>>,
    pub entry_type: Option<EntryTypeName>,
    pub title: Option<Line>,
    pub status: Option<LifecycleStatus>,
    pub sensitive: Option<bool>,
    pub attribution: Option<ClaimAttribution>,
    pub author: Option<FieldPatch<Line>>,
    pub stale_after: Option<FieldPatch<NaiveDate>>,
    pub fields: BTreeMap<FieldName, Option<Value>>,
    pub sources: Option<Vec<Line>>,
    pub aliases: Option<Vec<EntityAlias>>,
    pub body: Option<String>,
    pub recorded_at: Option<DateTime<Utc>>,
    pub valid_from: Option<NaiveDate>,
}

/// Summary of an identifiable entity returned by `resolve_entity`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EntityCandidate {
    pub entry_id: EntryId,
    pub slug: Option<EntrySlug>,
    pub entry_type: EntryTypeName,
    pub title: String,
    pub status: LifecycleStatus,
    pub sensitive: bool,
    pub fields: BTreeMap<String, Value>,
    pub aliases: Vec<String>,
}

/// Outcome of resolving a mention or query against identifiable entities.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "resolution", rename_all = "snake_case")]
pub enum ResolveEntityOutcome {
    Exact { entity: EntityCandidate },
    Ambiguous { candidates: Vec<EntityCandidate> },
    NotFound,
}

/// One historical value recorded in `entity_field_history`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FieldHistoryRecord {
    pub history_id: i64,
    pub entry_id: EntryId,
    pub field_name: FieldName,
    pub value: Value,
    pub valid_from: Option<NaiveDate>,
    pub valid_to: Option<NaiveDate>,
    pub source: Option<String>,
    pub recorded_at: DateTime<Utc>,
}

/// Result of permanently deleting an entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HardForgetReport {
    pub entry_id: EntryId,
    pub dangling_links_from: Vec<EntryId>,
}

/// Result of merging `source_id` into `target_id`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MergeEntitiesReport {
    pub source_id: EntryId,
    pub target_id: EntryId,
    pub target: EntryRecord,
    pub merged_aliases: Vec<String>,
    pub updated_entries: Vec<EntryId>,
    pub links_rewritten: usize,
    pub table_rows_rewritten: usize,
}

/// Parameters for lexical, semantic, or hybrid search against `memory.turso`.
#[derive(Debug, Clone)]
pub struct SearchQuery {
    pub text: String,
    pub query_embedding: Option<Vec<f32>>,
    pub entry_types: Vec<String>,
    pub is_entity: Option<bool>,
    pub include_archived: bool,
    pub as_of_date: NaiveDate,
    pub limit: usize,
}

impl SearchQuery {
    pub fn new(text: impl Into<String>, as_of_date: NaiveDate) -> Self {
        Self {
            text: text.into(),
            query_embedding: None,
            entry_types: Vec::new(),
            is_entity: None,
            include_archived: false,
            as_of_date,
            limit: 20,
        }
    }
}

/// One ranked entry returned by [`crate::MemoryStore::search`].
#[derive(Debug, Clone, PartialEq)]
pub struct SearchHit {
    pub entry_id: EntryId,
    pub slug: Option<EntrySlug>,
    pub entry_type: String,
    pub is_entity: bool,
    pub title: String,
    pub status: String,
    pub sensitive: bool,
    pub stale_after: Option<NaiveDate>,
    pub snippet: String,
    pub score: f64,
    pub breakdown: ScoreBreakdown,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GraphQueryOptions {
    pub include_archived: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryGraphNode {
    pub id: String,
    pub entry_id: Option<EntryId>,
    pub slug: Option<String>,
    pub entry_type: Option<String>,
    pub is_entity: bool,
    pub title: Option<String>,
    pub status: Option<String>,
    pub missing: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct MemoryGraphEdge {
    pub source: String,
    pub target: String,
    pub link_kind: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryGraph {
    pub nodes: Vec<MemoryGraphNode>,
    pub edges: Vec<MemoryGraphEdge>,
}

/// Stored relational table catalog record in `table_schemas`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TableRecord {
    pub schema: TableSchema,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveRowMode {
    Archived,
    HardDeleted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableRefLocation {
    pub source_table: TableSlug,
    pub source_row_id: RowId,
    pub source_column: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchiveRowReport {
    pub table_slug: TableSlug,
    pub row_id: RowId,
    pub mode: ArchiveRowMode,
    pub referencing_rows: Vec<TableRefLocation>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueryColumnInfo {
    pub name: String,
    pub kind: ProjectedValueKind,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TableQueryResult {
    pub columns: Vec<QueryColumnInfo>,
    pub rows: Vec<BTreeMap<String, Value>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DossierBacklinkedNote {
    pub entry: EntryRecord,
    pub link_kinds: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DossierTableSlice {
    pub schema: TableSchema,
    pub rows: Vec<TableRow>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EntityDossier {
    pub entry: EntryRecord,
    pub outgoing_links: Vec<EntryLinkView>,
    pub backlinks: Vec<BacklinkView>,
    pub field_history: Vec<FieldHistoryRecord>,
    pub backlinked_notes: Vec<DossierBacklinkedNote>,
    pub table_slices: Vec<DossierTableSlice>,
}

/// Longitudinal trigger completion/dismissal statistics over a date window.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TriggerPatternStats {
    pub total: usize,
    pub done: usize,
    pub dismissed: usize,
    pub armed: usize,
    pub fired: usize,
    pub snoozed: usize,
    pub by_condition_kind: BTreeMap<String, usize>,
    pub triggers: Vec<mnemosyne_notify::Trigger>,
}
