//! Turso-canonical storage (`memory.turso`) for Mnemosyne v2 plus the
//! content-addressed raw source archive.

mod attachments;
mod capture_jobs;
mod changeset;
mod error;
mod memory;
mod model;
mod ranking;
mod raw_archive;
mod tables;
mod tokenizer;
mod triggers;

pub use attachments::{AttachmentMeta, AttachmentStore};
pub use changeset::new_changeset_id;
pub use error::StoreError;
pub use memory::{MemoryStore, embedding_input_for_entry, new_entry_id};
pub use model::{
    ArchiveRowMode, ArchiveRowReport, BacklinkView, BoxFuture, DossierBacklinkedNote,
    DossierTableSlice, EntityCandidate, EntityDossier, EntryDetail, EntryLinkView, EntryRecord,
    EntryUpdate, FieldHistoryRecord, FieldPatch, GraphQueryOptions, HardForgetReport, MemoryGraph,
    MemoryGraphEdge, MemoryGraphNode, MergeEntitiesReport, NewEntry, QueryColumnInfo,
    ResolveEntityOutcome, SearchHit, SearchQuery, TableQueryResult, TableRecord, TableRefLocation,
    TextEmbedder, TriggerPatternStats,
};
pub use ranking::{ScoreBreakdown, cosine_similarity};
pub use raw_archive::{RawArchive, RawContentId, RawMetadata, RawStoreOutcome};
pub use tables::new_row_id;
pub use tokenizer::{build_snippet, tokenize};
pub use triggers::{
    NewDeliveryAttempt, PendingDigestBatch, PendingPushDelivery, PendingTriggerDeliveries,
    TriggerEvaluationReport, new_trigger_id,
};
