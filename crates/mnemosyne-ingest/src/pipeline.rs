use std::num::NonZeroUsize;
use std::sync::{Arc, RwLock};

use mnemosyne_core::{ClaimAttribution, EntryTypeCatalog, Fraction, seed_types};
use mnemosyne_llm::ModelRouter;
use mnemosyne_store::{MemoryStore, RawArchive};
use serde::{Deserialize, Serialize};

use crate::error::IngestError;
use crate::normalize::{normalize_payload, split_into_parts};
use crate::secrets::find_secret;
use crate::source::SourceInput;

fn default_max_part_chars() -> NonZeroUsize {
    NonZeroUsize::new(12_000).expect("non-zero")
}
fn default_max_parts() -> NonZeroUsize {
    NonZeroUsize::new(40).expect("non-zero")
}
fn default_max_source_bytes() -> NonZeroUsize {
    NonZeroUsize::new(2_000_000).expect("non-zero")
}
fn default_duplicate_similarity() -> Fraction {
    Fraction::new(0.95).expect("in range")
}
fn default_related_similarity() -> Fraction {
    Fraction::new(0.75).expect("in range")
}
fn default_max_neighbors() -> usize {
    4
}
fn default_min_confidence() -> Fraction {
    Fraction::new(0.5).expect("in range")
}

/// `[ingest]` section of the server configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IngestSettings {
    #[serde(default = "default_max_part_chars")]
    pub max_part_chars: NonZeroUsize,
    #[serde(default = "default_max_parts")]
    pub max_parts: NonZeroUsize,
    #[serde(default = "default_max_source_bytes")]
    pub max_source_bytes: NonZeroUsize,
    #[serde(default = "default_duplicate_similarity")]
    pub duplicate_similarity: Fraction,
    #[serde(default = "default_related_similarity")]
    pub related_similarity: Fraction,
    #[serde(default = "default_max_neighbors")]
    pub max_neighbors: usize,
    #[serde(default = "default_min_confidence")]
    pub min_confidence: Fraction,
}

impl Default for IngestSettings {
    fn default() -> Self {
        Self {
            max_part_chars: default_max_part_chars(),
            max_parts: default_max_parts(),
            max_source_bytes: default_max_source_bytes(),
            duplicate_similarity: default_duplicate_similarity(),
            related_similarity: default_related_similarity(),
            max_neighbors: default_max_neighbors(),
            min_confidence: default_min_confidence(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct IngestOptions {
    pub owner_names: Vec<String>,
    pub instructions: Option<String>,
    pub force: bool,
    pub progress: Option<Progress>,
}

pub type ProgressAnswer = std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send>>;

#[derive(Clone)]
pub struct Progress(pub Arc<dyn Fn(usize, usize) -> ProgressAnswer + Send + Sync>);

impl std::fmt::Debug for Progress {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Progress(..)")
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProposedEntry {
    pub inbox_path: String,
    pub target_path: String,
    pub entry_type: String,
    pub title: String,
    pub attribution: ClaimAttribution,
    pub conflicts_with: Vec<String>,
    pub refines: Option<String>,
    #[serde(default)]
    pub conflict_check_pending: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictCheck {
    Now,
    Later,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckedRelation {
    Unrelated,
    Contradicts(String),
    Refines(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DuplicateReason {
    ExactMatch,
    SimilarEntry,
    JudgedDuplicate,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DuplicateEntry {
    pub entry_type: String,
    pub title: String,
    pub existing_path: String,
    pub reason: DuplicateReason,
    pub similarity: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RejectedItem {
    pub part: usize,
    pub title: Option<String>,
    pub reason: String,
    pub raw_output: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ProposalBatchReport {
    pub proposed: Vec<ProposedEntry>,
    pub duplicates: Vec<DuplicateEntry>,
    pub warnings: Vec<String>,
    pub commit: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IngestReport {
    pub raw_content_id: String,
    pub raw_already_archived: bool,
    pub already_ingested: bool,
    pub parts: usize,
    pub extracted_by: Option<String>,
    pub proposed: Vec<ProposedEntry>,
    pub duplicates: Vec<DuplicateEntry>,
    pub rejected: Vec<RejectedItem>,
    pub warnings: Vec<String>,
    #[serde(default)]
    pub commits: Vec<String>,
    #[serde(default)]
    pub stopped_after: Option<usize>,
}

/// Capture/ingest coordinator over `MemoryStore` (expanded to `CapturePipeline` in M3).
pub struct IngestPipeline {
    raw_archive: Option<Arc<RawArchive>>,
    router: RwLock<ModelRouter>,
    _memory: Arc<MemoryStore>,
    settings: RwLock<IngestSettings>,
    entry_types: RwLock<EntryTypeCatalog>,
}

impl IngestPipeline {
    pub fn new(
        raw_archive: Option<Arc<RawArchive>>,
        router: ModelRouter,
        memory: Arc<MemoryStore>,
        settings: IngestSettings,
    ) -> Self {
        Self {
            raw_archive,
            router: RwLock::new(router),
            _memory: memory,
            settings: RwLock::new(settings),
            entry_types: RwLock::new(EntryTypeCatalog::new(seed_types())),
        }
    }

    pub fn router(&self) -> ModelRouter {
        self.router.read().expect("router lock poisoned").clone()
    }

    pub fn settings(&self) -> IngestSettings {
        self.settings
            .read()
            .expect("settings lock poisoned")
            .clone()
    }

    pub fn entry_types(&self) -> EntryTypeCatalog {
        self.entry_types
            .read()
            .expect("entry type lock poisoned")
            .clone()
    }

    pub fn reconfigure(
        &self,
        router: ModelRouter,
        settings: IngestSettings,
        entry_types: EntryTypeCatalog,
    ) {
        *self.router.write().expect("router lock poisoned") = router;
        *self.settings.write().expect("settings lock poisoned") = settings;
        *self.entry_types.write().expect("entry type lock poisoned") = entry_types;
    }

    pub fn check_source(&self, source: &SourceInput) -> Result<usize, IngestError> {
        let parts = self.source_parts(source)?;
        self.raw_archive.as_ref().ok_or_else(|| {
            IngestError::NotConfigured("`raw_archive_path` is not set".to_owned())
        })?;
        if self.entry_types().extractable().next().is_none() {
            return Err(IngestError::NotConfigured(
                "no entry type may be extracted; mark one as extractable".to_owned(),
            ));
        }
        let _ = self
            .router()
            .chat_for(mnemosyne_llm::LlmTask::Capture, false)?;
        Ok(parts.len())
    }

    pub fn source_parts(&self, source: &SourceInput) -> Result<Vec<String>, IngestError> {
        if source.payload.len() > self.settings().max_source_bytes.get() {
            return Err(IngestError::InvalidSource(format!(
                "source payload exceeds {} bytes",
                self.settings().max_source_bytes.get()
            )));
        }
        let normalized = normalize_payload(source.format, &source.payload)?;
        if let Some(kind) = find_secret(&normalized) {
            return Err(IngestError::InvalidSource(format!(
                "source appears to contain {kind}; strip credentials before ingesting"
            )));
        }
        let parts = split_into_parts(&normalized, self.settings().max_part_chars.get());
        if parts.len() > self.settings().max_parts.get() {
            return Err(IngestError::InvalidSource(format!(
                "source needs {} parts; the limit is {}",
                parts.len(),
                self.settings().max_parts.get()
            )));
        }
        Ok(parts)
    }

    pub async fn ingest_source(
        &self,
        _author: &str,
        _source: SourceInput,
        _options: &IngestOptions,
    ) -> Result<IngestReport, IngestError> {
        Err(IngestError::NotConfigured(
            "legacy inbox extraction is replaced by Capture ChangeSets in M3".to_owned(),
        ))
    }
}
