//! Turso-canonical storage (`memory.turso`) for Mnemosyne v2 plus the
//! content-addressed raw source archive.

mod error;
mod memory;
mod model;
mod ranking;
mod raw_archive;
mod tokenizer;

pub use error::StoreError;
pub use memory::{MemoryStore, embedding_input_for_entry, new_entry_id};
pub use model::{
    BacklinkView, BoxFuture, EntityCandidate, EntryDetail, EntryLinkView, EntryRecord, EntryUpdate,
    FieldHistoryRecord, FieldPatch, GraphQueryOptions, HardForgetReport, MemoryGraph,
    MemoryGraphEdge, MemoryGraphNode, MergeEntitiesReport, NewEntry, ResolveEntityOutcome,
    SearchHit, SearchQuery, TextEmbedder,
};
pub use ranking::{ScoreBreakdown, cosine_similarity};
pub use raw_archive::{RawArchive, RawContentId, RawMetadata, RawStoreOutcome};
pub use tokenizer::{build_snippet, tokenize};
