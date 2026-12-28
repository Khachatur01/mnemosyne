//! Capture pipeline: raw archive -> secret scan -> schema catalog ->
//! nonce-fenced LLM routing -> deterministic entity resolution & table
//! validation -> atomic `ChangeSet`s, plus background multi-part `CaptureJob`s.

pub mod capture;
mod embedding;
mod error;
pub mod files;
mod normalize;
mod pipeline;
mod queue;
mod secrets;
mod source;

pub use capture::{CaptureInput, CapturePipeline, is_owner_direct_source};
pub use embedding::IndexEmbedder;
pub use error::CaptureError;
pub use normalize::{normalize_for_matching, normalize_payload, split_into_parts};
pub use pipeline::{
    CaptureBatchOptions, CaptureJobReport, CaptureSettings, Progress, RejectedItem,
};
pub use queue::{CaptureJob, CaptureJobStore, JobState};
pub use secrets::find_secret;
pub use source::{CaptureFuture, Connector, SourceFormat, SourceInput};
