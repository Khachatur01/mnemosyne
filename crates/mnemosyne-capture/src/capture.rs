//! Channel-agnostic Capture Pipeline: raw archive -> secret scan ->
//! schema catalog -> nonce-fenced LLM routing -> deterministic entity
//! resolution & table validation -> atomic `ChangeSet`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, RwLock};

use chrono::{DateTime, NaiveDate, Utc};
use mnemosyne_core::{
    AttachmentRef, ChangeOp, ChangeSet, ChangeSetId, ChangeSetStatus, ClaimAttribution,
    ClarificationAnswer, ClarificationKind, ClarificationOption, ClarificationQuestion,
    ClarificationResponse, ColumnName, DeliveryMode, EntityAlias, EntityTarget, EntryId,
    EntryTypeCatalog, EntryTypeName, FieldName, Line, LinkedRowTarget, RowTarget, TableSlug,
    TempRef, normalize_alias,
};
use mnemosyne_llm::capture::{
    CaptureCandidateOp, CaptureContext, CaptureEntityMention, CaptureEntityType, CaptureTable,
    CaptureTableColumn, capture_request, parse_capture_routing,
};
use mnemosyne_llm::{ChatModel, EmbeddingModel, LlmTask, ModelRouter};
use mnemosyne_okf::rewrite_links;
use mnemosyne_store::{
    EntityCandidate, MemoryStore, RawArchive, ResolveEntityOutcome, new_changeset_id,
};
use mnemosyne_tables::{CellValue, ColumnType, TableReviewPolicy, TableSchema};
use serde_json::Value;

use crate::error::CaptureError;
use crate::normalize::{normalize_for_matching, normalize_payload, split_into_parts};
use crate::pipeline::{CaptureSettings, RejectedItem};
use crate::secrets::find_secret;
use crate::source::SourceFormat;

type DeclaredTempRefs = (
    BTreeMap<TempRef, (EntryTypeName, String)>,
    BTreeMap<TempRef, TableSlug>,
);

#[derive(Debug, Clone)]
enum BundleEntityRef {
    Target(EntityTarget),
    OpIndex(usize),
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum ClarificationKey {
    Ambiguous(String, Vec<EntryId>),
    NewEntity(String, Option<String>),
}

const MAX_QUOTES: usize = 5;
const MAX_QUOTE_CHARS: usize = 1_000;
const OWNER_DIRECT_SOURCES: [&str; 8] = [
    "owner", "direct", "cli", "web", "telegram", "mcp", "voice", "manual",
];

pub fn is_owner_direct_source(source_kind: &str) -> bool {
    let normalized = source_kind.trim().to_ascii_lowercase();
    OWNER_DIRECT_SOURCES.contains(&normalized.as_str())
}

#[derive(Debug, Clone)]
pub struct CaptureInput {
    pub source_kind: String,
    pub source_reference: String,
    pub format: SourceFormat,
    pub payload: Vec<u8>,
    pub attachment_refs: Vec<AttachmentRef>,
    pub captured_at: DateTime<Utc>,
    pub owner_names: Vec<String>,
    pub instructions: Option<String>,
    pub sensitive: bool,
    /// Optional hint overriding table auto-apply eligibility (`Some(false)`
    /// forces `PendingReview` even for owner-direct sources on `auto_apply`
    /// tables, e.g. for bulk background ingest).
    pub auto_apply_hint: Option<bool>,
}

pub struct CapturePipeline {
    raw_archive: Option<Arc<RawArchive>>,
    router: RwLock<ModelRouter>,
    memory: Arc<MemoryStore>,
    settings: RwLock<CaptureSettings>,
    entry_types: RwLock<EntryTypeCatalog>,
}

impl CapturePipeline {
    pub fn new(
        raw_archive: Option<Arc<RawArchive>>,
        router: ModelRouter,
        memory: Arc<MemoryStore>,
        settings: CaptureSettings,
        entry_types: EntryTypeCatalog,
    ) -> Self {
        Self {
            raw_archive,
            router: RwLock::new(router),
            memory,
            settings: RwLock::new(settings),
            entry_types: RwLock::new(entry_types),
        }
    }

    pub fn reconfigure(
        &self,
        router: ModelRouter,
        settings: CaptureSettings,
        entry_types: EntryTypeCatalog,
    ) {
        *self.router.write().expect("router lock poisoned") = router;
        *self.settings.write().expect("settings lock poisoned") = settings;
        *self.entry_types.write().expect("entry type lock poisoned") = entry_types;
    }

    pub(crate) fn router_snapshot(&self) -> ModelRouter {
        self.router.read().expect("router lock poisoned").clone()
    }

    pub(crate) fn settings_snapshot(&self) -> CaptureSettings {
        self.settings
            .read()
            .expect("settings lock poisoned")
            .clone()
    }

    pub(crate) fn entry_types(&self) -> EntryTypeCatalog {
        self.entry_types
            .read()
            .expect("entry type lock poisoned")
            .clone()
    }

    pub(crate) fn raw_archive_ref(&self) -> Result<&Arc<RawArchive>, CaptureError> {
        self.raw_archive
            .as_ref()
            .ok_or_else(|| CaptureError::NotConfigured("`raw_archive_path` is not set".to_owned()))
    }

    fn router(&self) -> ModelRouter {
        self.router_snapshot()
    }

    fn settings(&self) -> CaptureSettings {
        self.settings_snapshot()
    }

    pub async fn capture(&self, input: CaptureInput) -> Result<ChangeSet, CaptureError> {
        self.capture_inner(input, true)
            .await?
            .0
            .ok_or_else(|| CaptureError::InvalidProposal("empty capture".to_owned()))
    }

    pub async fn capture_non_empty(
        &self,
        input: CaptureInput,
    ) -> Result<Option<ChangeSet>, CaptureError> {
        Ok(self.capture_inner(input, false).await?.0)
    }

    pub(crate) async fn capture_non_empty_with_rejected(
        &self,
        input: CaptureInput,
    ) -> Result<(Option<ChangeSet>, Vec<RejectedItem>), CaptureError> {
        self.capture_inner(input, false).await
    }

    async fn capture_inner(
        &self,
        input: CaptureInput,
        persist_empty: bool,
    ) -> Result<(Option<ChangeSet>, Vec<RejectedItem>), CaptureError> {
        let settings = self.settings();
        if input.payload.len() > settings.max_source_bytes.get() {
            return Err(CaptureError::InvalidSource(format!(
                "source payload exceeds {} bytes",
                settings.max_source_bytes.get()
            )));
        }

        let normalized = normalize_payload(input.format, &input.payload)?;
        if normalized.trim().is_empty() {
            return Err(CaptureError::InvalidSource(
                "capture content cannot be empty".to_owned(),
            ));
        }

        // 1. Secret scan BEFORE LLM or DB.
        if let Some(kind) = find_secret(&normalized) {
            return Err(CaptureError::InvalidSource(format!(
                "capture appears to contain {kind}; strip credentials before capturing"
            )));
        }

        let parts = split_into_parts(&normalized, settings.max_part_chars.get());
        if parts.len() > settings.max_parts.get() {
            return Err(CaptureError::InvalidSource(format!(
                "capture needs {} parts; the limit is {}",
                parts.len(),
                settings.max_parts.get()
            )));
        }

        // 2. Archive raw payload in <state-dir>/raw/.
        let raw_archive = self.raw_archive.as_ref().ok_or_else(|| {
            CaptureError::NotConfigured("`raw_archive_path` is not set".to_owned())
        })?;
        let raw_outcome = raw_archive.store_at(
            &input.source_kind,
            &input.source_reference,
            &input.payload,
            input.captured_at,
        )?;
        let raw_archive_hash = raw_outcome.metadata.content_id.to_string();

        // 3. Load live Schema Catalog (EntryTypes + active TableSchemas).
        let catalog = self.entry_types();
        if catalog.extractable().next().is_none() {
            return Err(CaptureError::NotConfigured(
                "no entry type is marked extractable".to_owned(),
            ));
        }
        let table_records = self.memory.list_tables(false).await?;
        let table_map: BTreeMap<TableSlug, TableSchema> = table_records
            .into_iter()
            .map(|rec| (rec.schema.slug.clone(), rec.schema))
            .collect();

        // 4. Call ChatModel with nonce-fenced prompt + verify verbatim quotes.
        let chat_model = self.router().chat_for(LlmTask::Capture, input.sensitive)?;
        let captured_on = input.captured_at.date_naive();
        let source_label = format!("{}:{}", input.source_kind, input.source_reference);
        let attachment_strings: Vec<String> = input
            .attachment_refs
            .iter()
            .map(|att| att.as_str().to_owned())
            .collect();

        let tracked_field_lists: Vec<Vec<&str>> = catalog
            .extractable()
            .map(|t| {
                t.tracked_fields
                    .iter()
                    .map(|spec| spec.name.as_str())
                    .collect()
            })
            .collect();
        let prompt_types: Vec<CaptureEntityType<'_>> = catalog
            .extractable()
            .zip(tracked_field_lists.iter())
            .map(|(t, tracked)| CaptureEntityType {
                name: t.name.as_str(),
                description: t.description.as_str(),
                identifiable: t.identifiable,
                tracked_fields: tracked.as_slice(),
            })
            .collect();
        let column_type_strings: Vec<Vec<String>> = table_map
            .values()
            .map(|schema| {
                schema
                    .columns
                    .iter()
                    .map(|col| format_column_type(&col.column_type))
                    .collect()
            })
            .collect();
        let prompt_tables: Vec<CaptureTable<'_>> = table_map
            .values()
            .zip(column_type_strings.iter())
            .map(|(schema, type_strs)| CaptureTable {
                slug: schema.slug.as_str(),
                title: schema.title.as_str(),
                description: schema.description.as_str(),
                columns: schema
                    .columns
                    .iter()
                    .zip(type_strs.iter())
                    .map(|(col, type_str)| CaptureTableColumn {
                        name: col.name.as_str(),
                        column_type: type_str.clone(),
                        required: col.required && !col.deprecated,
                        description: col.description.as_deref(),
                    })
                    .collect(),
            })
            .collect();

        let mut verified_candidates: Vec<(CaptureCandidateOp, Vec<String>)> = Vec::new();
        let mut rejected_items: Vec<RejectedItem> = Vec::new();
        let mut total_proposed = 0usize;
        let mut dropped_for_quotes = 0usize;
        let mut summary: Option<String> = None;

        for (part_index, part_text) in parts.iter().enumerate() {
            let request = capture_request(&CaptureContext {
                entity_types: &prompt_types,
                tables: &prompt_tables,
                owner_names: &input.owner_names,
                source_label: &source_label,
                captured_on,
                attachment_refs: &attachment_strings,
                text: part_text,
                instructions: input.instructions.as_deref(),
            });
            let response = chat_model.complete(&request).await?;
            let answer = parse_capture_routing(&response.text)?;
            for rejected_op in answer.rejected_operations {
                rejected_items.push(RejectedItem {
                    part: part_index + 1,
                    title: rejected_op.title,
                    reason: rejected_op.reason,
                    raw_output: Some(rejected_op.raw_json),
                });
            }
            if summary.is_none()
                && let Some(raw_summary) = answer.summary.as_deref()
            {
                let trimmed = raw_summary.trim();
                if !trimmed.is_empty() {
                    summary = Some(trimmed.to_owned());
                }
            }

            let min_confidence = settings.min_confidence.get();
            for candidate in answer.operations {
                total_proposed += 1;
                if let Some(conf) = candidate_confidence(&candidate)
                    && conf.clamp(0.0, 1.0) < min_confidence
                {
                    continue;
                }
                let quotes = verify_quotes(part_text, candidate_quotes(&candidate));
                if quotes.is_empty() {
                    dropped_for_quotes += 1;
                    continue;
                }
                check_candidate_secrets(&candidate)?;
                verified_candidates.push((candidate, quotes));
            }
        }

        if total_proposed > 0 && verified_candidates.is_empty() && dropped_for_quotes > 0 {
            return Err(CaptureError::InvalidProposal(
                "all proposed operations failed verbatim quote verification".to_owned(),
            ));
        }

        // 5. Deterministic server-side resolution & validation.
        let known_text_hints = self.memory.extract_known_entity_hints(&normalized).await?;
        let (declared_entity_temps, declared_row_temps) =
            collect_declared_temp_refs(&verified_candidates)?;

        let mut operations: Vec<ChangeOp> = Vec::with_capacity(verified_candidates.len());
        let mut clarifications: Vec<ClarificationQuestion> = Vec::new();
        let mut entity_question_index: BTreeMap<ClarificationKey, usize> = BTreeMap::new();
        let mut resolved_temp_targets: BTreeMap<TempRef, EntityTarget> = BTreeMap::new();
        let mut seen_bundle_entities: BTreeMap<(EntryTypeName, String), BundleEntityRef> =
            BTreeMap::new();
        let mut used_bundle_temp_refs: BTreeSet<String> = declared_entity_temps
            .keys()
            .map(|tref| tref.as_str().to_owned())
            .chain(
                declared_row_temps
                    .keys()
                    .map(|tref| tref.as_str().to_owned()),
            )
            .collect();
        let source_line = Line::new(&source_label)
            .map_err(|err| CaptureError::InvalidSource(format!("source label: {err}")))?;

        for (op_index, (candidate, verified_quotes)) in verified_candidates.into_iter().enumerate()
        {
            match candidate {
                CaptureCandidateOp::CreateEntity {
                    temp_ref,
                    entry_type,
                    title,
                    body,
                    fields,
                    aliases,
                    attribution,
                    speaker,
                    ..
                } => {
                    let parsed_type = parse_extractable_type(&catalog, &entry_type)?;
                    let parsed_temp = temp_ref.as_deref().map(TempRef::new).transpose()?;
                    let parsed_title = Line::new(&title)?;
                    let parsed_fields = parse_entry_fields(fields)?;
                    let parsed_aliases = parse_aliases(aliases)?;
                    let parsed_attribution =
                        resolve_attribution(&attribution, speaker.as_deref(), &input.owner_names)?;

                    let is_identifiable = catalog
                        .get(parsed_type.as_str())
                        .is_some_and(|def| def.identifiable);
                    if is_identifiable {
                        let norm_title = normalize_alias(&title);
                        let bundle_key = (parsed_type.clone(), norm_title.clone());
                        let update_target = if let Some(seen) =
                            seen_bundle_entities.get(&bundle_key).cloned()
                        {
                            Some(match seen {
                                BundleEntityRef::Target(target) => target,
                                BundleEntityRef::OpIndex(first_op_idx) => {
                                    let tref = match &mut operations[first_op_idx] {
                                        ChangeOp::CreateEntity { temp_ref, .. } => {
                                            if let Some(existing) = temp_ref {
                                                existing.clone()
                                            } else {
                                                let minted = fresh_temp_ref(
                                                    &parsed_type,
                                                    &mut used_bundle_temp_refs,
                                                );
                                                *temp_ref = Some(minted.clone());
                                                minted
                                            }
                                        }
                                        _ => {
                                            fresh_temp_ref(&parsed_type, &mut used_bundle_temp_refs)
                                        }
                                    };
                                    let target = EntityTarget::Temp(tref);
                                    seen_bundle_entities.insert(
                                        bundle_key.clone(),
                                        BundleEntityRef::Target(target.clone()),
                                    );
                                    target
                                }
                            })
                        } else {
                            match self
                                .memory
                                .resolve_entity_with_hints(
                                    &title,
                                    Some(&parsed_type),
                                    &known_text_hints,
                                )
                                .await?
                            {
                                ResolveEntityOutcome::Exact { entity } => {
                                    Some(EntityTarget::Entry(entity.entry_id))
                                }
                                ResolveEntityOutcome::Ambiguous { candidates } => {
                                    record_ambiguous_question(
                                        &title,
                                        Some(&parsed_type),
                                        candidates,
                                        format!(
                                            "Multiple `{parsed_type}` entities match `{title}`; which one?"
                                        ),
                                        op_index,
                                        None,
                                        &mut clarifications,
                                        &mut entity_question_index,
                                    );
                                    Some(EntityTarget::Unresolved(parsed_title.clone()))
                                }
                                ResolveEntityOutcome::NotFound => {
                                    match self
                                        .memory
                                        .resolve_entity_with_hints(&title, None, &known_text_hints)
                                        .await?
                                    {
                                        ResolveEntityOutcome::Exact { entity } => {
                                            let existing_type = entity.entry_type.to_string();
                                            record_ambiguous_question(
                                                &title,
                                                Some(&parsed_type),
                                                vec![entity],
                                                format!(
                                                    "`{title}` already exists as `{existing_type}`, but capture proposed `{parsed_type}`. Use an existing entity or create a new `{parsed_type}`?"
                                                ),
                                                op_index,
                                                None,
                                                &mut clarifications,
                                                &mut entity_question_index,
                                            );
                                            Some(EntityTarget::Unresolved(parsed_title.clone()))
                                        }
                                        ResolveEntityOutcome::Ambiguous { candidates } => {
                                            let existing_types = format_entity_types(&candidates);
                                            record_ambiguous_question(
                                                &title,
                                                Some(&parsed_type),
                                                candidates,
                                                format!(
                                                    "`{title}` already exists as {existing_types}, but capture proposed `{parsed_type}`. Use an existing entity or create a new `{parsed_type}`?"
                                                ),
                                                op_index,
                                                None,
                                                &mut clarifications,
                                                &mut entity_question_index,
                                            );
                                            Some(EntityTarget::Unresolved(parsed_title.clone()))
                                        }
                                        ResolveEntityOutcome::NotFound => None,
                                    }
                                }
                            }
                        };

                        if let Some(target) = update_target {
                            seen_bundle_entities
                                .insert(bundle_key, BundleEntityRef::Target(target.clone()));
                            if let Some(ref tref) = parsed_temp {
                                resolved_temp_targets.insert(tref.clone(), target.clone());
                            }
                            let resolved_body =
                                rewrite_resolved_temp_links(&body, &resolved_temp_targets);
                            let fields_patch = parsed_fields
                                .into_iter()
                                .map(|(field_name, value)| (field_name, Some(value)))
                                .collect();
                            operations.push(ChangeOp::UpdateEntity {
                                target,
                                title: None,
                                body_append: (!resolved_body.trim().is_empty())
                                    .then_some(resolved_body),
                                body_replace: None,
                                sensitive: input.sensitive.then_some(true),
                                stale_after: None,
                                fields: fields_patch,
                                add_aliases: parsed_aliases,
                                add_sources: vec![source_line.clone()],
                                valid_from: Some(captured_on),
                                quotes: verified_quotes,
                            });
                            continue;
                        }

                        let new_op_index = operations.len();
                        let tracked = match &parsed_temp {
                            Some(tref) => BundleEntityRef::Target(EntityTarget::Temp(tref.clone())),
                            None => BundleEntityRef::OpIndex(new_op_index),
                        };
                        seen_bundle_entities.insert(bundle_key, tracked);
                    }

                    let resolved_body = rewrite_resolved_temp_links(&body, &resolved_temp_targets);
                    operations.push(ChangeOp::CreateEntity {
                        temp_ref: parsed_temp,
                        entry_type: parsed_type,
                        title: parsed_title,
                        slug: None,
                        body: resolved_body,
                        sensitive: input.sensitive,
                        attribution: parsed_attribution,
                        author: speaker.as_deref().and_then(|s| Line::new(s).ok()),
                        stale_after: None,
                        fields: parsed_fields,
                        aliases: parsed_aliases,
                        sources: vec![source_line.clone()],
                        valid_from: Some(captured_on),
                        quotes: verified_quotes,
                    });
                }
                CaptureCandidateOp::UpdateEntity {
                    mention,
                    expected_type,
                    context_hints,
                    body_append,
                    fields,
                    add_aliases,
                    ..
                } => {
                    let parsed_expected = expected_type
                        .as_deref()
                        .map(|t| parse_known_type(&catalog, t))
                        .transpose()?;
                    let combined_hints = merge_hints(&context_hints, &known_text_hints, &mention);
                    let target = self
                        .resolve_mention_for_op(
                            &mention,
                            parsed_expected.as_ref(),
                            &combined_hints,
                            &declared_entity_temps,
                            &resolved_temp_targets,
                            op_index,
                            None,
                            &mut clarifications,
                            &mut entity_question_index,
                        )
                        .await?;
                    let mut parsed_fields = BTreeMap::new();
                    for (k, v) in fields {
                        parsed_fields.insert(FieldName::new(&k)?, v);
                    }
                    let parsed_aliases = parse_aliases(add_aliases)?;
                    let resolved_body_append = body_append
                        .map(|text| rewrite_resolved_temp_links(&text, &resolved_temp_targets));
                    operations.push(ChangeOp::UpdateEntity {
                        target,
                        title: None,
                        body_append: resolved_body_append,
                        body_replace: None,
                        sensitive: input.sensitive.then_some(true),
                        stale_after: None,
                        fields: parsed_fields,
                        add_aliases: parsed_aliases,
                        add_sources: vec![source_line.clone()],
                        valid_from: Some(captured_on),
                        quotes: verified_quotes,
                    });
                }
                CaptureCandidateOp::CreateNote {
                    temp_ref,
                    entry_type,
                    title,
                    body,
                    fields,
                    entity_mentions,
                    attribution,
                    speaker,
                    stale_after,
                    ..
                } => {
                    let parsed_type = parse_extractable_type(&catalog, &entry_type)?;
                    let parsed_temp = temp_ref.as_deref().map(TempRef::new).transpose()?;
                    let parsed_title = Line::new(&title)?;
                    let parsed_fields = parse_entry_fields(fields)?;
                    let parsed_attribution =
                        resolve_attribution(&attribution, speaker.as_deref(), &input.owner_names)?;
                    let parsed_stale_after = stale_after
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(|raw| {
                            NaiveDate::parse_from_str(raw, "%Y-%m-%d").map_err(|_| {
                                CaptureError::InvalidProposal(format!(
                                    "invalid `stale_after` date `{raw}`"
                                ))
                            })
                        })
                        .transpose()?;

                    let mut resolved_links = Vec::new();
                    let mut resolved_body =
                        rewrite_resolved_temp_links(&body, &resolved_temp_targets);
                    for mention_spec in entity_mentions {
                        let (mention, exp_type_raw, op_hints) = mention_spec.parts();
                        let exp_type = exp_type_raw
                            .map(|t| parse_known_type(&catalog, t))
                            .transpose()?;
                        let hints = merge_hints(op_hints, &known_text_hints, mention);
                        let target = self
                            .resolve_mention_for_op(
                                mention,
                                exp_type.as_ref(),
                                &hints,
                                &declared_entity_temps,
                                &resolved_temp_targets,
                                op_index,
                                None,
                                &mut clarifications,
                                &mut entity_question_index,
                            )
                            .await?;
                        if let EntityTarget::Entry(ref id) = target {
                            resolved_body =
                                rewrite_mention_wikilink(&resolved_body, mention, id.as_str());
                        } else if let EntityTarget::Temp(ref tref) = target {
                            resolved_body =
                                rewrite_mention_wikilink(&resolved_body, mention, tref.as_str());
                        }
                        if !resolved_links.contains(&target) {
                            resolved_links.push(target);
                        }
                    }

                    operations.push(ChangeOp::CreateNote {
                        temp_ref: parsed_temp,
                        entry_type: parsed_type,
                        title: parsed_title,
                        slug: None,
                        body: resolved_body,
                        sensitive: input.sensitive,
                        attribution: parsed_attribution,
                        author: speaker.as_deref().and_then(|s| Line::new(s).ok()),
                        stale_after: parsed_stale_after,
                        fields: parsed_fields,
                        links: resolved_links,
                        sources: vec![source_line.clone()],
                        quotes: verified_quotes,
                    });
                }
                CaptureCandidateOp::InsertRow {
                    temp_ref,
                    table,
                    cells,
                    entity_mentions,
                    context_hints,
                    ..
                } => {
                    let table_slug = TableSlug::new(&table)?;
                    let schema = table_map.get(&table_slug).ok_or_else(|| {
                        CaptureError::InvalidProposal(format!(
                            "unknown or archived table `{table_slug}`"
                        ))
                    })?;
                    let parsed_temp = temp_ref.as_deref().map(TempRef::new).transpose()?;

                    let mut resolved_cells: BTreeMap<ColumnName, Value> = BTreeMap::new();
                    for (raw_col, raw_val) in cells {
                        let col_name = ColumnName::new(&raw_col)?;
                        let Some(col_def) = schema.column(&col_name) else {
                            return Err(CaptureError::InvalidProposal(format!(
                                "unknown column `{col_name}` on table `{table_slug}`"
                            )));
                        };
                        if raw_val.is_null() {
                            continue;
                        }
                        let next_val = self
                            .resolve_row_cell_value(
                                &catalog,
                                col_def,
                                raw_val,
                                entity_mentions.get(col_name.as_str()),
                                &context_hints,
                                &known_text_hints,
                                &declared_entity_temps,
                                &resolved_temp_targets,
                                &declared_row_temps,
                                op_index,
                                &mut clarifications,
                                &mut entity_question_index,
                            )
                            .await?;
                        resolved_cells.insert(col_name, next_val);
                    }

                    // Check required columns (if no default_value -> MissingField clarification).
                    for col_def in &schema.columns {
                        if col_def.required
                            && !col_def.deprecated
                            && !resolved_cells.contains_key(&col_def.name)
                            && col_def.default_value.is_none()
                        {
                            let q_id = format!("q_{}", clarifications.len());
                            clarifications.push(ClarificationQuestion {
                                question_id: q_id,
                                op_index,
                                field: Some(col_def.name.as_str().to_owned()),
                                prompt: format!(
                                    "Missing required field `{}` for `{}`",
                                    col_def.name, table_slug
                                ),
                                kind: ClarificationKind::MissingField {
                                    op_index,
                                    field: col_def.name.as_str().to_owned(),
                                    table: Some(table_slug.clone()),
                                },
                                answer: None,
                            });
                        }
                    }

                    operations.push(ChangeOp::InsertRow {
                        temp_ref: parsed_temp,
                        table: table_slug,
                        cells: resolved_cells,
                        source: Some(source_line.clone()),
                        quotes: verified_quotes,
                    });
                }
                CaptureCandidateOp::UpdateRow {
                    table,
                    row_id,
                    cells,
                    entity_mentions,
                    context_hints,
                    ..
                } => {
                    let table_slug = TableSlug::new(&table)?;
                    let schema = table_map.get(&table_slug).ok_or_else(|| {
                        CaptureError::InvalidProposal(format!(
                            "unknown or archived table `{table_slug}`"
                        ))
                    })?;
                    let parsed_row_id =
                        RowTarget::parse(&row_id).map_err(CaptureError::InvalidProposal)?;
                    if let RowTarget::Row(ref rid) = parsed_row_id {
                        let _ = self.memory.get_row(&table_slug, rid).await?;
                    }

                    let mut resolved_cells: BTreeMap<ColumnName, Option<Value>> = BTreeMap::new();
                    for (raw_col, maybe_val) in cells {
                        let col_name = ColumnName::new(&raw_col)?;
                        let Some(col_def) = schema.column(&col_name) else {
                            return Err(CaptureError::InvalidProposal(format!(
                                "unknown column `{col_name}` on table `{table_slug}`"
                            )));
                        };
                        match maybe_val {
                            Some(val) if !val.is_null() => {
                                let next_val = self
                                    .resolve_row_cell_value(
                                        &catalog,
                                        col_def,
                                        val,
                                        entity_mentions.get(col_name.as_str()),
                                        &context_hints,
                                        &known_text_hints,
                                        &declared_entity_temps,
                                        &resolved_temp_targets,
                                        &declared_row_temps,
                                        op_index,
                                        &mut clarifications,
                                        &mut entity_question_index,
                                    )
                                    .await?;
                                resolved_cells.insert(col_name, Some(next_val));
                            }
                            _ => {
                                resolved_cells.insert(col_name, None);
                            }
                        }
                    }

                    operations.push(ChangeOp::UpdateRow {
                        table: table_slug,
                        row_id: parsed_row_id,
                        cells: resolved_cells,
                        source: Some(Some(source_line.clone())),
                        quotes: verified_quotes,
                    });
                }
                CaptureCandidateOp::CreateTrigger {
                    title,
                    body,
                    condition,
                    delivery_mode,
                    linked_entities,
                    linked_row,
                    context_entity,
                    context_hints,
                    ..
                } => {
                    let parsed_title = Line::new(&title)?;
                    let parsed_delivery_mode = delivery_mode
                        .as_deref()
                        .map(|raw| {
                            raw.parse::<DeliveryMode>()
                                .map_err(CaptureError::InvalidProposal)
                        })
                        .transpose()?;
                    let mut resolved_linked = Vec::with_capacity(linked_entities.len());
                    for mention_spec in linked_entities {
                        let (mention, exp_type_raw, op_hints) = mention_spec.parts();
                        let exp_type = exp_type_raw
                            .map(|t| parse_known_type(&catalog, t))
                            .transpose()?;
                        let hints = merge_hints(op_hints, &known_text_hints, mention);
                        let target = self
                            .resolve_mention_for_op(
                                mention,
                                exp_type.as_ref(),
                                &hints,
                                &declared_entity_temps,
                                &resolved_temp_targets,
                                op_index,
                                None,
                                &mut clarifications,
                                &mut entity_question_index,
                            )
                            .await?;
                        if !resolved_linked.contains(&target) {
                            resolved_linked.push(target);
                        }
                    }

                    let resolved_context = match context_entity {
                        Some(mention_spec) => {
                            let (mention, exp_type_raw, op_hints) = mention_spec.parts();
                            let exp_type = exp_type_raw
                                .map(|t| parse_known_type(&catalog, t))
                                .transpose()?;
                            let mut combined = merge_hints(op_hints, &known_text_hints, mention);
                            combined.extend(context_hints.iter().cloned());
                            Some(
                                self.resolve_mention_for_op(
                                    mention,
                                    exp_type.as_ref(),
                                    &combined,
                                    &declared_entity_temps,
                                    &resolved_temp_targets,
                                    op_index,
                                    None,
                                    &mut clarifications,
                                    &mut entity_question_index,
                                )
                                .await?,
                            )
                        }
                        None => None,
                    };

                    let parsed_linked_row = linked_row
                        .map(serde_json::from_value::<LinkedRowTarget>)
                        .transpose()
                        .map_err(|err| {
                            CaptureError::InvalidProposal(format!(
                                "invalid trigger linked_row: {err}"
                            ))
                        })?;

                    operations.push(ChangeOp::CreateTrigger {
                        title: parsed_title,
                        body,
                        condition,
                        delivery_mode: parsed_delivery_mode,
                        linked_entities: resolved_linked,
                        linked_row: parsed_linked_row,
                        context_entity: resolved_context,
                        quotes: verified_quotes,
                    });
                }
            }
        }

        // 6. Determine ChangeSetStatus & persist.
        let now = Utc::now();
        let changeset_id = new_changeset_id()?;
        let final_summary = summary.unwrap_or_else(|| {
            if operations.is_empty() {
                "No durable changes captured".to_owned()
            } else {
                format!("Captured {} operation(s)", operations.len())
            }
        });

        let mut changeset = ChangeSet {
            id: changeset_id,
            status: ChangeSetStatus::PendingReview,
            source_kind: input.source_kind.clone(),
            source_reference: input.source_reference.clone(),
            raw_archive_hash,
            summary: final_summary,
            operations,
            clarifications,
            undo_log: None,
            created_at: now,
            updated_at: now,
        };

        if !persist_empty && changeset.operations.is_empty() && changeset.clarifications.is_empty()
        {
            return Ok((None, rejected_items));
        }

        if !changeset.clarifications.is_empty() {
            changeset.status = ChangeSetStatus::NeedsClarification;
            return Ok((
                Some(self.memory.insert_changeset(&changeset).await?),
                rejected_items,
            ));
        }

        if input.auto_apply_hint != Some(false) && is_auto_apply_eligible(&changeset, &table_map) {
            let embeddings = self.compute_op_embeddings(&changeset.operations).await;
            return Ok((
                Some(
                    self.memory
                        .create_and_commit_changeset(changeset, &catalog, &embeddings)
                        .await?,
                ),
                rejected_items,
            ));
        }

        Ok((
            Some(self.memory.insert_changeset(&changeset).await?),
            rejected_items,
        ))
    }

    pub async fn resolve_changeset(
        &self,
        id: &ChangeSetId,
        responses: Vec<ClarificationResponse>,
    ) -> Result<ChangeSet, CaptureError> {
        let mut changeset = self.memory.get_changeset(id).await?;
        if changeset.status != ChangeSetStatus::NeedsClarification {
            return Err(CaptureError::Store(mnemosyne_store::StoreError::Conflict(
                format!(
                    "changeset `{id}` is `{}`; only `needs_clarification` changesets can be resolved",
                    changeset.status.as_str()
                ),
            )));
        }

        let catalog = self.entry_types();
        let table_records = self.memory.list_tables(false).await?;
        let table_map: BTreeMap<TableSlug, TableSchema> = table_records
            .into_iter()
            .map(|rec| (rec.schema.slug.clone(), rec.schema))
            .collect();

        let mut skipped_ops: BTreeSet<usize> = BTreeSet::new();
        let mut prepended_entities: Vec<ChangeOp> = Vec::new();
        let mut used_temp_refs: BTreeSet<String> = collect_temp_ref_names(&changeset.operations);

        for resp in responses {
            let Some(q_idx) = changeset
                .clarifications
                .iter()
                .position(|q| q.question_id == resp.question_id)
            else {
                return Err(CaptureError::InvalidProposal(format!(
                    "unknown clarification question `{}`",
                    resp.question_id
                )));
            };

            let question = changeset.clarifications[q_idx].clone();
            match &resp.answer {
                ClarificationAnswer::SelectEntity { entry_id } => {
                    let entry = self.memory.get_entry(entry_id).await?;
                    if entry.status == mnemosyne_core::LifecycleStatus::Archived {
                        return Err(CaptureError::InvalidProposal(format!(
                            "selected entry `{entry_id}` is archived"
                        )));
                    }
                    let mention = match &question.kind {
                        ClarificationKind::AmbiguousEntity {
                            mention,
                            expected_type,
                            candidates,
                        } => {
                            let offered = candidates.iter().any(|c| &c.entry_id == entry_id);
                            if !offered
                                && let Some(exp) = expected_type
                                && &entry.entry_type != exp
                            {
                                return Err(CaptureError::InvalidProposal(format!(
                                    "selected entry `{entry_id}` has type `{}`, expected `{exp}`",
                                    entry.entry_type
                                )));
                            }
                            mention.clone()
                        }
                        ClarificationKind::ConfirmNewEntity {
                            mention,
                            proposed_type: _,
                        } => mention.clone(),
                        ClarificationKind::MissingField { .. } => {
                            return Err(CaptureError::InvalidProposal(
                                "cannot answer `missing_field` with `select_entity`".to_owned(),
                            ));
                        }
                    };
                    bind_mention_across_ops(
                        &mut changeset.operations,
                        &table_map,
                        &mention,
                        entry_id.as_str(),
                    );
                }
                ClarificationAnswer::CreateNewEntity { title, entry_type } => {
                    let (mention, default_type) = match &question.kind {
                        ClarificationKind::ConfirmNewEntity {
                            mention,
                            proposed_type,
                        } => (mention.clone(), proposed_type.clone()),
                        ClarificationKind::AmbiguousEntity {
                            mention,
                            expected_type,
                            ..
                        } => {
                            let fallback = expected_type.clone().or_else(|| {
                                catalog
                                    .extractable()
                                    .find(|t| t.identifiable)
                                    .or_else(|| catalog.types().first())
                                    .map(|t| t.name.clone())
                            });
                            (mention.clone(), fallback)
                        }
                        ClarificationKind::MissingField { .. } => {
                            return Err(CaptureError::InvalidProposal(
                                "cannot answer `missing_field` with `create_new_entity`".to_owned(),
                            ));
                        }
                    };
                    let entity_type = match entry_type.clone().or(default_type) {
                        Some(ty) => ty,
                        None => {
                            return Err(CaptureError::InvalidProposal(
                                "`entry_type` is required when no `proposed_type` is set"
                                    .to_owned(),
                            ));
                        }
                    };
                    let _ = parse_known_type(&catalog, entity_type.as_str())?;
                    let entity_title = match title {
                        Some(t) => t.clone(),
                        None => Line::new(&mention)?,
                    };
                    let temp_ref = fresh_temp_ref(&entity_type, &mut used_temp_refs);
                    let source_line = Line::new(&format!(
                        "{}:{}",
                        changeset.source_kind, changeset.source_reference
                    ))?;
                    let changeset_sensitive = changeset.operations.iter().any(|op| {
                        matches!(
                            op,
                            ChangeOp::CreateEntity {
                                sensitive: true,
                                ..
                            } | ChangeOp::CreateNote {
                                sensitive: true,
                                ..
                            } | ChangeOp::UpdateEntity {
                                sensitive: Some(true),
                                ..
                            }
                        )
                    });
                    prepended_entities.push(ChangeOp::CreateEntity {
                        temp_ref: Some(temp_ref.clone()),
                        entry_type: entity_type,
                        title: entity_title,
                        slug: None,
                        body: String::new(),
                        sensitive: changeset_sensitive,
                        attribution: ClaimAttribution::StatedByOwner,
                        author: None,
                        stale_after: None,
                        fields: BTreeMap::new(),
                        aliases: Vec::new(),
                        sources: vec![source_line],
                        valid_from: Some(changeset.created_at.date_naive()),
                        quotes: Vec::new(),
                    });
                    bind_mention_across_ops(
                        &mut changeset.operations,
                        &table_map,
                        &mention,
                        temp_ref.as_str(),
                    );
                }
                ClarificationAnswer::ProvideField { value } => {
                    let ClarificationKind::MissingField {
                        op_index,
                        field,
                        table: _,
                    } = &question.kind
                    else {
                        return Err(CaptureError::InvalidProposal(
                            "cannot answer entity question with `provide_field`".to_owned(),
                        ));
                    };
                    let Some(op) = changeset.operations.get_mut(*op_index) else {
                        return Err(CaptureError::InvalidProposal(format!(
                            "operation index {op_index} out of bounds"
                        )));
                    };
                    match op {
                        ChangeOp::InsertRow { table, cells, .. } => {
                            let schema = table_map.get(table).ok_or_else(|| {
                                CaptureError::InvalidProposal(format!("unknown table `{table}`"))
                            })?;
                            let col_name = ColumnName::new(field)?;
                            let col_def = schema.column(&col_name).ok_or_else(|| {
                                CaptureError::InvalidProposal(format!(
                                    "unknown column `{col_name}` on `{table}`"
                                ))
                            })?;
                            let parsed =
                                CellValue::from_json(col_def, value)?.ok_or_else(|| {
                                    CaptureError::InvalidProposal(format!(
                                        "required field `{col_name}` cannot be null"
                                    ))
                                })?;
                            cells.insert(col_name, parsed.to_json_value());
                        }
                        ChangeOp::CreateEntity { fields, .. } => {
                            fields.insert(FieldName::new(field)?, value.clone());
                        }
                        ChangeOp::UpdateEntity { fields, .. } => {
                            fields.insert(FieldName::new(field)?, Some(value.clone()));
                        }
                        _ => {
                            return Err(CaptureError::InvalidProposal(
                                "target operation does not accept field answers".to_owned(),
                            ));
                        }
                    }
                }
                ClarificationAnswer::SkipOperation => {
                    skipped_ops.insert(question.op_index);
                }
            }

            changeset.clarifications[q_idx].answer = Some(resp.answer);
        }

        if !skipped_ops.is_empty() {
            let mut filtered_ops = Vec::with_capacity(changeset.operations.len());
            for (idx, op) in changeset.operations.into_iter().enumerate() {
                if !skipped_ops.contains(&idx) {
                    filtered_ops.push(op);
                }
            }
            changeset.operations = filtered_ops;
            for q in &mut changeset.clarifications {
                if skipped_ops.contains(&q.op_index) && q.answer.is_none() {
                    q.answer = Some(ClarificationAnswer::SkipOperation);
                }
            }
        }

        if !prepended_entities.is_empty() {
            let shift = prepended_entities.len();
            prepended_entities.extend(changeset.operations);
            changeset.operations = prepended_entities;
            for q in &mut changeset.clarifications {
                q.op_index += shift;
            }
        }

        changeset.updated_at = Utc::now();

        let all_answered = changeset.clarifications.iter().all(|q| q.answer.is_some());
        if !all_answered {
            changeset.status = ChangeSetStatus::NeedsClarification;
            return Ok(self.memory.update_changeset(&changeset).await?);
        }

        if is_auto_apply_eligible(&changeset, &table_map) {
            let embeddings = self.compute_op_embeddings(&changeset.operations).await;
            return Ok(self
                .memory
                .update_and_commit_changeset(changeset, &catalog, &embeddings)
                .await?);
        }

        changeset.status = ChangeSetStatus::PendingReview;
        Ok(self.memory.update_changeset(&changeset).await?)
    }

    pub async fn commit_changeset(
        &self,
        id: &ChangeSetId,
        edited_operations: Option<Vec<ChangeOp>>,
    ) -> Result<ChangeSet, CaptureError> {
        let catalog = self.entry_types();
        let ops_for_embed = match &edited_operations {
            Some(ops) => ops.clone(),
            None => self.memory.get_changeset(id).await?.operations,
        };
        let embeddings = self.compute_op_embeddings(&ops_for_embed).await;
        Ok(self
            .memory
            .commit_changeset(id, edited_operations, &catalog, &embeddings)
            .await?)
    }

    async fn compute_op_embeddings(&self, operations: &[ChangeOp]) -> BTreeMap<usize, Vec<f32>> {
        let mut embeddings = BTreeMap::new();
        let router = self.router();
        let normal_embedder = router.embed_for(false).ok();
        let sensitive_embedder = router.embed_for(true).ok();
        for (idx, op) in operations.iter().enumerate() {
            let input = match op {
                ChangeOp::CreateEntity {
                    entry_type,
                    title,
                    aliases,
                    fields,
                    body,
                    sensitive,
                    ..
                } => {
                    let is_sensitive = *sensitive || entry_type.as_str() == "sensitive";
                    let alias_strs: Vec<String> = aliases.iter().map(|a| a.normalized()).collect();
                    let field_map: BTreeMap<String, Value> = fields
                        .iter()
                        .map(|(k, v)| (k.as_str().to_owned(), v.clone()))
                        .collect();
                    Some((
                        is_sensitive,
                        mnemosyne_store::embedding_input_for_entry(
                            title.as_str(),
                            &alias_strs,
                            &field_map,
                            body,
                        ),
                    ))
                }
                ChangeOp::CreateNote {
                    entry_type,
                    title,
                    fields,
                    body,
                    sensitive,
                    ..
                } => {
                    let is_sensitive = *sensitive || entry_type.as_str() == "sensitive";
                    let field_map: BTreeMap<String, Value> = fields
                        .iter()
                        .map(|(k, v)| (k.as_str().to_owned(), v.clone()))
                        .collect();
                    Some((
                        is_sensitive,
                        mnemosyne_store::embedding_input_for_entry(
                            title.as_str(),
                            &[],
                            &field_map,
                            body,
                        ),
                    ))
                }
                _ => None,
            };
            if let Some((is_sensitive, text)) = input {
                let embedder = if is_sensitive {
                    sensitive_embedder.as_ref()
                } else {
                    normal_embedder.as_ref()
                };
                if let Some(embedder) = embedder
                    && let Ok(mut vectors) = embedder.embed_batch(&[text]).await
                    && let Some(vec) = vectors.pop()
                {
                    embeddings.insert(idx, vec);
                }
            }
        }
        embeddings
    }

    #[allow(clippy::too_many_arguments)]
    async fn resolve_mention_for_op(
        &self,
        raw_mention: &str,
        expected_type: Option<&EntryTypeName>,
        context_hints: &[String],
        declared_entity_temps: &BTreeMap<TempRef, (EntryTypeName, String)>,
        resolved_temp_targets: &BTreeMap<TempRef, EntityTarget>,
        op_index: usize,
        field: Option<String>,
        clarifications: &mut Vec<ClarificationQuestion>,
        entity_question_index: &mut BTreeMap<ClarificationKey, usize>,
    ) -> Result<EntityTarget, CaptureError> {
        let trimmed = raw_mention.trim();
        if trimmed.is_empty() {
            return Err(CaptureError::InvalidProposal(
                "entity mention cannot be empty".to_owned(),
            ));
        }

        // Check intra-bundle $temp_ref or matching CreateEntity title.
        if trimmed.starts_with('$') {
            let temp_ref = TempRef::new(trimmed)?;
            if let Some(mapped) = resolved_temp_targets.get(&temp_ref) {
                return Ok(mapped.clone());
            }
            if !declared_entity_temps.contains_key(&temp_ref) {
                return Err(CaptureError::InvalidProposal(format!(
                    "reference to undeclared entity temp_ref `{temp_ref}`"
                )));
            }
            return Ok(EntityTarget::Temp(temp_ref));
        }

        let norm_mention = normalize_alias(trimmed);
        for (temp_ref, (temp_type, temp_title_norm)) in declared_entity_temps {
            if temp_title_norm == &norm_mention
                && expected_type.is_none_or(|wanted| wanted == temp_type)
            {
                if let Some(mapped) = resolved_temp_targets.get(temp_ref) {
                    return Ok(mapped.clone());
                }
                return Ok(EntityTarget::Temp(temp_ref.clone()));
            }
        }

        match self
            .memory
            .resolve_entity_with_hints(trimmed, expected_type, context_hints)
            .await?
        {
            ResolveEntityOutcome::Exact { entity } => Ok(EntityTarget::Entry(entity.entry_id)),
            ResolveEntityOutcome::Ambiguous { candidates } => {
                record_ambiguous_question(
                    trimmed,
                    expected_type,
                    candidates,
                    format!("Multiple entities match `{trimmed}`; which one?"),
                    op_index,
                    field,
                    clarifications,
                    entity_question_index,
                );
                Ok(EntityTarget::Unresolved(Line::new(trimmed)?))
            }
            ResolveEntityOutcome::NotFound => {
                if let Some(exp_type) = expected_type {
                    match self
                        .memory
                        .resolve_entity_with_hints(trimmed, None, context_hints)
                        .await?
                    {
                        ResolveEntityOutcome::Exact { entity } => {
                            let existing_type = entity.entry_type.to_string();
                            record_ambiguous_question(
                                trimmed,
                                Some(exp_type),
                                vec![entity],
                                format!(
                                    "`{trimmed}` already exists as `{existing_type}`, but capture proposed `{exp_type}`. Use an existing entity or create a new `{exp_type}`?"
                                ),
                                op_index,
                                field,
                                clarifications,
                                entity_question_index,
                            );
                            return Ok(EntityTarget::Unresolved(Line::new(trimmed)?));
                        }
                        ResolveEntityOutcome::Ambiguous { candidates } => {
                            let existing_types = format_entity_types(&candidates);
                            record_ambiguous_question(
                                trimmed,
                                Some(exp_type),
                                candidates,
                                format!(
                                    "`{trimmed}` already exists as {existing_types}, but capture proposed `{exp_type}`. Use an existing entity or create a new `{exp_type}`?"
                                ),
                                op_index,
                                field,
                                clarifications,
                                entity_question_index,
                            );
                            return Ok(EntityTarget::Unresolved(Line::new(trimmed)?));
                        }
                        ResolveEntityOutcome::NotFound => {}
                    }
                }
                let proposed_type = expected_type.cloned();
                let key = ClarificationKey::NewEntity(
                    norm_mention,
                    proposed_type.as_ref().map(|ty| ty.as_str().to_owned()),
                );
                if let std::collections::btree_map::Entry::Vacant(entry) =
                    entity_question_index.entry(key)
                {
                    let q_idx = clarifications.len();
                    entry.insert(q_idx);
                    let prompt = match &proposed_type {
                        Some(ty) => format!(
                            "No existing `{ty}` named `{trimmed}` found; create a new entity, pick another type, or skip?"
                        ),
                        None => format!(
                            "No existing entity named `{trimmed}` found; pick a type to create it, or skip?"
                        ),
                    };
                    clarifications.push(ClarificationQuestion {
                        question_id: format!("q_{q_idx}"),
                        op_index,
                        field,
                        prompt,
                        kind: ClarificationKind::ConfirmNewEntity {
                            mention: trimmed.to_owned(),
                            proposed_type,
                        },
                        answer: None,
                    });
                }
                Ok(EntityTarget::Unresolved(Line::new(trimmed)?))
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn resolve_row_cell_value(
        &self,
        catalog: &EntryTypeCatalog,
        col_def: &mnemosyne_tables::ColumnDef,
        raw_val: Value,
        col_mention: Option<&CaptureEntityMention>,
        op_hints: &[String],
        known_text_hints: &[String],
        declared_entity_temps: &BTreeMap<TempRef, (EntryTypeName, String)>,
        resolved_temp_targets: &BTreeMap<TempRef, EntityTarget>,
        declared_row_temps: &BTreeMap<TempRef, TableSlug>,
        op_index: usize,
        clarifications: &mut Vec<ClarificationQuestion>,
        entity_question_index: &mut BTreeMap<ClarificationKey, usize>,
    ) -> Result<Value, CaptureError> {
        match &col_def.column_type {
            ColumnType::EntityRef { target_types } => {
                let text = raw_val.as_str().ok_or_else(|| {
                    CaptureError::InvalidProposal(format!(
                        "column `{}` expects an entity ID, temp_ref, or entity name",
                        col_def.name
                    ))
                })?;
                let (mention_str, col_expected_raw, extra_hints) = match col_mention {
                    Some(m) => {
                        let (m_name, m_type, m_hints) = m.parts();
                        (
                            if text.trim().is_empty() { m_name } else { text },
                            m_type,
                            m_hints,
                        )
                    }
                    None => (text, None, &[][..]),
                };
                let expected_type = if target_types.len() == 1 {
                    Some(target_types[0].clone())
                } else if let Some(raw_type) = col_expected_raw {
                    let parsed = parse_known_type(catalog, raw_type)?;
                    if !target_types.is_empty() && !target_types.contains(&parsed) {
                        return Err(CaptureError::InvalidProposal(format!(
                            "column `{}` cannot target entity type `{parsed}`",
                            col_def.name
                        )));
                    }
                    Some(parsed)
                } else {
                    None
                };
                let mut combined = merge_hints(op_hints, known_text_hints, mention_str);
                combined.extend(extra_hints.iter().cloned());

                let resolved = self
                    .resolve_mention_for_op(
                        mention_str,
                        expected_type.as_ref(),
                        &combined,
                        declared_entity_temps,
                        resolved_temp_targets,
                        op_index,
                        Some(col_def.name.as_str().to_owned()),
                        clarifications,
                        entity_question_index,
                    )
                    .await?;
                if let EntityTarget::Entry(ref id) = resolved {
                    // Validate entry exists and matches target_types.
                    let entry = self.memory.get_entry(id).await?;
                    if !target_types.is_empty() && !target_types.contains(&entry.entry_type) {
                        return Err(CaptureError::InvalidProposal(format!(
                            "column `{}` cannot reference `{}` of type `{}`",
                            col_def.name, id, entry.entry_type
                        )));
                    }
                }
                Ok(Value::String(resolved.as_str().to_owned()))
            }
            ColumnType::MultiEntityRef { target_types } => {
                let items = raw_val.as_array().ok_or_else(|| {
                    CaptureError::InvalidProposal(format!(
                        "column `{}` expects an array of entity refs",
                        col_def.name
                    ))
                })?;
                let expected_type = (target_types.len() == 1).then(|| &target_types[0]);
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    let mention_str = item.as_str().ok_or_else(|| {
                        CaptureError::InvalidProposal(format!(
                            "column `{}` items must be strings",
                            col_def.name
                        ))
                    })?;
                    let combined = merge_hints(op_hints, known_text_hints, mention_str);
                    let resolved = self
                        .resolve_mention_for_op(
                            mention_str,
                            expected_type,
                            &combined,
                            declared_entity_temps,
                            resolved_temp_targets,
                            op_index,
                            Some(col_def.name.as_str().to_owned()),
                            clarifications,
                            entity_question_index,
                        )
                        .await?;
                    out.push(Value::String(resolved.as_str().to_owned()));
                }
                Ok(Value::Array(out))
            }
            ColumnType::RowRef { target_table } => {
                let text = raw_val
                    .as_str()
                    .ok_or_else(|| {
                        CaptureError::InvalidProposal(format!(
                            "column `{}` expects a row_id or $temp_ref",
                            col_def.name
                        ))
                    })?
                    .trim();
                if text.starts_with('$') {
                    let tref = TempRef::new(text)?;
                    let Some(actual_table) = declared_row_temps.get(&tref) else {
                        return Err(CaptureError::InvalidProposal(format!(
                            "column `{}` references undeclared row temp_ref `{tref}`",
                            col_def.name
                        )));
                    };
                    if actual_table != target_table {
                        return Err(CaptureError::InvalidProposal(format!(
                            "column `{}` expects row in `{target_table}`, got `{actual_table}`",
                            col_def.name
                        )));
                    }
                    Ok(Value::String(tref.as_str().to_owned()))
                } else {
                    let cell = CellValue::from_json(col_def, &raw_val)?
                        .ok_or_else(|| CaptureError::InvalidProposal("empty row_ref".to_owned()))?;
                    if let CellValue::RowRef(ref row_id) = cell {
                        let _ = self.memory.get_row(target_table, row_id).await?;
                    }
                    Ok(cell.to_json_value())
                }
            }
            _ => {
                let cell = CellValue::from_json(col_def, &raw_val)?.ok_or_else(|| {
                    CaptureError::InvalidProposal(format!("null cell `{}`", col_def.name))
                })?;
                Ok(cell.to_json_value())
            }
        }
    }
}

fn is_auto_apply_eligible(
    changeset: &ChangeSet,
    table_map: &BTreeMap<TableSlug, TableSchema>,
) -> bool {
    if changeset.operations.is_empty() || !is_owner_direct_source(&changeset.source_kind) {
        return false;
    }
    changeset.operations.iter().all(|op| match op {
        ChangeOp::InsertRow { table, .. } | ChangeOp::UpdateRow { table, .. } => table_map
            .get(table)
            .is_some_and(|schema| schema.review_policy == TableReviewPolicy::AutoApply),
        ChangeOp::CreateEntity { .. }
        | ChangeOp::UpdateEntity { .. }
        | ChangeOp::CreateNote { .. }
        | ChangeOp::CreateTrigger { .. } => false,
    })
}

fn bind_mention_across_ops(
    operations: &mut [ChangeOp],
    table_map: &BTreeMap<TableSlug, TableSchema>,
    mention: &str,
    replacement: &str,
) {
    let norm_mention = normalize_alias(mention);
    for op in operations {
        match op {
            ChangeOp::UpdateEntity { target, .. } => {
                if let EntityTarget::Unresolved(line) = target
                    && normalize_alias(line.as_str()) == norm_mention
                    && let Ok(next) = EntityTarget::parse(replacement)
                {
                    *target = next;
                }
            }
            ChangeOp::CreateNote { body, links, .. } => {
                for link in links.iter_mut() {
                    if let EntityTarget::Unresolved(line) = link
                        && normalize_alias(line.as_str()) == norm_mention
                        && let Ok(next) = EntityTarget::parse(replacement)
                    {
                        *link = next;
                    }
                }
                *body = rewrite_mention_wikilink(body, mention, replacement);
            }
            ChangeOp::InsertRow { table, cells, .. } => {
                let Some(schema) = table_map.get(table) else {
                    continue;
                };
                for (col_name, val) in cells.iter_mut() {
                    let Some(col_def) = schema.column(col_name) else {
                        continue;
                    };
                    replace_unresolved_in_cell(col_def, val, &norm_mention, replacement);
                }
            }
            ChangeOp::UpdateRow { table, cells, .. } => {
                let Some(schema) = table_map.get(table) else {
                    continue;
                };
                for (col_name, maybe_val) in cells.iter_mut() {
                    let Some(val) = maybe_val else {
                        continue;
                    };
                    let Some(col_def) = schema.column(col_name) else {
                        continue;
                    };
                    replace_unresolved_in_cell(col_def, val, &norm_mention, replacement);
                }
            }
            ChangeOp::CreateTrigger {
                linked_entities,
                context_entity,
                condition,
                ..
            } => {
                for target in linked_entities.iter_mut() {
                    if let EntityTarget::Unresolved(line) = target
                        && normalize_alias(line.as_str()) == norm_mention
                        && let Ok(next) = EntityTarget::parse(replacement)
                    {
                        *target = next;
                    }
                }
                if let Some(EntityTarget::Unresolved(line)) = context_entity
                    && normalize_alias(line.as_str()) == norm_mention
                    && let Ok(next) = EntityTarget::parse(replacement)
                {
                    *context_entity = Some(next);
                }
                if let Some(obj) = condition.as_object_mut()
                    && let Some(raw_eid) = obj.get("entity_id").and_then(Value::as_str)
                    && normalize_alias(raw_eid) == norm_mention
                {
                    obj.insert(
                        "entity_id".to_owned(),
                        Value::String(replacement.to_owned()),
                    );
                }
            }
            _ => {}
        }
    }
}

fn replace_unresolved_in_cell(
    col_def: &mnemosyne_tables::ColumnDef,
    val: &mut Value,
    norm_mention: &str,
    replacement: &str,
) {
    match &col_def.column_type {
        ColumnType::EntityRef { .. } => {
            if let Some(s) = val.as_str()
                && normalize_alias(s) == norm_mention
            {
                *val = Value::String(replacement.to_owned());
            }
        }
        ColumnType::MultiEntityRef { .. } => {
            if let Some(items) = val.as_array_mut() {
                for item in items {
                    if let Some(s) = item.as_str()
                        && normalize_alias(s) == norm_mention
                    {
                        *item = Value::String(replacement.to_owned());
                    }
                }
            }
        }
        _ => {}
    }
}

fn rewrite_mention_wikilink(body: &str, mention: &str, target_id: &str) -> String {
    let norm_mention = normalize_alias(mention);
    rewrite_links(body, |target| {
        (normalize_alias(target) == norm_mention).then(|| target_id.to_owned())
    })
}

fn collect_temp_ref_names(operations: &[ChangeOp]) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    for op in operations {
        match op {
            ChangeOp::CreateEntity {
                temp_ref: Some(t), ..
            }
            | ChangeOp::CreateNote {
                temp_ref: Some(t), ..
            }
            | ChangeOp::InsertRow {
                temp_ref: Some(t), ..
            } => {
                names.insert(t.as_str().to_owned());
            }
            _ => {}
        }
    }
    names
}

fn fresh_temp_ref(entry_type: &EntryTypeName, used: &mut BTreeSet<String>) -> TempRef {
    for n in 1usize.. {
        let candidate = format!("$new_{}_{n}", entry_type.as_str().replace('.', "_"));
        if used.insert(candidate.clone())
            && let Ok(tref) = TempRef::new(&candidate)
        {
            return tref;
        }
    }
    unreachable!("infinite counter")
}

fn format_entity_types(candidates: &[EntityCandidate]) -> String {
    let types: BTreeSet<String> = candidates
        .iter()
        .map(|candidate| format!("`{}`", candidate.entry_type))
        .collect();
    types.into_iter().collect::<Vec<_>>().join(", ")
}

#[allow(clippy::too_many_arguments)]
fn record_ambiguous_question(
    mention: &str,
    expected_type: Option<&EntryTypeName>,
    candidates: Vec<EntityCandidate>,
    prompt: String,
    op_index: usize,
    field: Option<String>,
    clarifications: &mut Vec<ClarificationQuestion>,
    entity_question_index: &mut BTreeMap<ClarificationKey, usize>,
) {
    let mut candidate_ids: Vec<EntryId> = candidates.iter().map(|c| c.entry_id.clone()).collect();
    candidate_ids.sort();
    let key = ClarificationKey::Ambiguous(normalize_alias(mention), candidate_ids);
    if let std::collections::btree_map::Entry::Vacant(entry) = entity_question_index.entry(key) {
        let q_idx = clarifications.len();
        entry.insert(q_idx);
        clarifications.push(ClarificationQuestion {
            question_id: format!("q_{q_idx}"),
            op_index,
            field,
            prompt,
            kind: ClarificationKind::AmbiguousEntity {
                mention: mention.to_owned(),
                expected_type: expected_type.cloned(),
                candidates: candidates
                    .into_iter()
                    .map(clarification_option_from_candidate)
                    .collect(),
            },
            answer: None,
        });
    }
}

fn rewrite_resolved_temp_links(
    body: &str,
    resolved_temp_targets: &BTreeMap<TempRef, EntityTarget>,
) -> String {
    let mut out = body.to_owned();
    for (tref, target) in resolved_temp_targets {
        let replacement = target.as_str();
        if replacement == tref.as_str() {
            continue;
        }
        out = rewrite_links(&out, |raw_target| {
            (raw_target.trim() == tref.as_str()).then(|| replacement.to_owned())
        });
    }
    out
}

fn clarification_option_from_candidate(candidate: EntityCandidate) -> ClarificationOption {
    let mut details = vec![candidate.entry_type.to_string()];
    if let Some(org) = candidate
        .fields
        .get("org")
        .or_else(|| candidate.fields.get("organization"))
        .and_then(Value::as_str)
    {
        details.push(org.to_owned());
    }
    if let Some(role) = candidate.fields.get("role").and_then(Value::as_str) {
        details.push(role.to_owned());
    }
    if let Some(phone) = candidate.fields.get("phone").and_then(Value::as_str) {
        details.push(phone.to_owned());
    }
    let detail = Some(details.join(", "));
    ClarificationOption {
        entry_id: candidate.entry_id,
        label: candidate.title,
        detail,
    }
}

fn merge_hints(op_hints: &[String], known_text_hints: &[String], mention: &str) -> Vec<String> {
    let norm_mention = normalize_alias(mention);
    let mut merged = Vec::new();
    for hint in op_hints.iter().chain(known_text_hints.iter()) {
        let norm_hint = normalize_alias(hint);
        if !norm_hint.is_empty() && norm_hint != norm_mention && !merged.contains(hint) {
            merged.push(hint.clone());
        }
    }
    merged
}

fn collect_declared_temp_refs(
    candidates: &[(CaptureCandidateOp, Vec<String>)],
) -> Result<DeclaredTempRefs, CaptureError> {
    let mut entity_temps = BTreeMap::new();
    let mut row_temps = BTreeMap::new();
    for (op, _) in candidates {
        match op {
            CaptureCandidateOp::CreateEntity {
                temp_ref: Some(raw),
                entry_type,
                title,
                ..
            }
            | CaptureCandidateOp::CreateNote {
                temp_ref: Some(raw),
                entry_type,
                title,
                ..
            } => {
                let tref = TempRef::new(raw)?;
                if entity_temps.contains_key(&tref) || row_temps.contains_key(&tref) {
                    return Err(CaptureError::InvalidProposal(format!(
                        "duplicate temp_ref `{tref}`"
                    )));
                }
                entity_temps.insert(
                    tref,
                    (EntryTypeName::new(entry_type)?, normalize_alias(title)),
                );
            }
            CaptureCandidateOp::InsertRow {
                temp_ref: Some(raw),
                table,
                ..
            } => {
                let tref = TempRef::new(raw)?;
                if entity_temps.contains_key(&tref) || row_temps.contains_key(&tref) {
                    return Err(CaptureError::InvalidProposal(format!(
                        "duplicate temp_ref `{tref}`"
                    )));
                }
                row_temps.insert(tref, TableSlug::new(table)?);
            }
            _ => {}
        }
    }
    Ok((entity_temps, row_temps))
}

fn parse_extractable_type(
    catalog: &EntryTypeCatalog,
    raw: &str,
) -> Result<EntryTypeName, CaptureError> {
    let name = EntryTypeName::new(raw)?;
    let Some(def) = catalog.get(name.as_str()) else {
        return Err(CaptureError::InvalidProposal(format!(
            "unknown entry type `{name}`"
        )));
    };
    if !def.extractable {
        return Err(CaptureError::InvalidProposal(format!(
            "entry type `{name}` is not extractable"
        )));
    }
    Ok(name)
}

fn parse_known_type(catalog: &EntryTypeCatalog, raw: &str) -> Result<EntryTypeName, CaptureError> {
    let name = EntryTypeName::new(raw)?;
    if catalog.get(name.as_str()).is_none() {
        return Err(CaptureError::InvalidProposal(format!(
            "unknown entry type `{name}`"
        )));
    }
    Ok(name)
}

fn parse_entry_fields(
    raw: BTreeMap<String, Value>,
) -> Result<BTreeMap<FieldName, Value>, CaptureError> {
    let mut out = BTreeMap::new();
    for (k, v) in raw {
        if !v.is_null() {
            out.insert(FieldName::new(&k)?, v);
        }
    }
    Ok(out)
}

fn parse_aliases(raw: Vec<String>) -> Result<Vec<EntityAlias>, CaptureError> {
    raw.into_iter()
        .map(|s| EntityAlias::new(&s).map_err(CaptureError::from))
        .collect()
}

fn resolve_attribution(
    claimed: &str,
    speaker: Option<&str>,
    owner_names: &[String],
) -> Result<ClaimAttribution, CaptureError> {
    let claimed: ClaimAttribution = claimed
        .parse()
        .map_err(|err| CaptureError::InvalidProposal(format!("{err}")))?;
    if claimed.is_inferred() || owner_names.is_empty() {
        return Ok(claimed);
    }
    let Some(speaker) = speaker.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(claimed);
    };
    let norm_speaker = normalize_for_matching(speaker);
    let spoken_by_owner = owner_names.iter().any(|owner| {
        let owner = normalize_for_matching(owner);
        !owner.is_empty()
            && (norm_speaker == owner || norm_speaker.split(' ').any(|word| word == owner))
    });
    Ok(if spoken_by_owner {
        ClaimAttribution::StatedByOwner
    } else {
        ClaimAttribution::StatedByOther
    })
}

fn candidate_confidence(op: &CaptureCandidateOp) -> Option<f64> {
    match op {
        CaptureCandidateOp::CreateEntity { confidence, .. }
        | CaptureCandidateOp::UpdateEntity { confidence, .. }
        | CaptureCandidateOp::CreateNote { confidence, .. }
        | CaptureCandidateOp::InsertRow { confidence, .. }
        | CaptureCandidateOp::UpdateRow { confidence, .. }
        | CaptureCandidateOp::CreateTrigger { confidence, .. } => *confidence,
    }
}

fn candidate_quotes(op: &CaptureCandidateOp) -> &[String] {
    match op {
        CaptureCandidateOp::CreateEntity { quotes, .. }
        | CaptureCandidateOp::UpdateEntity { quotes, .. }
        | CaptureCandidateOp::CreateNote { quotes, .. }
        | CaptureCandidateOp::InsertRow { quotes, .. }
        | CaptureCandidateOp::UpdateRow { quotes, .. }
        | CaptureCandidateOp::CreateTrigger { quotes, .. } => quotes,
    }
}

fn verify_quotes(part_text: &str, quotes: &[String]) -> Vec<String> {
    let searchable = normalize_for_matching(part_text);
    quotes
        .iter()
        .map(|quote| quote.trim())
        .filter(|quote| !quote.is_empty() && quote.chars().count() <= MAX_QUOTE_CHARS)
        .filter(|quote| searchable.contains(&normalize_for_matching(quote)))
        .take(MAX_QUOTES)
        .map(ToOwned::to_owned)
        .collect()
}

fn check_candidate_secrets(op: &CaptureCandidateOp) -> Result<(), CaptureError> {
    let mut texts: Vec<String> = Vec::new();
    match op {
        CaptureCandidateOp::CreateEntity {
            title,
            body,
            fields,
            aliases,
            quotes,
            ..
        } => {
            texts.push(title.clone());
            texts.push(body.clone());
            texts.extend(aliases.iter().cloned());
            texts.extend(quotes.iter().cloned());
            collect_json_strings(fields, &mut texts);
        }
        CaptureCandidateOp::UpdateEntity {
            mention,
            body_append,
            fields,
            add_aliases,
            quotes,
            ..
        } => {
            texts.push(mention.clone());
            if let Some(b) = body_append {
                texts.push(b.clone());
            }
            texts.extend(add_aliases.iter().cloned());
            texts.extend(quotes.iter().cloned());
            for val in fields.values().flatten() {
                collect_json_value_strings(val, &mut texts);
            }
        }
        CaptureCandidateOp::CreateNote {
            title,
            body,
            fields,
            quotes,
            ..
        } => {
            texts.push(title.clone());
            texts.push(body.clone());
            texts.extend(quotes.iter().cloned());
            collect_json_strings(fields, &mut texts);
        }
        CaptureCandidateOp::InsertRow { cells, quotes, .. } => {
            texts.extend(quotes.iter().cloned());
            collect_json_strings(cells, &mut texts);
        }
        CaptureCandidateOp::UpdateRow { cells, quotes, .. } => {
            texts.extend(quotes.iter().cloned());
            for val in cells.values().flatten() {
                collect_json_value_strings(val, &mut texts);
            }
        }
        CaptureCandidateOp::CreateTrigger {
            title,
            body,
            quotes,
            ..
        } => {
            texts.push(title.clone());
            if let Some(b) = body {
                texts.push(b.clone());
            }
            texts.extend(quotes.iter().cloned());
        }
    }
    let joined = texts.join("\n");
    if let Some(kind) = find_secret(&joined) {
        return Err(CaptureError::InvalidProposal(format!(
            "extracted operation contains {kind}; refusing"
        )));
    }
    Ok(())
}

fn collect_json_strings(map: &BTreeMap<String, Value>, out: &mut Vec<String>) {
    for val in map.values() {
        collect_json_value_strings(val, out);
    }
}

fn collect_json_value_strings(val: &Value, out: &mut Vec<String>) {
    match val {
        Value::String(s) => out.push(s.clone()),
        Value::Array(items) => {
            for item in items {
                collect_json_value_strings(item, out);
            }
        }
        Value::Object(obj) => {
            for v in obj.values() {
                collect_json_value_strings(v, out);
            }
        }
        _ => {}
    }
}

fn format_column_type(column_type: &ColumnType) -> String {
    match column_type {
        ColumnType::Text => "text".to_owned(),
        ColumnType::Integer => "integer".to_owned(),
        ColumnType::Decimal { scale } => format!("decimal(scale={scale})"),
        ColumnType::Money {
            default_currency: Some(curr),
        } => format!("money({curr})"),
        ColumnType::Money {
            default_currency: None,
        } => "money".to_owned(),
        ColumnType::Bool => "bool".to_owned(),
        ColumnType::Date => "date(YYYY-MM-DD)".to_owned(),
        ColumnType::DateTime => "datetime(RFC3339)".to_owned(),
        ColumnType::Enum { values } => format!("enum({})", values.join(",")),
        ColumnType::EntityRef { target_types } => {
            if target_types.is_empty() {
                "entity_ref".to_owned()
            } else {
                let types: Vec<&str> = target_types.iter().map(|t| t.as_str()).collect();
                format!("entity_ref({})", types.join("|"))
            }
        }
        ColumnType::RowRef { target_table } => format!("row_ref({target_table})"),
        ColumnType::MultiEntityRef { target_types } => {
            if target_types.is_empty() {
                "multi_entity_ref".to_owned()
            } else {
                let types: Vec<&str> = target_types.iter().map(|t| t.as_str()).collect();
                format!("multi_entity_ref({})", types.join("|"))
            }
        }
        ColumnType::Attachment => "attachment".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use mnemosyne_core::{ClaimAttribution, LifecycleStatus, seed_types};
    use mnemosyne_llm::{ModelRouter, ScriptedChatModel};
    use mnemosyne_store::NewEntry;
    use mnemosyne_tables::{
        ColumnDef, ColumnName, ColumnType, CurrencyCode, TableReviewPolicy, TableSchemaFields,
        TableStatus,
    };
    use serde_json::json;

    use super::*;

    async fn test_env(
        scripted_answers: Vec<String>,
    ) -> (tempfile::TempDir, Arc<MemoryStore>, CapturePipeline) {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(MemoryStore::open_in_memory().await.unwrap());
        store.migrate().await.unwrap();
        let raw = Arc::new(RawArchive::open(&dir.path().join("raw")).unwrap());
        let chat: Arc<dyn mnemosyne_llm::ChatModel> =
            Arc::new(ScriptedChatModel::new("scripted/test", scripted_answers));
        let router = ModelRouter::default().with_chat_model(LlmTask::Capture, chat, true);
        let pipeline = CapturePipeline::new(
            Some(raw),
            router,
            store.clone(),
            CaptureSettings::default(),
            EntryTypeCatalog::new(seed_types()),
        );
        (dir, store, pipeline)
    }

    #[tokio::test]
    async fn secret_scan_rejects_before_llm_or_db() {
        let (_dir, _store, pipeline) = test_env(vec![]).await;
        let err = pipeline
            .capture(CaptureInput {
                source_kind: "cli".to_owned(),
                source_reference: "s1".to_owned(),
                format: SourceFormat::Text,
                payload: b"API key ghp_abcdefghijklmnopqrstuvwxyz0123456789".to_vec(),
                attachment_refs: Vec::new(),
                captured_at: Utc::now(),
                owner_names: Vec::new(),
                instructions: None,
                sensitive: false,
                auto_apply_hint: None,
            })
            .await
            .unwrap_err();
        assert!(matches!(err, CaptureError::InvalidSource(_)));
    }

    #[tokio::test]
    async fn missing_required_column_triggers_clarification_and_resolves() {
        let salary_answer = json!({
            "summary": "Aram raise to $120k",
            "operations": [{
                "op": "insert_row",
                "table": "salary-history",
                "cells": { "person_id": "Aram", "amount": 120000 },
                "quotes": ["Aram got a raise to $120k"]
            }]
        })
        .to_string();
        let (_dir, store, pipeline) = test_env(vec![salary_answer]).await;
        let catalog = EntryTypeCatalog::new(seed_types());
        let aram = store
            .create_entry(
                NewEntry {
                    slug: None,
                    entry_type: EntryTypeName::new("person").unwrap(),
                    title: Line::new("Aram").unwrap(),
                    status: LifecycleStatus::Active,
                    sensitive: false,
                    attribution: ClaimAttribution::StatedByOwner,
                    author: None,
                    stale_after: None,
                    fields: BTreeMap::new(),
                    sources: Vec::new(),
                    aliases: Vec::new(),
                    body: String::new(),
                    recorded_at: None,
                    valid_from: None,
                },
                &catalog,
                None,
            )
            .await
            .unwrap();
        store
            .create_table(
                TableSchema::from_fields(TableSchemaFields {
                    slug: TableSlug::new("salary-history").unwrap(),
                    title: Line::new("Salary History").unwrap(),
                    description: String::new(),
                    sensitive: true,
                    review_policy: TableReviewPolicy::PendingReview,
                    status: TableStatus::Active,
                    columns: vec![
                        ColumnDef {
                            name: ColumnName::new("person_id").unwrap(),
                            column_type: ColumnType::EntityRef {
                                target_types: vec![EntryTypeName::new("person").unwrap()],
                            },
                            required: true,
                            deprecated: false,
                            default_value: None,
                            description: None,
                        },
                        ColumnDef {
                            name: ColumnName::new("amount").unwrap(),
                            column_type: ColumnType::Money {
                                default_currency: Some(CurrencyCode::new("USD").unwrap()),
                            },
                            required: true,
                            deprecated: false,
                            default_value: None,
                            description: None,
                        },
                        ColumnDef {
                            name: ColumnName::new("valid_from").unwrap(),
                            column_type: ColumnType::Date,
                            required: true,
                            deprecated: false,
                            default_value: None,
                            description: None,
                        },
                    ],
                })
                .unwrap(),
            )
            .await
            .unwrap();

        let cs = pipeline
            .capture(CaptureInput {
                source_kind: "cli".to_owned(),
                source_reference: "c1".to_owned(),
                format: SourceFormat::Text,
                payload: b"Aram got a raise to $120k".to_vec(),
                attachment_refs: Vec::new(),
                captured_at: Utc::now(),
                owner_names: Vec::new(),
                instructions: None,
                sensitive: false,
                auto_apply_hint: None,
            })
            .await
            .unwrap();
        assert_eq!(cs.status, ChangeSetStatus::NeedsClarification);
        assert_eq!(cs.clarifications.len(), 1);
        assert!(matches!(
            cs.clarifications[0].kind,
            ClarificationKind::MissingField { ref field, .. } if field == "valid_from"
        ));

        let resolved = pipeline
            .resolve_changeset(
                &cs.id,
                vec![ClarificationResponse {
                    question_id: cs.clarifications[0].question_id.clone(),
                    answer: ClarificationAnswer::ProvideField {
                        value: json!("2026-03-01"),
                    },
                }],
            )
            .await
            .unwrap();
        assert_eq!(resolved.status, ChangeSetStatus::PendingReview);
        let committed = pipeline.commit_changeset(&cs.id, None).await.unwrap();
        assert_eq!(committed.status, ChangeSetStatus::Applied);
        let dossier = store.entity_dossier(&aram.entry_id).await.unwrap();
        assert_eq!(dossier.table_slices[0].rows.len(), 1);
    }

    struct RecordingEmbedder(std::sync::Mutex<Vec<String>>);

    impl EmbeddingModel for RecordingEmbedder {
        fn describe(&self) -> String {
            "recording".to_owned()
        }

        fn embed_batch<'a>(
            &'a self,
            texts: &'a [String],
        ) -> mnemosyne_llm::LlmFuture<'a, Vec<Vec<f32>>> {
            Box::pin(async move {
                self.0.lock().unwrap().extend(texts.iter().cloned());
                Ok(texts.iter().map(|_| vec![1.0, 0.0, 0.0, 0.0]).collect())
            })
        }
    }

    #[tokio::test]
    async fn sensitive_capture_requires_allow_sensitive_chat_and_skips_untrusted_embedder() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(MemoryStore::open_in_memory().await.unwrap());
        store.migrate().await.unwrap();
        let raw = Arc::new(RawArchive::open(&dir.path().join("raw")).unwrap());
        let note_answer = json!({
            "summary": "Sensitive health note",
            "operations": [{
                "op": "create_note",
                "entry_type": "event",
                "title": "Health appointment",
                "body": "Medical checkup details.",
                "attribution": "stated-by-owner",
                "quotes": ["Medical checkup"]
            }]
        })
        .to_string();
        let untrusted_chat: Arc<dyn mnemosyne_llm::ChatModel> =
            Arc::new(ScriptedChatModel::new("untrusted", [note_answer.clone()]));
        let untrusted_embed = Arc::new(RecordingEmbedder(std::sync::Mutex::new(Vec::new())));

        // Capture with untrusted chat + untrusted embed fails at capture step.
        let pipeline_untrusted = CapturePipeline::new(
            Some(raw.clone()),
            ModelRouter::default()
                .with_chat_model(LlmTask::Capture, untrusted_chat, false)
                .with_embedder(untrusted_embed.clone(), false),
            store.clone(),
            CaptureSettings::default(),
            EntryTypeCatalog::new(seed_types()),
        );
        let err = pipeline_untrusted
            .capture(CaptureInput {
                source_kind: "cli".to_owned(),
                source_reference: "s-deny".to_owned(),
                format: SourceFormat::Text,
                payload: b"Medical checkup tomorrow.".to_vec(),
                attachment_refs: Vec::new(),
                captured_at: Utc::now(),
                owner_names: Vec::new(),
                instructions: None,
                sensitive: true,
                auto_apply_hint: None,
            })
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            CaptureError::Llm(mnemosyne_llm::LlmError::SensitiveModelRequired)
        ));

        // With trusted capture chat + untrusted embedder, capture succeeds and skips embedding!
        let trusted_chat: Arc<dyn mnemosyne_llm::ChatModel> =
            Arc::new(ScriptedChatModel::new("trusted", [note_answer]));
        let pipeline_trusted = CapturePipeline::new(
            Some(raw),
            ModelRouter::default()
                .with_chat_model(LlmTask::Capture, trusted_chat, true)
                .with_embedder(untrusted_embed.clone(), false),
            store.clone(),
            CaptureSettings::default(),
            EntryTypeCatalog::new(seed_types()),
        );
        let cs = pipeline_trusted
            .capture(CaptureInput {
                source_kind: "cli".to_owned(),
                source_reference: "s-ok".to_owned(),
                format: SourceFormat::Text,
                payload: b"Medical checkup tomorrow.".to_vec(),
                attachment_refs: Vec::new(),
                captured_at: Utc::now(),
                owner_names: Vec::new(),
                instructions: None,
                sensitive: true,
                auto_apply_hint: None,
            })
            .await
            .unwrap();
        assert_eq!(cs.status, ChangeSetStatus::PendingReview);
        assert!(matches!(
            cs.operations[0],
            ChangeOp::CreateNote {
                sensitive: true,
                ..
            }
        ));
        let committed = pipeline_trusted
            .commit_changeset(&cs.id, None)
            .await
            .unwrap();
        assert_eq!(committed.status, ChangeSetStatus::Applied);
        assert!(
            untrusted_embed.0.lock().unwrap().is_empty(),
            "untrusted embedder must not receive sensitive capture text"
        );
    }

    #[tokio::test]
    async fn bare_unknown_entity_mention_yields_none_proposed_type_and_resolves_any_type() {
        let answer = json!({
            "summary": "Note referencing Ephen",
            "operations": [{
                "op": "create_note",
                "entry_type": "concept",
                "title": "Ephen note",
                "body": "Working with [[Ephen]].",
                "entity_mentions": ["Ephen"],
                "quotes": ["Working with Ephen."]
            }]
        })
        .to_string();
        let (_dir, store, pipeline) = test_env(vec![answer]).await;

        let cs = pipeline
            .capture(CaptureInput {
                source_kind: "cli".to_owned(),
                source_reference: "bare-mention".to_owned(),
                format: SourceFormat::Text,
                payload: b"Working with Ephen.".to_vec(),
                attachment_refs: Vec::new(),
                captured_at: Utc::now(),
                owner_names: Vec::new(),
                instructions: None,
                sensitive: false,
                auto_apply_hint: None,
            })
            .await
            .unwrap();
        assert_eq!(cs.status, ChangeSetStatus::NeedsClarification);
        assert_eq!(cs.clarifications.len(), 1);
        assert_eq!(
            cs.clarifications[0].prompt,
            "No existing entity named `Ephen` found; pick a type to create it, or skip?"
        );
        assert_eq!(
            cs.clarifications[0].kind,
            ClarificationKind::ConfirmNewEntity {
                mention: "Ephen".to_owned(),
                proposed_type: None,
            }
        );

        // Resolving without an entry_type when proposed_type is None fails cleanly.
        let missing_type_err = pipeline
            .resolve_changeset(
                &cs.id,
                vec![ClarificationResponse {
                    question_id: cs.clarifications[0].question_id.clone(),
                    answer: ClarificationAnswer::CreateNewEntity {
                        title: None,
                        entry_type: None,
                    },
                }],
            )
            .await
            .unwrap_err();
        assert!(matches!(missing_type_err, CaptureError::InvalidProposal(_)));

        // Resolving with entry_type: "organization" creates an organization entity.
        let resolved = pipeline
            .resolve_changeset(
                &cs.id,
                vec![ClarificationResponse {
                    question_id: cs.clarifications[0].question_id.clone(),
                    answer: ClarificationAnswer::CreateNewEntity {
                        title: Some(Line::new("Ephen").unwrap()),
                        entry_type: Some(EntryTypeName::new("organization").unwrap()),
                    },
                }],
            )
            .await
            .unwrap();
        assert_eq!(resolved.status, ChangeSetStatus::PendingReview);
        let committed = pipeline.commit_changeset(&cs.id, None).await.unwrap();
        assert_eq!(committed.status, ChangeSetStatus::Applied);

        let ephen = store.resolve_entity("Ephen", None).await.unwrap();
        match ephen {
            ResolveEntityOutcome::Exact { entity } => {
                assert_eq!(entity.entry_type.as_str(), "organization");
                assert_eq!(entity.title, "Ephen");
            }
            other => panic!("expected Exact organization entity, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn capture_dedups_same_type_create_entity_and_prompts_cross_type() {
        let same_type_answer = json!({
            "summary": "Update existing Ephen org",
            "operations": [
                {
                    "op": "create_entity",
                    "temp_ref": "$ephen",
                    "entry_type": "organization",
                    "title": "Ephen",
                    "body": "Builds local home automation.",
                    "quotes": ["Ephen builds local home automation."]
                },
                {
                    "op": "create_entity",
                    "entry_type": "organization",
                    "title": "Ephen",
                    "body": "Based in Yerevan.",
                    "quotes": ["Ephen is based in Yerevan."]
                }
            ]
        })
        .to_string();

        let cross_type_answer = json!({
            "summary": "Proposed Ephen as project",
            "operations": [
                {
                    "op": "create_entity",
                    "entry_type": "project",
                    "title": "Ephen",
                    "body": "Embedded firmware project.",
                    "quotes": ["Ephen embedded firmware project."]
                }
            ]
        })
        .to_string();

        let (_dir, store, pipeline) = test_env(vec![same_type_answer, cross_type_answer]).await;
        let catalog = pipeline.entry_types();
        let existing_ephen = store
            .create_entry(
                mnemosyne_store::NewEntry {
                    slug: None,
                    entry_type: EntryTypeName::new("organization").unwrap(),
                    title: Line::new("Ephen").unwrap(),
                    status: mnemosyne_core::LifecycleStatus::Active,
                    sensitive: false,
                    attribution: ClaimAttribution::StatedByOwner,
                    author: None,
                    stale_after: None,
                    fields: BTreeMap::new(),
                    sources: Vec::new(),
                    aliases: Vec::new(),
                    body: "Existing org.".to_owned(),
                    recorded_at: None,
                    valid_from: None,
                },
                &catalog,
                None,
            )
            .await
            .unwrap();

        // 1. Same-type create_entity becomes UpdateEntity targeting existing Ephen.
        let cs1 = pipeline
            .capture(CaptureInput {
                source_kind: "web".to_owned(),
                source_reference: "dedup-1".to_owned(),
                format: SourceFormat::Text,
                payload: b"Ephen builds local home automation. Ephen is based in Yerevan.".to_vec(),
                attachment_refs: Vec::new(),
                captured_at: Utc::now(),
                owner_names: Vec::new(),
                instructions: None,
                sensitive: false,
                auto_apply_hint: Some(false),
            })
            .await
            .unwrap();
        assert_eq!(cs1.status, ChangeSetStatus::PendingReview);
        assert_eq!(cs1.operations.len(), 2);
        for op in &cs1.operations {
            match op {
                ChangeOp::UpdateEntity { target, .. } => {
                    assert_eq!(
                        target,
                        &EntityTarget::Entry(existing_ephen.entry_id.clone())
                    );
                }
                other => panic!("expected UpdateEntity, got {other:?}"),
            }
        }

        // 2. Different-type create_entity prompts AmbiguousEntity and allows selecting existing org.
        let cs2 = pipeline
            .capture(CaptureInput {
                source_kind: "web".to_owned(),
                source_reference: "dedup-2".to_owned(),
                format: SourceFormat::Text,
                payload: b"Ephen embedded firmware project.".to_vec(),
                attachment_refs: Vec::new(),
                captured_at: Utc::now(),
                owner_names: Vec::new(),
                instructions: None,
                sensitive: false,
                auto_apply_hint: Some(false),
            })
            .await
            .unwrap();
        assert_eq!(cs2.status, ChangeSetStatus::NeedsClarification);
        assert_eq!(cs2.clarifications.len(), 1);
        match &cs2.clarifications[0].kind {
            ClarificationKind::AmbiguousEntity {
                mention,
                expected_type,
                candidates,
            } => {
                assert_eq!(mention, "Ephen");
                assert_eq!(
                    expected_type.as_ref().map(|ty| ty.as_str()),
                    Some("project")
                );
                assert_eq!(candidates.len(), 1);
                assert_eq!(candidates[0].entry_id, existing_ephen.entry_id);
                assert_eq!(candidates[0].detail.as_deref(), Some("organization"));
            }
            other => panic!("expected AmbiguousEntity, got {other:?}"),
        }

        let resolved = pipeline
            .resolve_changeset(
                &cs2.id,
                vec![ClarificationResponse {
                    question_id: cs2.clarifications[0].question_id.clone(),
                    answer: ClarificationAnswer::SelectEntity {
                        entry_id: existing_ephen.entry_id.clone(),
                    },
                }],
            )
            .await
            .unwrap();
        assert_eq!(resolved.status, ChangeSetStatus::PendingReview);
        let committed = pipeline.commit_changeset(&cs2.id, None).await.unwrap();
        assert_eq!(committed.status, ChangeSetStatus::Applied);
        let updated = store.get_entry(&existing_ephen.entry_id).await.unwrap();
        assert!(updated.body.contains("Embedded firmware project."));
    }
}
