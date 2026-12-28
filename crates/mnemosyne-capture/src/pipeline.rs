use std::num::NonZeroUsize;
use std::sync::Arc;

use mnemosyne_llm::{ChatModel, LlmError, LlmTask};
use serde::{Deserialize, Serialize};

use crate::capture::{CaptureInput, CapturePipeline};
use crate::error::CaptureError;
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
fn default_duplicate_similarity() -> mnemosyne_core::Fraction {
    mnemosyne_core::Fraction::new(0.95).expect("in range")
}
fn default_related_similarity() -> mnemosyne_core::Fraction {
    mnemosyne_core::Fraction::new(0.75).expect("in range")
}
fn default_max_neighbors() -> usize {
    4
}
fn default_min_confidence() -> mnemosyne_core::Fraction {
    mnemosyne_core::Fraction::new(0.5).expect("in range")
}

/// `[capture]` section of the server configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CaptureSettings {
    #[serde(default = "default_max_part_chars")]
    pub max_part_chars: NonZeroUsize,
    #[serde(default = "default_max_parts")]
    pub max_parts: NonZeroUsize,
    #[serde(default = "default_max_source_bytes")]
    pub max_source_bytes: NonZeroUsize,
    #[serde(default = "default_duplicate_similarity")]
    pub duplicate_similarity: mnemosyne_core::Fraction,
    #[serde(default = "default_related_similarity")]
    pub related_similarity: mnemosyne_core::Fraction,
    #[serde(default = "default_max_neighbors")]
    pub max_neighbors: usize,
    #[serde(default = "default_min_confidence")]
    pub min_confidence: mnemosyne_core::Fraction,
}

impl Default for CaptureSettings {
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
pub struct CaptureBatchOptions {
    pub owner_names: Vec<String>,
    pub instructions: Option<String>,
    pub force: bool,
    pub start_part: usize,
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
pub struct RejectedItem {
    pub part: usize,
    pub title: Option<String>,
    pub reason: String,
    pub raw_output: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CaptureJobReport {
    pub raw_archive_hash: String,
    pub raw_already_archived: bool,
    pub parts: usize,
    pub extracted_by: Option<String>,
    #[serde(default)]
    pub changeset_ids: Vec<String>,
    #[serde(default)]
    pub operations_total: usize,
    #[serde(default)]
    pub rejected: Vec<RejectedItem>,
    #[serde(default)]
    pub warnings: Vec<String>,
    #[serde(default)]
    pub stopped_after: Option<usize>,
}

impl CapturePipeline {
    pub fn check_source(&self, source: &SourceInput) -> Result<usize, CaptureError> {
        let parts = self.source_parts(source)?;
        self.raw_archive_ref()?;
        if self.entry_types().extractable().next().is_none() {
            return Err(CaptureError::NotConfigured(
                "no entry type may be extracted; mark one as extractable".to_owned(),
            ));
        }
        let _ = self.router_snapshot().chat_for(LlmTask::Capture, false)?;
        Ok(parts.len())
    }

    pub fn source_parts(&self, source: &SourceInput) -> Result<Vec<String>, CaptureError> {
        let settings = self.settings_snapshot();
        if source.payload.len() > settings.max_source_bytes.get() {
            return Err(CaptureError::InvalidSource(format!(
                "source payload exceeds {} bytes",
                settings.max_source_bytes.get()
            )));
        }
        let normalized = normalize_payload(source.format, &source.payload)?;
        if let Some(kind) = find_secret(&normalized) {
            return Err(CaptureError::InvalidSource(format!(
                "source appears to contain {kind}; strip credentials before capturing"
            )));
        }
        let parts = split_into_parts(&normalized, settings.max_part_chars.get());
        if parts.len() > settings.max_parts.get() {
            return Err(CaptureError::InvalidSource(format!(
                "source needs {} parts; the limit is {}",
                parts.len(),
                settings.max_parts.get()
            )));
        }
        Ok(parts)
    }

    pub async fn capture_batch(
        &self,
        source: SourceInput,
        options: &CaptureBatchOptions,
    ) -> Result<CaptureJobReport, CaptureError> {
        self.capture_batch_with_partial(source, options)
            .await
            .map_err(|failure| failure.1)
    }

    /// Runs multi-part capture starting at `options.start_part`, returning any
    /// partial report accumulated before a mid-source failure so callers can resume.
    pub async fn capture_batch_with_partial(
        &self,
        source: SourceInput,
        options: &CaptureBatchOptions,
    ) -> Result<CaptureJobReport, Box<(Option<CaptureJobReport>, CaptureError)>> {
        let parts = self
            .source_parts(&source)
            .map_err(|error| Box::new((None, error)))?;
        let raw_archive = self
            .raw_archive_ref()
            .map_err(|error| Box::new((None, error)))?;
        if self.entry_types().extractable().next().is_none() {
            return Err(Box::new((
                None,
                CaptureError::NotConfigured(
                    "no entry type may be extracted; mark one as extractable".to_owned(),
                ),
            )));
        }
        let chat_model = self
            .router_snapshot()
            .chat_for(LlmTask::Capture, false)
            .map_err(|error| Box::new((None, CaptureError::from(error))))?;
        let extracted_by = Some(chat_model.describe());

        let raw_outcome = raw_archive
            .store_at(
                &source.source_kind,
                &source.source_reference,
                &source.payload,
                source.captured_at,
            )
            .map_err(|error| Box::new((None, CaptureError::from(error))))?;

        let mut report = CaptureJobReport {
            raw_archive_hash: raw_outcome.metadata.content_id.to_string(),
            raw_already_archived: raw_outcome.deduplicated,
            parts: parts.len(),
            extracted_by,
            changeset_ids: Vec::new(),
            operations_total: 0,
            rejected: Vec::new(),
            warnings: Vec::new(),
            stopped_after: None,
        };

        let total_parts = parts.len();
        for (index, part) in parts.into_iter().enumerate() {
            if index < options.start_part {
                continue;
            }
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

                match self.capture_non_empty_with_rejected(input).await {
                    Ok((maybe_cs, mut partial_rejected)) => {
                        for item in &mut partial_rejected {
                            item.part = part_number;
                        }
                        report.rejected.extend(partial_rejected);
                        if let Some(changeset) = maybe_cs {
                            report.operations_total += changeset.operations.len();
                            report.changeset_ids.push(changeset.id.as_str().to_owned());
                        }
                    }
                    Err(CaptureError::InvalidProposal(reason)) => {
                        report.rejected.push(RejectedItem {
                            part: part_number,
                            title: None,
                            reason,
                            raw_output: None,
                        });
                    }
                    Err(CaptureError::Llm(LlmError::InvalidOutput { reason, raw_output })) => {
                        report.rejected.push(RejectedItem {
                            part: part_number,
                            title: None,
                            reason,
                            raw_output: Some(raw_output),
                        });
                    }
                    Err(error) => return Err(Box::new((Some(report), error))),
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

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use chrono::Utc;
    use mnemosyne_core::{EntryTypeCatalog, seed_types};
    use mnemosyne_llm::{ChatModel, ModelRouter, ScriptedChatModel};
    use mnemosyne_store::{MemoryStore, RawArchive};
    use serde_json::json;

    use super::*;

    #[tokio::test]
    async fn capture_batch_handles_part_rejection_and_progress_stop() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(MemoryStore::open_in_memory().await.unwrap());
        store.migrate().await.unwrap();
        let raw = Arc::new(RawArchive::open(&dir.path().join("raw")).unwrap());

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
            "scripted/capture",
            [bad_quote, good_note.clone()],
        ));
        let router = ModelRouter::default().with_chat_model(LlmTask::Capture, chat, true);
        let settings = CaptureSettings {
            max_part_chars: NonZeroUsize::new(45).unwrap(),
            ..CaptureSettings::default()
        };
        let pipeline = CapturePipeline::new(
            Some(raw),
            router,
            store.clone(),
            settings,
            EntryTypeCatalog::new(seed_types()),
        );

        let report = pipeline
            .capture_batch(
                SourceInput {
                    source_kind: "note".to_owned(),
                    source_reference: "multi.md".to_owned(),
                    format: SourceFormat::Markdown,
                    payload:
                        b"First paragraph with unrelated text.\n\nMeeting confirmed for Friday."
                            .to_vec(),
                    captured_at: Utc::now(),
                },
                &CaptureBatchOptions::default(),
            )
            .await
            .unwrap();

        assert_eq!(report.parts, 2);
        assert_eq!(report.rejected.len(), 1);
        assert_eq!(report.rejected[0].part, 1);
        assert_eq!(report.changeset_ids.len(), 1);
        assert_eq!(report.operations_total, 1);
        assert_eq!(report.stopped_after, None);

        let chat_stop: Arc<dyn ChatModel> = Arc::new(ScriptedChatModel::new(
            "scripted/stop",
            [good_note.clone(), good_note],
        ));
        let router_stop = ModelRouter::default().with_chat_model(LlmTask::Capture, chat_stop, true);
        pipeline.reconfigure(
            router_stop,
            CaptureSettings {
                max_part_chars: NonZeroUsize::new(45).unwrap(),
                ..CaptureSettings::default()
            },
            EntryTypeCatalog::new(seed_types()),
        );

        let seen = Arc::new(AtomicUsize::new(0));
        let seen_clone = seen.clone();
        let stop_report = pipeline
            .capture_batch(
                SourceInput {
                    source_kind: "note".to_owned(),
                    source_reference: "stop.md".to_owned(),
                    format: SourceFormat::Markdown,
                    payload: b"Meeting confirmed for Friday.\n\nAnother paragraph here.".to_vec(),
                    captured_at: Utc::now(),
                },
                &CaptureBatchOptions {
                    progress: Some(Progress(Arc::new(move |done, _total| {
                        seen_clone.store(done, Ordering::SeqCst);
                        Box::pin(async { false })
                    }))),
                    ..CaptureBatchOptions::default()
                },
            )
            .await
            .unwrap();

        assert_eq!(seen.load(Ordering::SeqCst), 1);
        assert_eq!(stop_report.parts, 2);
        assert_eq!(stop_report.stopped_after, Some(1));
        assert_eq!(stop_report.changeset_ids.len(), 1);
    }

    #[tokio::test]
    async fn capture_batch_resumes_from_start_part_and_returns_partial_report_on_error() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(MemoryStore::open_in_memory().await.unwrap());
        store.migrate().await.unwrap();
        let raw = Arc::new(RawArchive::open(&dir.path().join("raw")).unwrap());

        let part1_note = json!({
            "summary": "Part 1",
            "operations": [{
                "op": "create_note",
                "entry_type": "event",
                "title": "First event",
                "body": "First paragraph event happened.",
                "attribution": "stated-by-owner",
                "quotes": ["First paragraph event happened."]
            }]
        })
        .to_string();
        let part2_note = json!({
            "summary": "Part 2",
            "operations": [{
                "op": "create_note",
                "entry_type": "event",
                "title": "Second event",
                "body": "Second paragraph event happened.",
                "attribution": "stated-by-owner",
                "quotes": ["Second paragraph event happened."]
            }]
        })
        .to_string();

        let chat = Arc::new(ScriptedChatModel::new("scripted/partial", [part1_note]));
        let router = ModelRouter::default().with_chat_model(LlmTask::Capture, chat.clone(), true);
        let settings = CaptureSettings {
            max_part_chars: NonZeroUsize::new(45).unwrap(),
            ..CaptureSettings::default()
        };
        let pipeline = CapturePipeline::new(
            Some(raw),
            router,
            store.clone(),
            settings,
            EntryTypeCatalog::new(seed_types()),
        );

        let source = SourceInput {
            source_kind: "note".to_owned(),
            source_reference: "resume.md".to_owned(),
            format: SourceFormat::Markdown,
            payload: b"First paragraph event happened.\n\nSecond paragraph event happened."
                .to_vec(),
            captured_at: Utc::now(),
        };

        let err = pipeline
            .capture_batch_with_partial(source.clone(), &CaptureBatchOptions::default())
            .await
            .unwrap_err();
        let partial = err.0.expect("partial report returned");
        assert_eq!(partial.parts, 2);
        assert_eq!(partial.changeset_ids.len(), 1);
        assert_eq!(partial.operations_total, 1);

        chat.push_answer(part2_note);
        let seen_parts = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen_clone = seen_parts.clone();
        let resumed = pipeline
            .capture_batch(
                source,
                &CaptureBatchOptions {
                    start_part: 1,
                    progress: Some(Progress(Arc::new(move |done, total| {
                        seen_clone.lock().unwrap().push((done, total));
                        Box::pin(async { true })
                    }))),
                    ..CaptureBatchOptions::default()
                },
            )
            .await
            .unwrap();

        assert_eq!(resumed.parts, 2);
        assert_eq!(resumed.changeset_ids.len(), 1);
        assert_eq!(*seen_parts.lock().unwrap(), vec![(2, 2)]);
        assert_eq!(
            chat.requests().len(),
            3,
            "part 1 must not be re-sent on resume"
        );
    }

    #[tokio::test]
    async fn capture_batch_keeps_valid_ops_and_records_malformed_ops_as_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(MemoryStore::open_in_memory().await.unwrap());
        store.migrate().await.unwrap();
        let raw = Arc::new(RawArchive::open(&dir.path().join("raw")).unwrap());

        let mixed = json!({
            "summary": "Mixed part",
            "operations": [
                {
                    "op": "create_note",
                    "entry_type": "event",
                    "title": "Valid event",
                    "body": "Meeting confirmed for Friday.",
                    "attribution": "stated-by-owner",
                    "quotes": ["Meeting confirmed for Friday."]
                },
                {
                    "op": "create_note",
                    "title": "Malformed op",
                    "body": "Missing entry_type",
                    "quotes": ["Meeting confirmed for Friday."]
                }
            ]
        })
        .to_string();

        let chat: Arc<dyn ChatModel> = Arc::new(ScriptedChatModel::new("scripted/mixed", [mixed]));
        let router = ModelRouter::default().with_chat_model(LlmTask::Capture, chat, true);
        let pipeline = CapturePipeline::new(
            Some(raw),
            router,
            store,
            CaptureSettings::default(),
            EntryTypeCatalog::new(seed_types()),
        );

        let report = pipeline
            .capture_batch(
                SourceInput {
                    source_kind: "note".to_owned(),
                    source_reference: "mixed.md".to_owned(),
                    format: SourceFormat::Markdown,
                    payload: b"Meeting confirmed for Friday.".to_vec(),
                    captured_at: Utc::now(),
                },
                &CaptureBatchOptions::default(),
            )
            .await
            .unwrap();

        assert_eq!(report.changeset_ids.len(), 1);
        assert_eq!(report.operations_total, 1);
        assert_eq!(report.rejected.len(), 1);
        assert_eq!(report.rejected[0].part, 1);
        assert_eq!(report.rejected[0].title.as_deref(), Some("Malformed op"));
        assert!(report.rejected[0].reason.contains("entry_type"));
    }
}
