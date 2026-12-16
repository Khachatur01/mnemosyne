use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex, RwLock};

use chrono::Utc;
use mnemosyne_core::{ClaimAttribution, EntryTypeCatalog, Fraction, SpaceId, seed_types};
use mnemosyne_index::{IndexStorage, SearchQuery};
use mnemosyne_llm::prompts::{
    ExtractableType, ExtractionContext, OfferedEntry, ProposalRelation, conflict_request,
    extraction_request, parse_conflict_verdict, parse_extraction,
};
use mnemosyne_llm::{ChatModel, LlmError, ModelRouter};
use mnemosyne_okf::Document;
use mnemosyne_store::{BatchOperation, EntryPath, RawArchive, SpaceRepository, StoreError};
use serde::{Deserialize, Serialize};
use serde_yaml_ng::Value as YamlValue;

use crate::error::IngestError;
use crate::inbox::{allocate_inbox_path, keys, resolve_target_path};
use crate::normalize::{normalize_for_matching, normalize_payload, split_into_parts};
use crate::proposal::{
    ExtractionProvenance, Proposal, document_content_hash, proposal_from_extracted,
};
use crate::secrets::find_secret;
use crate::source::SourceInput;

/// Lexical score above which an entry is offered to the conflict judge when
/// no embedder is configured (raw BM25 of about 4).
const LEXICAL_NEIGHBOR_THRESHOLD: f64 = 0.5;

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
    /// Longest text sent to the model in one extraction call.
    #[serde(default = "default_max_part_chars")]
    pub max_part_chars: NonZeroUsize,
    /// Sources needing more parts than this are refused.
    #[serde(default = "default_max_parts")]
    pub max_parts: NonZeroUsize,
    #[serde(default = "default_max_source_bytes")]
    pub max_source_bytes: NonZeroUsize,
    /// Cosine similarity at or above which a same-type entry is a duplicate.
    #[serde(default = "default_duplicate_similarity")]
    pub duplicate_similarity: Fraction,
    /// Cosine similarity at or above which an entry goes to the conflict judge.
    #[serde(default = "default_related_similarity")]
    pub related_similarity: Fraction,
    /// Most existing entries offered to the conflict judge per proposal.
    #[serde(default = "default_max_neighbors")]
    pub max_neighbors: usize,
    /// Extracted items the model is less sure of are dropped.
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

/// The space a batch of proposals goes to.
pub struct SpaceTarget<'a> {
    pub space_id: &'a SpaceId,
    pub repository: &'a SpaceRepository,
    /// Private spaces use only the `private_chat` and `private_embed` routes.
    pub private: bool,
}

#[derive(Debug, Clone, Default)]
pub struct IngestOptions {
    /// Names the owner goes by in the source, to attribute statements.
    pub owner_names: Vec<String>,
    /// Extract again even if entries already cite this raw payload.
    pub force: bool,
    /// Told before each part how many are done; answering `false` stops the
    /// ingest there, keeping what earlier parts proposed (`stopped_after`).
    pub progress: Option<Progress>,
}

/// What a progress hook answers: whether to go on.
pub type ProgressAnswer = std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send>>;

/// A progress hook: `(parts_done, parts_total)` in, whether to go on out.
#[derive(Clone)]
pub struct Progress(pub std::sync::Arc<dyn Fn(usize, usize) -> ProgressAnswer + Send + Sync>);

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
    /// The conflict judge will look at it after it was written.
    #[serde(default)]
    pub conflict_check_pending: bool,
}

/// When the conflict judge looks at new proposals: before they are written
/// (ingest, already in the background), or after, so a person writing an
/// entry does not wait for the model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictCheck {
    Now,
    Later,
}

/// What a later conflict check found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckedRelation {
    Unrelated,
    Contradicts(String),
    /// Adds to, or repeats, an existing entry: a candidate for `merge`.
    Refines(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DuplicateReason {
    /// Same type, title and body (ignoring case and spacing).
    ExactMatch,
    /// Embedding similarity above `duplicate_similarity`.
    SimilarEntry,
    /// The conflict judge found it says nothing new.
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
    /// 1-based part of the source the item came from.
    pub part: usize,
    pub title: Option<String>,
    pub reason: String,
    /// The model's answer, when the whole answer was unusable.
    pub raw_output: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ProposalBatchReport {
    pub proposed: Vec<ProposedEntry>,
    pub duplicates: Vec<DuplicateEntry>,
    /// Problems that did not stop the batch, such as a failed conflict check.
    pub warnings: Vec<String>,
    pub commit: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IngestReport {
    pub raw_content_id: String,
    /// The identical payload was archived before.
    pub raw_already_archived: bool,
    /// Entries already cite this payload, so extraction was skipped.
    pub already_ingested: bool,
    pub parts: usize,
    pub extracted_by: Option<String>,
    pub proposed: Vec<ProposedEntry>,
    pub duplicates: Vec<DuplicateEntry>,
    pub rejected: Vec<RejectedItem>,
    pub warnings: Vec<String>,
    /// One inbox commit per part that proposed something new.
    #[serde(default)]
    pub commits: Vec<String>,
    /// Set when the job was stopped before its last part: how many parts were
    /// read. What they proposed stays in the inbox.
    #[serde(default)]
    pub stopped_after: Option<usize>,
}

/// normalize → archive raw → extract with source quotes → dedupe (hash, then
/// embeddings) → conflict check → one inbox commit per source.
pub struct IngestPipeline {
    raw_archive: Option<Arc<RawArchive>>,
    router: RwLock<ModelRouter>,
    index: Arc<dyn IndexStorage>,
    settings: RwLock<IngestSettings>,
    entry_types: RwLock<EntryTypeCatalog>,
    space_locks: Mutex<BTreeMap<SpaceId, Arc<tokio::sync::Mutex<()>>>>,
}

struct Neighbor {
    path: EntryPath,
    similarity: Option<f64>,
}

impl IngestPipeline {
    pub fn new(
        raw_archive: Option<Arc<RawArchive>>,
        router: ModelRouter,
        index: Arc<dyn IndexStorage>,
        settings: IngestSettings,
    ) -> Self {
        Self {
            raw_archive,
            router: RwLock::new(router),
            index,
            settings: RwLock::new(settings),
            entry_types: RwLock::new(EntryTypeCatalog::new(seed_types())),
            space_locks: Mutex::new(BTreeMap::new()),
        }
    }

    /// The models in force; a clone, so a reconfiguration mid-request is harmless.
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

    /// Swaps models, thresholds and entry types; per-space write locks stay
    /// as they are.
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

    /// Embeds one text with the embedding model of a private or an ordinary
    /// space, if one is routed.
    pub async fn embed(&self, private: bool, text: &str) -> Result<Option<Vec<f32>>, IngestError> {
        let Some(embedder) = self.router().embedder(private) else {
            return Ok(None);
        };
        let mut vectors = embedder.embed_batch(&[text.to_owned()]).await?;
        Ok(vectors.pop())
    }

    /// Serializes writers per space, so concurrent batches never pick the same
    /// inbox path or miss each other's duplicates.
    pub fn space_lock(&self, space_id: &SpaceId) -> Arc<tokio::sync::Mutex<()>> {
        self.space_locks
            .lock()
            .expect("space lock map poisoned")
            .entry(space_id.clone())
            .or_default()
            .clone()
    }

    /// Checks a source as `ingest_source` would, without a model: size,
    /// text, secrets, number of parts, an archive, extractable types and a
    /// routed model. Returns the number of parts. Lets a queue refuse a
    /// source at once instead of failing it later.
    pub fn check_source(&self, private: bool, source: &SourceInput) -> Result<usize, IngestError> {
        let parts = self.source_parts(source)?;
        self.raw_archive.as_ref().ok_or_else(|| {
            IngestError::NotConfigured("`raw_archive_path` is not set".to_owned())
        })?;
        if self.entry_types().extractable().next().is_none() {
            return Err(IngestError::NotConfigured(
                "no entry type may be extracted; mark one as extractable".to_owned(),
            ));
        }
        self.router().chat_model(private)?;
        Ok(parts.len())
    }

    /// The source's text split into parts, after the checks every source
    /// must pass.
    fn source_parts(&self, source: &SourceInput) -> Result<Vec<String>, IngestError> {
        if source.payload.len() > self.settings().max_source_bytes.get() {
            return Err(IngestError::InvalidSource(format!(
                "source is {} bytes; the limit is {}",
                source.payload.len(),
                self.settings().max_source_bytes.get()
            )));
        }
        let text = normalize_payload(source.format, &source.payload)?;
        if text.trim().is_empty() {
            return Err(IngestError::InvalidSource("source has no text".to_owned()));
        }
        if let Some(kind) = find_secret(&text) {
            return Err(IngestError::InvalidSource(format!(
                "source contains what looks like a {kind}; remove it before ingesting"
            )));
        }
        let parts = split_into_parts(&text, self.settings().max_part_chars.get());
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
        target: &SpaceTarget<'_>,
        author: &str,
        source: SourceInput,
        options: &IngestOptions,
    ) -> Result<IngestReport, IngestError> {
        let parts = self.source_parts(&source)?;
        let archive = self.raw_archive.as_ref().ok_or_else(|| {
            IngestError::NotConfigured("`raw_archive_path` is not set".to_owned())
        })?;
        if self.entry_types().extractable().next().is_none() {
            return Err(IngestError::NotConfigured(
                "no entry type may be extracted; mark one as extractable".to_owned(),
            ));
        }
        let model = self.router().chat_model(target.private)?;

        let stored = archive.store_at(
            &source.source_kind,
            &source.source_reference,
            &source.payload,
            source.captured_at,
        )?;
        let raw_source = format!("raw:{}", stored.metadata.content_id);
        let mut report = IngestReport {
            raw_content_id: stored.metadata.content_id.to_string(),
            raw_already_archived: stored.deduplicated,
            already_ingested: false,
            parts: parts.len(),
            extracted_by: None,
            proposed: Vec::new(),
            duplicates: Vec::new(),
            rejected: Vec::new(),
            warnings: Vec::new(),
            commits: Vec::new(),
            stopped_after: None,
        };
        if !options.force && space_cites_source(target.repository, &raw_source)? {
            report.already_ingested = true;
            return Ok(report);
        }

        let source_label = source.source_label();
        let sources = vec![raw_source, source_label.clone()];
        let catalog = self.entry_types();
        let extractable: Vec<ExtractableType<'_>> = catalog
            .extractable()
            .map(|definition| ExtractableType {
                name: definition.name.as_str(),
                description: definition.description.as_str(),
                due_dates: definition.due_dates,
            })
            .collect();
        let allowed_types: Vec<&str> = extractable
            .iter()
            .map(|entry_type| entry_type.name)
            .collect();
        let dated_types: Vec<&str> = extractable
            .iter()
            .filter(|entry_type| entry_type.due_dates)
            .map(|entry_type| entry_type.name)
            .collect();
        // Each part's proposals are committed before the next part is read:
        // they reach the inbox while the job runs, survive a stop, and later
        // parts are checked against them for duplicates.
        for (part_index, part_text) in parts.iter().enumerate() {
            if let Some(progress) = &options.progress
                && !(progress.0)(part_index, parts.len()).await
            {
                report.stopped_after = Some(part_index);
                break;
            }
            let request = extraction_request(&ExtractionContext {
                entry_types: &extractable,
                owner_names: &options.owner_names,
                source_label: &source_label,
                captured_on: source.captured_at.date_naive(),
                part_number: part_index + 1,
                part_count: parts.len(),
                text: part_text,
            });
            let response = model.complete(&request).await?;
            let extracted_by = format!("{}/{}", response.provider, response.model);
            report.extracted_by = Some(extracted_by.clone());
            let items = match parse_extraction(&response.text) {
                Ok(items) => items,
                Err(LlmError::InvalidOutput { reason, raw_output }) => {
                    report.rejected.push(RejectedItem {
                        part: part_index + 1,
                        title: None,
                        reason,
                        raw_output: Some(raw_output.chars().take(2_000).collect()),
                    });
                    continue;
                }
                Err(other) => return Err(other.into()),
            };
            let provenance = ExtractionProvenance {
                part_text,
                owner_names: &options.owner_names,
                sources: &sources,
                extracted_by: &extracted_by,
                min_confidence: self.settings().min_confidence.get(),
                entry_types: &allowed_types,
                dated_types: &dated_types,
            };
            // A looping model repeats itself; one copy of each item is enough.
            let mut proposals = Vec::new();
            let mut seen_items = BTreeSet::new();
            let mut repeats = 0;
            for item in items {
                let item_key = (
                    normalize_for_matching(&item.entry_type),
                    normalize_for_matching(&item.title),
                );
                if !seen_items.insert(item_key) {
                    repeats += 1;
                    continue;
                }
                let title = item.title.clone();
                match proposal_from_extracted(item, &provenance) {
                    Ok(proposal) => proposals.push(proposal),
                    Err(reason) => report.rejected.push(RejectedItem {
                        part: part_index + 1,
                        title: Some(title),
                        reason,
                        raw_output: None,
                    }),
                }
            }
            if repeats > 0 {
                report.warnings.push(format!(
                    "part {}: the model repeated {repeats} item(s); each was kept once",
                    part_index + 1
                ));
            }

            let commit_message = format!(
                "Ingest {source_label} (part {}/{}): {} proposal(s) by {author}",
                part_index + 1,
                parts.len(),
                proposals.len()
            );
            let batch = self
                .propose_batch(
                    target,
                    author,
                    proposals,
                    &commit_message,
                    ConflictCheck::Now,
                )
                .await?;
            report.proposed.extend(batch.proposed);
            report.duplicates.extend(batch.duplicates);
            report.warnings.extend(batch.warnings);
            report.commits.extend(batch.commit);
        }
        Ok(report)
    }

    /// Dedupes and conflict-checks proposals, then writes the survivors to
    /// the inbox in a single commit and indexes them.
    pub async fn propose_batch(
        &self,
        target: &SpaceTarget<'_>,
        author: &str,
        proposals: Vec<Proposal>,
        commit_message: &str,
        conflict_check: ConflictCheck,
    ) -> Result<ProposalBatchReport, IngestError> {
        let mut report = ProposalBatchReport::default();
        if proposals.is_empty() {
            return Ok(report);
        }
        let space_lock = self.space_lock(target.space_id);
        let _guard = space_lock.lock().await;

        let existing: BTreeMap<EntryPath, Document> =
            target.repository.read_all_entries()?.into_iter().collect();
        let mut known_hashes: BTreeMap<String, EntryPath> = existing
            .iter()
            .map(|(path, document)| (document_content_hash(document), path.clone()))
            .collect();
        let judge = self.router().chat_model(target.private).ok();

        let mut reserved_paths = BTreeSet::new();
        let mut operations = Vec::new();
        let mut written = Vec::new();
        for mut proposal in proposals {
            proposal.normalize_and_check()?;
            let content_hash = proposal.content_hash();
            if let Some(existing_path) = known_hashes.get(&content_hash) {
                report.duplicates.push(DuplicateEntry {
                    entry_type: proposal.entry_type,
                    title: proposal.title,
                    existing_path: existing_path.to_string(),
                    reason: DuplicateReason::ExactMatch,
                    similarity: None,
                });
                continue;
            }

            // Without a vector the proposal still gets exact and lexical checks.
            let embedding = match self
                .embed(target.private, &proposal.embedding_input())
                .await
            {
                Ok(embedding) => embedding,
                Err(error) => {
                    report.warnings.push(format!(
                        "embedding skipped for `{}`: {error}",
                        proposal.title
                    ));
                    None
                }
            };
            let neighbors = self
                .neighbors(target.space_id, &proposal.title, embedding.as_deref())
                .await?;
            let same_type_match = neighbors.iter().find(|neighbor| {
                neighbor.similarity.is_some_and(|similarity| {
                    similarity >= self.settings().duplicate_similarity.get()
                }) && existing
                    .get(&neighbor.path)
                    .is_some_and(|document| document.frontmatter.entry_type == proposal.entry_type)
            });
            if let Some(neighbor) = same_type_match {
                report.duplicates.push(DuplicateEntry {
                    entry_type: proposal.entry_type,
                    title: proposal.title,
                    existing_path: neighbor.path.to_string(),
                    reason: DuplicateReason::SimilarEntry,
                    similarity: neighbor.similarity,
                });
                continue;
            }

            let mut conflicts_with = Vec::new();
            let mut refines = None;
            let mut check_pending = false;
            let offered: Vec<(&EntryPath, &Document)> = neighbors
                .iter()
                .filter_map(|neighbor| {
                    existing.get_key_value(&neighbor.path).filter(|_| {
                        neighbor.similarity.is_none_or(|similarity| {
                            similarity >= self.settings().related_similarity.get()
                        })
                    })
                })
                .take(self.settings().max_neighbors)
                .collect();
            if let (Some(_), false) = (&judge, offered.is_empty())
                && conflict_check == ConflictCheck::Later
            {
                check_pending = true;
            } else if let (Some(judge), false) = (&judge, offered.is_empty()) {
                match judge_proposal(judge.as_ref(), &proposal.offered(), &offered).await {
                    Ok((ProposalRelation::Duplicate, Some(path))) => {
                        report.duplicates.push(DuplicateEntry {
                            entry_type: proposal.entry_type,
                            title: proposal.title,
                            existing_path: path.to_string(),
                            reason: DuplicateReason::JudgedDuplicate,
                            similarity: None,
                        });
                        continue;
                    }
                    Ok((ProposalRelation::Contradicts, Some(path))) => {
                        conflicts_with.push(path.to_string());
                    }
                    Ok((ProposalRelation::Refines, Some(path))) => {
                        refines = Some(path.to_string());
                    }
                    Ok(_) => {}
                    Err(error) => report.warnings.push(format!(
                        "conflict check skipped for `{}`: {error}",
                        proposal.title
                    )),
                }
            }

            let target_path = resolve_target_path(
                self.entry_types().folder_for(&proposal.entry_type),
                &proposal.title,
                proposal.target_path.as_deref(),
            )?;
            let inbox_path = allocate_inbox_path(target.repository, &target_path, &reserved_paths)?;
            reserved_paths.insert(inbox_path.clone());

            let mut document = proposal.to_inbox_document(author, target_path.as_str());
            if !conflicts_with.is_empty() {
                document.frontmatter.extra.insert(
                    keys::CONFLICTS_WITH.to_owned(),
                    YamlValue::Sequence(
                        conflicts_with
                            .iter()
                            .map(|path| YamlValue::String(path.clone()))
                            .collect(),
                    ),
                );
            }
            if let Some(refined_path) = &refines {
                document.frontmatter.extra.insert(
                    keys::REFINES.to_owned(),
                    YamlValue::String(refined_path.clone()),
                );
            }
            if check_pending {
                document.frontmatter.extra.insert(
                    keys::CONFLICT_CHECK.to_owned(),
                    YamlValue::String("pending".to_owned()),
                );
            }

            known_hashes.insert(content_hash, inbox_path.clone());
            report.proposed.push(ProposedEntry {
                inbox_path: inbox_path.to_string(),
                target_path: target_path.to_string(),
                entry_type: proposal.entry_type.clone(),
                title: proposal.title.clone(),
                attribution: proposal.attribution,
                conflicts_with,
                refines,
                conflict_check_pending: check_pending,
            });
            operations.push(BatchOperation::Write {
                path: inbox_path.clone(),
                document: document.clone(),
            });
            written.push((inbox_path, document, embedding));
        }

        if let Some(commit_id) = target.repository.apply_batch(&operations, commit_message)? {
            report.commit = Some(commit_id.to_string());
        }
        for (path, document, embedding) in &written {
            self.index
                .index_entry(target.space_id, path, document, embedding.as_deref())
                .await?;
        }
        Ok(report)
    }

    /// Runs the conflict judge on an inbox proposal written with
    /// [`ConflictCheck::Later`], records what it found and clears the
    /// pending mark in one commit. Returns `None` when there is nothing to
    /// do: the proposal was reviewed, moved or checked already. A judged
    /// duplicate is recorded as `refines`, so review can merge it.
    pub async fn check_conflicts(
        &self,
        target: &SpaceTarget<'_>,
        inbox_path: &EntryPath,
    ) -> Result<Option<CheckedRelation>, IngestError> {
        // The judge can take minutes on slow hardware, so the space is not
        // held while it thinks: read under the lock, judge without it, and
        // write only if the proposal still waits for its check.
        let space_lock = self.space_lock(target.space_id);
        let mut existing: BTreeMap<EntryPath, Document> = {
            let _guard = space_lock.lock().await;
            target.repository.read_all_entries()?.into_iter().collect()
        };
        let Some(pending) = existing.remove(inbox_path) else {
            return Ok(None);
        };
        if !pending.frontmatter.extra.contains_key(keys::CONFLICT_CHECK) {
            return Ok(None);
        }
        let title = pending.frontmatter.title.clone().unwrap_or_default();
        let embedding = self
            .embed(target.private, &format!("{title}\n\n{}", pending.body))
            .await
            .ok()
            .flatten();
        let neighbors = self
            .neighbors(target.space_id, &title, embedding.as_deref())
            .await?;
        let offered: Vec<(&EntryPath, &Document)> = neighbors
            .iter()
            .filter_map(|neighbor| {
                existing.get_key_value(&neighbor.path).filter(|_| {
                    neighbor.similarity.is_none_or(|similarity| {
                        similarity >= self.settings().related_similarity.get()
                    })
                })
            })
            .take(self.settings().max_neighbors)
            .collect();
        let relation = match (self.router().chat_model(target.private), offered.is_empty()) {
            (Ok(judge), false) => {
                let proposal = OfferedEntry {
                    entry_type: &pending.frontmatter.entry_type,
                    title: &title,
                    body: &pending.body,
                };
                match judge_proposal(judge.as_ref(), &proposal, &offered).await? {
                    (ProposalRelation::Contradicts, Some(path)) => {
                        CheckedRelation::Contradicts(path.to_string())
                    }
                    (ProposalRelation::Duplicate | ProposalRelation::Refines, Some(path)) => {
                        CheckedRelation::Refines(path.to_string())
                    }
                    _ => CheckedRelation::Unrelated,
                }
            }
            // No model any more, or nothing close: nothing to record.
            _ => CheckedRelation::Unrelated,
        };

        let _guard = space_lock.lock().await;
        // Reviewed, moved or checked while the judge was thinking.
        let mut document = match target.repository.read(inbox_path) {
            Ok(document) => document,
            Err(StoreError::NotFound(_)) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        if document
            .frontmatter
            .extra
            .remove(keys::CONFLICT_CHECK)
            .is_none()
        {
            return Ok(None);
        }
        let extra = &mut document.frontmatter.extra;
        let summary = match &relation {
            CheckedRelation::Unrelated => "nothing related".to_owned(),
            CheckedRelation::Contradicts(path) => {
                extra.insert(
                    keys::CONFLICTS_WITH.to_owned(),
                    YamlValue::Sequence(vec![YamlValue::String(path.clone())]),
                );
                format!("contradicts `{path}`")
            }
            CheckedRelation::Refines(path) => {
                extra.insert(keys::REFINES.to_owned(), YamlValue::String(path.clone()));
                format!("adds to `{path}`")
            }
        };
        target.repository.write(
            inbox_path,
            &document,
            &format!("Conflict check for `{inbox_path}`: {summary}"),
        )?;
        self.index
            .index_entry(target.space_id, inbox_path, &document, embedding.as_deref())
            .await?;
        Ok(Some(relation))
    }

    /// Existing entries closest to the proposal: by embedding when available,
    /// otherwise by strong lexical overlap with the title.
    async fn neighbors(
        &self,
        space_id: &SpaceId,
        title: &str,
        embedding: Option<&[f32]>,
    ) -> Result<Vec<Neighbor>, IngestError> {
        let mut query = SearchQuery::new(vec![space_id.clone()], "", Utc::now().date_naive());
        query.include_inbox = true;
        query.limit = self.settings().max_neighbors.max(1) * 3;
        match embedding {
            Some(vector) => query.query_embedding = Some(vector.to_vec()),
            None => query.text = title.to_owned(),
        }
        let hits = self.index.search(&query).await?;
        let mut neighbors: Vec<Neighbor> = match embedding {
            Some(_) => hits
                .into_iter()
                .filter_map(|hit| {
                    hit.breakdown.vector_similarity.map(|similarity| Neighbor {
                        path: hit.path,
                        similarity: Some(similarity),
                    })
                })
                .collect(),
            None => hits
                .into_iter()
                .filter(|hit| hit.breakdown.normalized_lexical >= LEXICAL_NEIGHBOR_THRESHOLD)
                .map(|hit| Neighbor {
                    path: hit.path,
                    similarity: None,
                })
                .collect(),
        };
        neighbors.sort_by(|left, right| {
            right
                .similarity
                .unwrap_or(0.0)
                .total_cmp(&left.similarity.unwrap_or(0.0))
        });
        Ok(neighbors)
    }
}

async fn judge_proposal<'a>(
    judge: &dyn ChatModel,
    proposal: &OfferedEntry<'_>,
    offered: &[(&'a EntryPath, &'a Document)],
) -> Result<(ProposalRelation, Option<&'a EntryPath>), LlmError> {
    let offered_entries: Vec<OfferedEntry<'_>> = offered
        .iter()
        .map(|(path, document)| OfferedEntry {
            entry_type: &document.frontmatter.entry_type,
            title: document
                .frontmatter
                .title
                .as_deref()
                .unwrap_or(path.as_str()),
            body: &document.body,
        })
        .collect();
    let request = conflict_request(proposal, &offered_entries);
    let response = judge.complete(&request).await?;
    let verdict = parse_conflict_verdict(&response.text, offered.len())?;
    let path = verdict.entry_index.map(|index| offered[index].0);
    Ok((verdict.relation, path))
}

fn space_cites_source(repository: &SpaceRepository, source: &str) -> Result<bool, IngestError> {
    Ok(repository.read_all_entries()?.iter().any(|(_, document)| {
        document
            .frontmatter
            .sources
            .iter()
            .any(|cited| cited == source)
    }))
}
