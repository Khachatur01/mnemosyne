use std::num::NonZeroUsize;
use std::sync::{Arc, RwLock};

use mnemosyne_core::{ChangeOp, ClaimAttribution, EntryTypeCatalog, Fraction, seed_types};
use mnemosyne_llm::{ChatModel, LlmError, LlmTask, ModelRouter};
use mnemosyne_store::{MemoryStore, RawArchive};
use serde::{Deserialize, Serialize};

use crate::capture::{CaptureInput, CapturePipeline};
use crate::error::IngestError;
use crate::normalize::{normalize_payload, split_into_parts};
use crate::secrets::find_secret;
use crate::source::{SourceFormat, SourceInput};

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
    pub changeset_ids: Vec<String>,
    #[serde(default)]
    pub stopped_after: Option<usize>,
}

/// Capture/ingest coordinator over `MemoryStore`.
pub struct IngestPipeline {
    raw_archive: Option<Arc<RawArchive>>,
    router: RwLock<ModelRouter>,
    memory: Arc<MemoryStore>,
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
            memory,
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
        source: SourceInput,
        options: &IngestOptions,
    ) -> Result<IngestReport, IngestError> {
        let parts = self.source_parts(&source)?;
        let raw_archive = self.raw_archive.as_ref().ok_or_else(|| {
            IngestError::NotConfigured("`raw_archive_path` is not set".to_owned())
        })?;
        if self.entry_types().extractable().next().is_none() {
            return Err(IngestError::NotConfigured(
                "no entry type may be extracted; mark one as extractable".to_owned(),
            ));
        }
        let chat_model = self.router().chat_for(LlmTask::Capture, false)?;
        let extracted_by = Some(chat_model.describe());

        let raw_outcome = raw_archive.store_at(
            &source.source_kind,
            &source.source_reference,
            &source.payload,
            source.captured_at,
        )?;

        let mut report = IngestReport {
            raw_content_id: raw_outcome.metadata.content_id.to_string(),
            raw_already_archived: raw_outcome.deduplicated,
            already_ingested: false,
            parts: parts.len(),
            extracted_by,
            proposed: Vec::new(),
            duplicates: Vec::new(),
            rejected: Vec::new(),
            warnings: Vec::new(),
            commits: Vec::new(),
            changeset_ids: Vec::new(),
            stopped_after: None,
        };

        let capture_pipeline = CapturePipeline::new(
            self.raw_archive.clone(),
            self.router(),
            self.memory.clone(),
            self.settings(),
            self.entry_types(),
        );

        let total_parts = parts.len();
        for (index, part) in parts.into_iter().enumerate() {
            let part_number = index + 1;
            if !part.trim().is_empty() {
                let part_reference = if total_parts == 1 {
                    source.source_reference.clone()
                } else {
                    format!(
                        "{}#part-{part_number}/{total_parts}",
                        source.source_reference
                    )
                };
                let input = CaptureInput {
                    source_kind: source.source_kind.clone(),
                    source_reference: part_reference,
                    format: SourceFormat::Text,
                    payload: part.into_bytes(),
                    attachment_refs: Vec::new(),
                    captured_at: source.captured_at,
                    owner_names: options.owner_names.clone(),
                    instructions: options.instructions.clone(),
                    sensitive: false,
                    auto_apply_hint: Some(false),
                };

                match capture_pipeline.capture_non_empty(input).await {
                    Ok(Some(changeset)) => {
                        report.changeset_ids.push(changeset.id.as_str().to_owned());
                        for operation in &changeset.operations {
                            report
                                .proposed
                                .push(proposed_entry_from_op(changeset.id.as_str(), operation));
                        }
                    }
                    Ok(None) => {}
                    Err(IngestError::InvalidProposal(reason)) => {
                        report.rejected.push(RejectedItem {
                            part: part_number,
                            title: None,
                            reason,
                            raw_output: None,
                        });
                    }
                    Err(IngestError::Llm(LlmError::InvalidOutput { reason, raw_output })) => {
                        report.rejected.push(RejectedItem {
                            part: part_number,
                            title: None,
                            reason,
                            raw_output: Some(raw_output),
                        });
                    }
                    Err(error) => return Err(error),
                }
            }

            if let Some(progress) = &options.progress {
                let keep_going = (progress.0)(part_number, total_parts).await;
                if !keep_going {
                    report.stopped_after = Some(part_number);
                    break;
                }
            }
        }

        Ok(report)
    }
}

fn proposed_entry_from_op(changeset_id: &str, operation: &ChangeOp) -> ProposedEntry {
    let (target_path, entry_type, title, attribution) = match operation {
        ChangeOp::CreateEntity {
            entry_type,
            title,
            attribution,
            ..
        }
        | ChangeOp::CreateNote {
            entry_type,
            title,
            attribution,
            ..
        } => (
            entry_type.as_str().to_owned(),
            entry_type.as_str().to_owned(),
            title.as_str().to_owned(),
            *attribution,
        ),
        ChangeOp::UpdateEntity { target, title, .. } => (
            target.to_string(),
            "update_entity".to_owned(),
            title
                .as_ref()
                .map(|t| t.as_str().to_owned())
                .unwrap_or_else(|| target.to_string()),
            ClaimAttribution::StatedByOwner,
        ),
        ChangeOp::InsertRow { table, .. } => (
            format!("table:{table}"),
            "insert_row".to_owned(),
            format!("Insert row in `{table}`"),
            ClaimAttribution::StatedByOwner,
        ),
        ChangeOp::UpdateRow { table, row_id, .. } => (
            format!("table:{table}/{row_id}"),
            "update_row".to_owned(),
            format!("Update row `{row_id}` in `{table}`"),
            ClaimAttribution::StatedByOwner,
        ),
        ChangeOp::CreateTrigger { title, .. } => (
            "trigger".to_owned(),
            "trigger".to_owned(),
            title.as_str().to_owned(),
            ClaimAttribution::StatedByOwner,
        ),
    };
    ProposedEntry {
        inbox_path: changeset_id.to_owned(),
        target_path,
        entry_type,
        title,
        attribution,
        conflicts_with: Vec::new(),
        refines: None,
        conflict_check_pending: false,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use chrono::Utc;
    use mnemosyne_llm::{ChatModel, ModelRouter, ScriptedChatModel};
    use serde_json::json;

    use super::*;

    #[tokio::test]
    async fn ingest_source_handles_part_rejection_and_progress_stop() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(MemoryStore::open_in_memory().await.unwrap());
        store.migrate().await.unwrap();
        let raw = Arc::new(RawArchive::open(&dir.path().join("raw")).unwrap());

        // Part 1 proposes an op with a non-matching quote -> rejected, does not abort job.
        let bad_quote = json!({
            "summary": "Bad quote",
            "operations": [{
                "op": "create_note",
                "entry_type": "event",
                "title": "Unverified",
                "body": "Body",
                "attribution": "stated-by-owner",
                "quotes": ["this quote does not appear in source"]
            }]
        })
        .to_string();
        let good_note = json!({
            "summary": "Valid part",
            "operations": [{
                "op": "create_note",
                "entry_type": "event",
                "title": "Second event",
                "body": "Meeting confirmed for Friday.",
                "attribution": "stated-by-owner",
                "quotes": ["Meeting confirmed for Friday."]
            }]
        })
        .to_string();

        let chat: Arc<dyn ChatModel> = Arc::new(ScriptedChatModel::new(
            "scripted/ingest",
            [bad_quote, good_note.clone()],
        ));
        let router = ModelRouter::default().with_chat_model(LlmTask::Capture, chat, true);
        let settings = IngestSettings {
            max_part_chars: NonZeroUsize::new(45).unwrap(),
            ..IngestSettings::default()
        };
        let pipeline = IngestPipeline::new(Some(raw), router, store.clone(), settings);

        let report = pipeline
            .ingest_source(
                "owner",
                SourceInput {
                    source_kind: "note".to_owned(),
                    source_reference: "multi.md".to_owned(),
                    format: SourceFormat::Markdown,
                    payload:
                        b"First paragraph with unrelated text.\n\nMeeting confirmed for Friday."
                            .to_vec(),
                    captured_at: Utc::now(),
                },
                &IngestOptions::default(),
            )
            .await
            .unwrap();

        assert_eq!(report.parts, 2);
        assert_eq!(report.rejected.len(), 1);
        assert_eq!(report.rejected[0].part, 1);
        assert_eq!(report.changeset_ids.len(), 1);
        assert_eq!(report.proposed.len(), 1);
        assert_eq!(report.stopped_after, None);

        // Now verify stopping via `options.progress` returning `false` after part 1.
        let chat_stop: Arc<dyn ChatModel> = Arc::new(ScriptedChatModel::new(
            "scripted/stop",
            [good_note.clone(), good_note],
        ));
        let router_stop = ModelRouter::default().with_chat_model(LlmTask::Capture, chat_stop, true);
        pipeline.reconfigure(
            router_stop,
            IngestSettings {
                max_part_chars: NonZeroUsize::new(45).unwrap(),
                ..IngestSettings::default()
            },
            EntryTypeCatalog::new(seed_types()),
        );

        let seen = Arc::new(AtomicUsize::new(0));
        let seen_clone = seen.clone();
        let stop_report = pipeline
            .ingest_source(
                "owner",
                SourceInput {
                    source_kind: "note".to_owned(),
                    source_reference: "stop.md".to_owned(),
                    format: SourceFormat::Markdown,
                    payload: b"Meeting confirmed for Friday.\n\nAnother paragraph here.".to_vec(),
                    captured_at: Utc::now(),
                },
                &IngestOptions {
                    progress: Some(Progress(Arc::new(move |done, _total| {
                        seen_clone.store(done, Ordering::SeqCst);
                        Box::pin(async { false })
                    }))),
                    ..IngestOptions::default()
                },
            )
            .await
            .unwrap();

        assert_eq!(seen.load(Ordering::SeqCst), 1);
        assert_eq!(stop_report.parts, 2);
        assert_eq!(stop_report.stopped_after, Some(1));
        assert_eq!(stop_report.changeset_ids.len(), 1);
    }
}
