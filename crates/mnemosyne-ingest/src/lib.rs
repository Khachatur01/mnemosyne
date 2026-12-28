//! Ingestion: raw source → normalized text → LLM extraction with verified
//! source quotes → hash and semantic dedupe → conflict marking → inbox.
//!
//! Nothing here promotes an entry: every proposal lands in the vault's
//! `inbox/` for review, in one commit per source.

mod embedding;
mod error;
pub mod files;
pub mod inbox;
mod normalize;
mod pipeline;
mod proposal;
mod queue;
mod secrets;
mod source;

pub use embedding::IndexEmbedder;
pub use error::IngestError;
pub use normalize::{normalize_for_matching, normalize_payload, split_into_parts};
pub use pipeline::{
    CheckedRelation, ConflictCheck, DuplicateEntry, DuplicateReason, IngestOptions, IngestPipeline,
    IngestReport, IngestSettings, Progress, ProposalBatchReport, ProposedEntry, RejectedItem,
};
pub use proposal::{
    ExtractionProvenance, Proposal, content_hash, document_content_hash, proposal_from_extracted,
};
pub use queue::{IngestJob, JobState, TursoJobQueue};
pub use secrets::find_secret;
pub use source::{Connector, IngestFuture, SourceFormat, SourceInput};
