//! Query & Analysis Planner (`ask_world` / `analyze_world`) with explicit
//! routes (`Plan`, `Ask`, `Analyze`) and owner-controlled sensitivity filtering.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{NaiveDate, Utc};
use mnemosyne_core::{ColumnName, EntryId, EntryTypeCatalog, RowId};
use mnemosyne_llm::analyze::{
    EntityLookup, PlannerBriefingScope, PlannerContext, PlannerTable, RetrievalPlan,
    SynthesisContext, parse_retrieval_plan, parse_synthesis_answer, plan_retrieval_request,
    synthesize_request,
};
use mnemosyne_llm::capture::{CaptureEntityType, CaptureTableColumn};
use mnemosyne_llm::{ChatModel, LlmError, LlmTask};
use mnemosyne_notify::{BriefingReport, BriefingScope, TriggerCondition};
use mnemosyne_store::{EntityDossier, EntryRecord, ResolveEntityOutcome, SearchQuery};
use mnemosyne_tables::{
    ColumnOrSystem, ColumnRef, ColumnType, FilterSpec, JoinKind, JoinSpec, QueryLimit, QuerySpec,
    SelectExpr, SystemColumn, TableSchema, TableSlug,
};
use serde_json::{Value, json};

use super::MnemosyneService;
use crate::api_types::{
    AnalyzeFields, AnalyzeRequest, AskRequest, Citation, EntityDossierResponse, EntryView,
    RawRetrievalResults, RawTableQueryResult, RetrievalSummary, SearchHitView, TableQueryResponse,
    WorldAnalysisResponse,
};
use crate::error::ServerError;

const MAX_COMPANION_ROW_CITATIONS: u16 = 500;
const MAX_PATTERN_ENTRIES: usize = 200;

/// Returns `true` if any retrieved table has `sensitive: true` OR any
/// retrieved OKF entry has `sensitive: true` or `entry_type == "sensitive"`.
pub fn is_sensitive_data_present(tables: &[&TableSchema], entries: &[&EntryRecord]) -> bool {
    tables.iter().any(|table| table.sensitive)
        || entries
            .iter()
            .any(|entry| entry.sensitive || entry.entry_type.as_str() == "sensitive")
}

#[derive(Default)]
struct RetrievedBundle {
    raw_results: RawRetrievalResults,
    summary: RetrievalSummary,
    touched_tables: BTreeMap<TableSlug, TableSchema>,
    retrieved_entries: BTreeMap<EntryId, EntryRecord>,
    citations: BTreeMap<String, Citation>,
    extra_sensitive: bool,
    prompt_sections: Vec<String>,
}

impl RetrievedBundle {
    fn register_entry(&mut self, entry: EntryRecord) {
        let key = format!("entry:{}", entry.entry_id);
        self.citations
            .entry(key)
            .or_insert_with(|| Citation::Entry {
                id: entry.entry_id.clone(),
                title: entry.title.clone(),
                entry_type: entry.entry_type.to_string(),
            });
        if entry.sensitive || entry.entry_type.as_str() == "sensitive" {
            self.extra_sensitive = true;
        }
        self.retrieved_entries
            .entry(entry.entry_id.clone())
            .or_insert(entry);
    }

    fn register_row(&mut self, row_id: RowId, table: TableSlug, label: Option<String>) {
        let key = format!("row:{row_id}");
        self.citations.entry(key).or_insert(Citation::Row {
            id: row_id,
            table,
            label,
        });
    }

    fn register_table_schema(&mut self, schema: TableSchema) {
        self.touched_tables
            .entry(schema.slug.clone())
            .or_insert(schema);
    }

    fn is_sensitive(&self) -> bool {
        let tables: Vec<&TableSchema> = self.touched_tables.values().collect();
        let entries: Vec<&EntryRecord> = self.retrieved_entries.values().collect();
        self.extra_sensitive || is_sensitive_data_present(&tables, &entries)
    }

    fn all_citations(&self) -> Vec<Citation> {
        self.citations.values().cloned().collect()
    }
}

impl MnemosyneService {
    pub async fn ask_world(
        &self,
        raw_token: Option<&str>,
        request: AskRequest,
    ) -> Result<WorldAnalysisResponse, ServerError> {
        self.authenticate(raw_token)?;
        let runtime = self.runtime();
        let today = Utc::now().date_naive();

        // Step 1: Load live Schema Catalog (EntryTypes + active TableSchemas).
        let all_tables = self.memory.list_tables(true).await?;
        let table_map: BTreeMap<TableSlug, TableSchema> = all_tables
            .into_iter()
            .map(|rec| (rec.schema.slug.clone(), rec.schema))
            .collect();
        let active_tables: Vec<&TableSchema> = table_map
            .values()
            .filter(|schema| schema.status == mnemosyne_tables::TableStatus::Active)
            .collect();

        // Step 2: Planner LLM call (nonce-fenced, structured JSON RetrievalPlan).
        let query_sensitive = request.sensitive.unwrap_or(false);
        let planner_model = runtime.router.chat_for(LlmTask::Plan, query_sensitive)?;
        let planner_request = build_planner_request(
            &runtime.catalog,
            &active_tables,
            today,
            request.as_of,
            request.question.as_str(),
            runtime.settings.instructions.assistant.as_deref(),
        );
        let planner_reply = planner_model.complete(&planner_request).await?;
        let plan = parse_retrieval_plan(&planner_reply.text)?;

        // Step 3: Execute RetrievalPlan deterministically against MemoryStore.
        let mut bundle = RetrievedBundle::default();
        let as_of = request.as_of.unwrap_or(today);
        self.execute_retrieval_plan(&plan, &table_map, as_of, query_sensitive, &mut bundle)
            .await?;

        if bundle.retrieved_entries.is_empty()
            && bundle.summary.table_rows_returned == 0
            && bundle.prompt_sections.is_empty()
        {
            self.run_and_record_search(
                request.question.as_str(),
                Vec::new(),
                None,
                10,
                as_of,
                query_sensitive,
                &mut bundle,
            )
            .await?;
        }

        // Step 4 & 5: Privacy gate + Synthesizer LLM call (or raw fallback).
        self.synthesize_or_fallback(
            &runtime,
            LlmTask::Ask,
            request.question.as_str(),
            today,
            query_sensitive,
            request.allow_raw_fallback,
            bundle,
        )
        .await
    }

    pub async fn analyze_world(
        &self,
        raw_token: Option<&str>,
        request: AnalyzeRequest,
    ) -> Result<WorldAnalysisResponse, ServerError> {
        self.authenticate(raw_token)?;
        let runtime = self.runtime();
        let today = Utc::now().date_naive();
        let all_tables = self.memory.list_tables(true).await?;
        let table_map: BTreeMap<TableSlug, TableSchema> = all_tables
            .into_iter()
            .map(|rec| (rec.schema.slug.clone(), rec.schema))
            .collect();

        let mut bundle = RetrievedBundle::default();
        let (goal, allow_raw_fallback) = match request.into_fields() {
            AnalyzeFields::EntityDossierBrief {
                entity_id,
                allow_raw_fallback,
            } => {
                self.gather_entity_dossier_brief(
                    raw_token,
                    &entity_id,
                    &table_map,
                    today,
                    &mut bundle,
                )
                .await?;
                let title = bundle
                    .retrieved_entries
                    .get(&entity_id)
                    .map(|e| e.title.clone())
                    .unwrap_or_else(|| entity_id.to_string());
                let goal = format!(
                    "Prepare a concise 1:1 dossier brief for `{title}` ({entity_id}), covering profile, field history, open triggers and context items, drift warnings, related table records, and recent notes."
                );
                (goal, allow_raw_fallback)
            }
            AnalyzeFields::BudgetVsActual {
                payments_table,
                budget_table,
                group_by_column,
                amount_column,
                budget_column,
                from_date,
                to_date,
                allow_raw_fallback,
            } => {
                self.gather_budget_vs_actual(
                    &payments_table,
                    &budget_table,
                    &group_by_column,
                    &amount_column,
                    &budget_column,
                    from_date,
                    to_date,
                    &mut bundle,
                )
                .await?;
                let goal = format!(
                    "Analyze budget vs. actual spending comparing `{payments_table}` (`{amount_column}`) against `{budget_table}` (`{budget_column}`) grouped by `{group_by_column}`."
                );
                (goal, allow_raw_fallback)
            }
            AnalyzeFields::SelfPatterns {
                from_date,
                to_date,
                include_tables,
                allow_raw_fallback,
            } => {
                self.gather_self_patterns(
                    from_date,
                    to_date,
                    &include_tables,
                    &table_map,
                    &mut bundle,
                )
                .await?;
                let goal = format!(
                    "Analyze personal patterns, reflections, trigger completion/dismissal rates, and activity logs from {from_date} to {to_date}."
                );
                (goal, allow_raw_fallback)
            }
        };

        self.synthesize_or_fallback(
            &runtime,
            LlmTask::Analyze,
            &goal,
            today,
            false,
            allow_raw_fallback,
            bundle,
        )
        .await
    }

    async fn execute_retrieval_plan(
        &self,
        plan: &RetrievalPlan,
        table_map: &BTreeMap<TableSlug, TableSchema>,
        as_of: NaiveDate,
        query_sensitive: bool,
        bundle: &mut RetrievedBundle,
    ) -> Result<(), ServerError> {
        for spec in &plan.table_queries {
            if !table_map.contains_key(&spec.from) {
                eprintln!(
                    "ask planner referenced unknown table `{}`; falling back to search",
                    spec.from
                );
                self.run_and_record_search(
                    spec.from.as_str(),
                    Vec::new(),
                    None,
                    5,
                    as_of,
                    query_sensitive,
                    bundle,
                )
                .await?;
                continue;
            }
            if let Err(err) = self
                .run_and_record_table_query(spec.clone(), table_map, bundle)
                .await
            {
                match err {
                    ServerError::Store(mnemosyne_store::StoreError::Table(table_err)) => {
                        eprintln!(
                            "ask planner produced invalid table query for `{}`: {table_err}",
                            spec.from
                        );
                    }
                    other => return Err(other),
                }
            }
        }

        for target in &plan.entity_dossiers {
            match self.resolve_lookup_entry_id(target).await? {
                Some(entry_id) => {
                    let dossier = self.memory.entity_dossier(&entry_id).await?;
                    let view = self.dossier_to_response(dossier).await?;
                    self.record_dossier(view, bundle);
                }
                None => {
                    let query_text = lookup_query_text(target);
                    self.run_and_record_search(
                        &query_text,
                        Vec::new(),
                        None,
                        5,
                        as_of,
                        query_sensitive,
                        bundle,
                    )
                    .await?;
                }
            }
        }

        for briefing_lookup in &plan.briefings {
            let entity_id = match &briefing_lookup.entity {
                Some(target) => self.resolve_lookup_entry_id(target).await?,
                None => None,
            };
            let scope = match briefing_lookup.scope {
                PlannerBriefingScope::Today => BriefingScope::Today,
                PlannerBriefingScope::Week => BriefingScope::Week,
                PlannerBriefingScope::Context => BriefingScope::Context,
            };
            let report = self
                .memory
                .get_briefing(entity_id.as_ref(), scope, Utc::now())
                .await?;
            self.record_briefing(report, table_map, bundle).await?;
        }

        for search_lookup in &plan.searches {
            let entry_types = search_lookup
                .entry_types
                .iter()
                .map(|et| et.as_str().to_owned())
                .collect();
            let limit = usize::from(search_lookup.limit.unwrap_or(10).clamp(1, 50));
            self.run_and_record_search(
                &search_lookup.query,
                entry_types,
                search_lookup.is_entity,
                limit,
                as_of,
                query_sensitive,
                bundle,
            )
            .await?;
        }

        Ok(())
    }

    async fn run_and_record_table_query(
        &self,
        spec: QuerySpec,
        table_map: &BTreeMap<TableSlug, TableSchema>,
        bundle: &mut RetrievedBundle,
    ) -> Result<TableQueryResponse, ServerError> {
        let mut query_sensitive = false;
        if let Some(schema) = table_map.get(&spec.from) {
            if schema.sensitive {
                query_sensitive = true;
            }
            bundle.register_table_schema(schema.clone());
        }
        for join in &spec.joins {
            if let Some(schema) = table_map.get(&join.table) {
                if schema.sensitive {
                    query_sensitive = true;
                }
                bundle.register_table_schema(schema.clone());
            }
        }

        let result = self.memory.query_tables(spec.clone()).await?;
        let response = TableQueryResponse {
            columns: result.columns,
            rows: result.rows,
        };
        bundle.summary.table_queries_run += 1;
        bundle.summary.table_rows_returned += response.rows.len();

        let mut row_lines = Vec::new();
        let mut saw_row_id = false;
        for row in &response.rows {
            if let Some(raw_id) = row.get("_row_id").and_then(Value::as_str)
                && let Ok(row_id) = RowId::new(raw_id)
            {
                saw_row_id = true;
                bundle.register_row(row_id.clone(), spec.from.clone(), None);
                row_lines.push(format!(
                    "[row:{row_id}] {}",
                    serde_json::to_string(row).unwrap_or_default()
                ));
            } else {
                row_lines.push(serde_json::to_string(row).unwrap_or_default());
            }
        }

        // If an aggregate or projection omitted `_row_id`, fetch contributing
        // `_row_id`s deterministically so the answer can cite exact rows.
        if !saw_row_id && !response.rows.is_empty() {
            let companion_spec = QuerySpec {
                from: spec.from.clone(),
                joins: spec.joins.clone(),
                filters: spec.filters.clone(),
                group_by: Vec::new(),
                select: vec![SelectExpr::Col {
                    column: ColumnRef {
                        table: Some(spec.from.clone()),
                        column: ColumnOrSystem::System(SystemColumn::RowId),
                    },
                    alias: None,
                }],
                order_by: Vec::new(),
                include_archived: spec.include_archived,
                limit: QueryLimit::new(MAX_COMPANION_ROW_CITATIONS).expect("valid limit"),
                offset: 0,
            };
            if let Ok(id_rows) = self.memory.query_tables(companion_spec).await {
                let mut contributing_tags = Vec::new();
                for id_row in &id_rows.rows {
                    if let Some(raw_id) = id_row.get("_row_id").and_then(Value::as_str)
                        && let Ok(row_id) = RowId::new(raw_id)
                    {
                        bundle.register_row(row_id.clone(), spec.from.clone(), None);
                        contributing_tags.push(format!("[row:{row_id}]"));
                    }
                }
                if !contributing_tags.is_empty() {
                    row_lines.push(format!(
                        "Contributing rows: {}",
                        contributing_tags.join(", ")
                    ));
                }
            }
        }

        bundle.prompt_sections.push(format!(
            "Table Query (`{}`):\n{}",
            spec.from,
            if row_lines.is_empty() {
                "(no rows)".to_owned()
            } else {
                row_lines.join("\n")
            }
        ));
        bundle.raw_results.table_results.push(RawTableQueryResult {
            spec,
            sensitive: query_sensitive,
            result: response.clone(),
        });
        Ok(response)
    }

    async fn resolve_lookup_entry_id(
        &self,
        target: &EntityLookup,
    ) -> Result<Option<EntryId>, ServerError> {
        match target {
            EntityLookup::EntryId(entry_id) => Ok(Some(entry_id.clone())),
            EntityLookup::Mention(mention) => {
                match self.memory.resolve_entity(mention, None).await? {
                    ResolveEntityOutcome::Exact { entity } => Ok(Some(entity.entry_id)),
                    ResolveEntityOutcome::Ambiguous { candidates } => {
                        Ok(candidates.into_iter().next().map(|c| c.entry_id))
                    }
                    ResolveEntityOutcome::NotFound => Ok(None),
                }
            }
            EntityLookup::Detailed {
                mention,
                entry_type,
            } => match self
                .memory
                .resolve_entity(mention, entry_type.as_ref())
                .await?
            {
                ResolveEntityOutcome::Exact { entity } => Ok(Some(entity.entry_id)),
                ResolveEntityOutcome::Ambiguous { candidates } => {
                    Ok(candidates.into_iter().next().map(|c| c.entry_id))
                }
                ResolveEntityOutcome::NotFound => Ok(None),
            },
        }
    }

    async fn dossier_to_response(
        &self,
        dossier: EntityDossier,
    ) -> Result<EntityDossierResponse, ServerError> {
        let entry =
            EntryView::from_record(dossier.entry, dossier.outgoing_links, dossier.backlinks);
        let mut backlinked_notes = Vec::with_capacity(dossier.backlinked_notes.len());
        for note in dossier.backlinked_notes {
            let detail = self.memory.get_entry_detail(&note.entry.entry_id).await?;
            backlinked_notes.push(crate::api_types::DossierBacklinkedNoteView {
                entry: EntryView::from_record(
                    detail.entry,
                    detail.outgoing_links,
                    detail.backlinks,
                ),
                link_kinds: note.link_kinds,
            });
        }
        let table_slices = dossier
            .table_slices
            .into_iter()
            .map(|slice| crate::api_types::DossierTableSliceView {
                table: slice.schema,
                rows: slice
                    .rows
                    .into_iter()
                    .map(crate::api_types::TableRowView::from)
                    .collect(),
            })
            .collect();
        Ok(EntityDossierResponse {
            entry,
            field_history: dossier.field_history,
            backlinked_notes,
            table_slices,
        })
    }

    fn record_dossier(&self, view: EntityDossierResponse, bundle: &mut RetrievedBundle) {
        bundle.summary.dossiers_loaded += 1;
        let mut lines = Vec::new();
        let entry_id = view.entry.entry_id.clone();
        lines.push(format!(
            "[entry:{entry_id}] {} ({}): {} | fields={} | body={}",
            view.entry.title,
            view.entry.entry_type,
            view.entry.status,
            serde_json::to_string(&view.entry.fields).unwrap_or_default(),
            view.entry.body.trim(),
        ));
        if view.entry.sensitive || view.entry.entry_type == "sensitive" {
            bundle.extra_sensitive = true;
        }
        bundle
            .citations
            .entry(format!("entry:{entry_id}"))
            .or_insert_with(|| Citation::Entry {
                id: entry_id.clone(),
                title: view.entry.title.clone(),
                entry_type: view.entry.entry_type.clone(),
            });

        for hist in &view.field_history {
            lines.push(format!(
                "  history: {}={} (from {:?} to {:?})",
                hist.field_name, hist.value, hist.valid_from, hist.valid_to
            ));
        }
        for note in &view.backlinked_notes {
            let note_id = note.entry.entry_id.clone();
            if note.entry.sensitive || note.entry.entry_type == "sensitive" {
                bundle.extra_sensitive = true;
            }
            bundle
                .citations
                .entry(format!("entry:{note_id}"))
                .or_insert_with(|| Citation::Entry {
                    id: note_id.clone(),
                    title: note.entry.title.clone(),
                    entry_type: note.entry.entry_type.clone(),
                });
            lines.push(format!(
                "  backlinked note [entry:{note_id}] {} ({}): {}",
                note.entry.title,
                note.entry.entry_type,
                note.entry.body.trim()
            ));
        }
        for slice in &view.table_slices {
            bundle.register_table_schema(slice.table.clone());
            for row in &slice.rows {
                bundle.register_row(row.row_id.clone(), slice.table.slug.clone(), None);
                lines.push(format!(
                    "  table `{}` [row:{}] {}",
                    slice.table.slug,
                    row.row_id,
                    serde_json::to_string(&row.cells).unwrap_or_default()
                ));
            }
        }
        bundle.prompt_sections.push(format!(
            "Entity Dossier (`{}`):\n{}",
            view.entry.title,
            lines.join("\n")
        ));
        bundle.raw_results.dossiers.push(view);
    }

    async fn record_briefing(
        &self,
        report: BriefingReport,
        table_map: &BTreeMap<TableSlug, TableSchema>,
        bundle: &mut RetrievedBundle,
    ) -> Result<(), ServerError> {
        bundle.summary.briefings_loaded += 1;

        for stale in &report.stale_entries {
            if stale.entry_type == "sensitive" {
                bundle.extra_sensitive = true;
            }
            if let Ok(entry) = self.memory.get_entry(&stale.entry_id).await {
                bundle.register_entry(entry);
            }
        }
        for trigger in report
            .due_triggers
            .iter()
            .chain(report.context_triggers.iter())
            .chain(report.drift_warnings.iter().map(|d| &d.trigger))
        {
            if let Some(ref lr) = trigger.linked_row
                && let Some(schema) = table_map.get(&lr.table)
            {
                bundle.register_table_schema(schema.clone());
            }
            match &trigger.condition {
                TriggerCondition::DataDateRelative { table, .. } => {
                    if let Some(schema) = table_map.get(table) {
                        bundle.register_table_schema(schema.clone());
                    }
                }
                TriggerCondition::DataThreshold { query, .. } => {
                    if let Some(schema) = table_map.get(&query.from) {
                        bundle.register_table_schema(schema.clone());
                    }
                    for join in &query.joins {
                        if let Some(schema) = table_map.get(&join.table) {
                            bundle.register_table_schema(schema.clone());
                        }
                    }
                }
                TriggerCondition::Drift { check_tables, .. } => {
                    for tbl in check_tables {
                        if let Some(schema) = table_map.get(tbl) {
                            bundle.register_table_schema(schema.clone());
                        }
                    }
                }
                _ => {}
            }
            for eid in &trigger.linked_entities {
                if let Ok(entry) = self.memory.get_entry(eid).await {
                    bundle.register_entry(entry);
                }
            }
            if let Some(ref eid) = trigger.context_entity_id
                && let Ok(entry) = self.memory.get_entry(eid).await
            {
                bundle.register_entry(entry);
            }
        }

        let summary_json = serde_json::to_string(&report).unwrap_or_default();
        bundle
            .prompt_sections
            .push(format!("Briefing ({:?}):\n{summary_json}", report.scope));
        bundle.raw_results.briefings.push(report);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_and_record_search(
        &self,
        query_text: &str,
        entry_types: Vec<String>,
        is_entity: Option<bool>,
        limit: usize,
        as_of: NaiveDate,
        query_sensitive: bool,
        bundle: &mut RetrievedBundle,
    ) -> Result<(), ServerError> {
        let runtime = self.runtime();
        let query_embedding =
            super::embed_text_with_router(&runtime.router, query_text, query_sensitive).await;
        let mut search_query = SearchQuery::new(query_text, as_of);
        search_query.query_embedding = query_embedding;
        search_query.entry_types = entry_types;
        search_query.is_entity = is_entity;
        search_query.limit = limit;

        let hits = self.memory.search(&search_query).await?;
        bundle.summary.searches_run += 1;
        bundle.summary.search_hits_returned += hits.len();

        let mut lines = Vec::new();
        let mut hit_views = Vec::with_capacity(hits.len());
        for hit in hits {
            if hit.sensitive || hit.entry_type == "sensitive" {
                bundle.extra_sensitive = true;
            }
            if let Ok(entry) = self.memory.get_entry(&hit.entry_id).await {
                lines.push(format!(
                    "[entry:{}] {} ({}): {}",
                    entry.entry_id,
                    entry.title,
                    entry.entry_type,
                    entry.body.trim()
                ));
                bundle.register_entry(entry);
            }
            hit_views.push(SearchHitView {
                entry_id: hit.entry_id,
                slug: hit.slug,
                entry_type: hit.entry_type,
                is_entity: hit.is_entity,
                title: hit.title,
                status: hit.status,
                stale_after: hit.stale_after,
                snippet: hit.snippet,
                score: hit.score,
            });
        }

        bundle.prompt_sections.push(format!(
            "Search (`{query_text}`):\n{}",
            if lines.is_empty() {
                "(no hits)".to_owned()
            } else {
                lines.join("\n")
            }
        ));
        bundle.raw_results.searches.push(hit_views);
        Ok(())
    }

    async fn gather_entity_dossier_brief(
        &self,
        raw_token: Option<&str>,
        entity_id: &EntryId,
        table_map: &BTreeMap<TableSlug, TableSchema>,
        today: NaiveDate,
        bundle: &mut RetrievedBundle,
    ) -> Result<(), ServerError> {
        let dossier = self.entity_dossier(raw_token, entity_id).await?;
        let entity_record = self.memory.get_entry(entity_id).await?;
        let entity_title = entity_record.title.clone();
        bundle.register_entry(entity_record);
        for note in &dossier.backlinked_notes {
            if let Ok(rec) = self.memory.get_entry(&note.entry.entry_id).await {
                bundle.register_entry(rec);
            }
        }
        self.record_dossier(dossier, bundle);

        let briefing = self
            .memory
            .get_briefing(Some(entity_id), BriefingScope::Context, Utc::now())
            .await?;
        self.record_briefing(briefing, table_map, bundle).await?;

        // Also include recent search-matched notes mentioning the entity.
        let search_hits = self
            .memory
            .search(&SearchQuery::new(entity_title.clone(), today))
            .await?;
        let mut recent_notes = Vec::new();
        for hit in search_hits.into_iter().take(10) {
            if &hit.entry_id == entity_id || bundle.retrieved_entries.contains_key(&hit.entry_id) {
                continue;
            }
            if hit.sensitive || hit.entry_type == "sensitive" {
                bundle.extra_sensitive = true;
            }
            let detail = self.memory.get_entry_detail(&hit.entry_id).await?;
            let entry_view = EntryView::from_record(
                detail.entry.clone(),
                detail.outgoing_links,
                detail.backlinks,
            );
            recent_notes.push(format!(
                "[entry:{}] {} ({}): {}",
                detail.entry.entry_id,
                detail.entry.title,
                detail.entry.entry_type,
                detail.entry.body.trim()
            ));
            bundle.register_entry(detail.entry);
            bundle.raw_results.entries.push(entry_view);
            bundle.summary.entries_loaded += 1;
        }
        if !recent_notes.is_empty() {
            bundle.prompt_sections.push(format!(
                "Recent Mentioning Notes:\n{}",
                recent_notes.join("\n")
            ));
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn gather_budget_vs_actual(
        &self,
        payments_table: &TableSlug,
        budget_table: &TableSlug,
        group_by_column: &ColumnName,
        amount_column: &ColumnName,
        budget_column: &ColumnName,
        from_date: Option<NaiveDate>,
        to_date: Option<NaiveDate>,
        bundle: &mut RetrievedBundle,
    ) -> Result<(), ServerError> {
        let payments_record = self.memory.get_table(payments_table).await?;
        let budget_record = self.memory.get_table(budget_table).await?;
        let payments_schema = payments_record.schema;
        let budget_schema = budget_record.schema;

        let amount_def = payments_schema.column(amount_column).ok_or_else(|| {
            ServerError::BadRequest(format!(
                "column `{amount_column}` does not exist on table `{payments_table}`"
            ))
        })?;
        if !amount_def.column_type.is_numeric() {
            return Err(ServerError::BadRequest(format!(
                "column `{amount_column}` on `{payments_table}` must be numeric"
            )));
        }
        let budget_def = budget_schema.column(budget_column).ok_or_else(|| {
            ServerError::BadRequest(format!(
                "column `{budget_column}` does not exist on table `{budget_table}`"
            ))
        })?;
        if !budget_def.column_type.is_numeric() {
            return Err(ServerError::BadRequest(format!(
                "column `{budget_column}` on `{budget_table}` must be numeric"
            )));
        }
        if budget_schema.column(group_by_column).is_none() {
            return Err(ServerError::BadRequest(format!(
                "group_by column `{group_by_column}` does not exist on `{budget_table}`"
            )));
        }

        let table_map = BTreeMap::from([
            (payments_schema.slug.clone(), payments_schema.clone()),
            (budget_schema.slug.clone(), budget_schema.clone()),
        ]);

        // 1. Exact SQL aggregation over budget_table.
        let budget_alias = ColumnName::new("budgeted").expect("valid alias");
        let budget_spec = QuerySpec {
            from: budget_table.clone(),
            joins: Vec::new(),
            filters: Vec::new(),
            group_by: vec![ColumnRef {
                table: Some(budget_table.clone()),
                column: ColumnOrSystem::User(group_by_column.clone()),
            }],
            select: vec![
                SelectExpr::Col {
                    column: ColumnRef {
                        table: Some(budget_table.clone()),
                        column: ColumnOrSystem::User(group_by_column.clone()),
                    },
                    alias: None,
                },
                SelectExpr::Sum {
                    column: ColumnRef {
                        table: Some(budget_table.clone()),
                        column: ColumnOrSystem::User(budget_column.clone()),
                    },
                    alias: Some(budget_alias.clone()),
                },
            ],
            order_by: Vec::new(),
            include_archived: false,
            limit: QueryLimit::new(500).expect("valid limit"),
            offset: 0,
        };
        let budget_res = self
            .run_and_record_table_query(budget_spec, &table_map, bundle)
            .await?;

        // 2. Exact SQL aggregation over payments_table (direct column or via RowRef join).
        let actual_alias = ColumnName::new("actual").expect("valid alias");
        let payments_filters = build_date_filters(&payments_schema, from_date, to_date);
        let payments_spec = if payments_schema.column(group_by_column).is_some() {
            QuerySpec {
                from: payments_table.clone(),
                joins: Vec::new(),
                filters: payments_filters,
                group_by: vec![ColumnRef {
                    table: Some(payments_table.clone()),
                    column: ColumnOrSystem::User(group_by_column.clone()),
                }],
                select: vec![
                    SelectExpr::Col {
                        column: ColumnRef {
                            table: Some(payments_table.clone()),
                            column: ColumnOrSystem::User(group_by_column.clone()),
                        },
                        alias: None,
                    },
                    SelectExpr::Sum {
                        column: ColumnRef {
                            table: Some(payments_table.clone()),
                            column: ColumnOrSystem::User(amount_column.clone()),
                        },
                        alias: Some(actual_alias.clone()),
                    },
                ],
                order_by: Vec::new(),
                include_archived: false,
                limit: QueryLimit::new(500).expect("valid limit"),
                offset: 0,
            }
        } else if let Some(row_ref_col) = payments_schema.columns.iter().find(|col| {
            matches!(&col.column_type, ColumnType::RowRef { target_table } if target_table == budget_table)
        }) {
            QuerySpec {
                from: payments_table.clone(),
                joins: vec![JoinSpec {
                    kind: JoinKind::Inner,
                    table: budget_table.clone(),
                    alias: None,
                    on_left: ColumnRef {
                        table: Some(payments_table.clone()),
                        column: ColumnOrSystem::User(row_ref_col.name.clone()),
                    },
                    on_right: ColumnRef {
                        table: Some(budget_table.clone()),
                        column: ColumnOrSystem::System(SystemColumn::RowId),
                    },
                }],
                filters: payments_filters,
                group_by: vec![ColumnRef {
                    table: Some(budget_table.clone()),
                    column: ColumnOrSystem::User(group_by_column.clone()),
                }],
                select: vec![
                    SelectExpr::Col {
                        column: ColumnRef {
                            table: Some(budget_table.clone()),
                            column: ColumnOrSystem::User(group_by_column.clone()),
                        },
                        alias: None,
                    },
                    SelectExpr::Sum {
                        column: ColumnRef {
                            table: Some(payments_table.clone()),
                            column: ColumnOrSystem::User(amount_column.clone()),
                        },
                        alias: Some(actual_alias.clone()),
                    },
                ],
                order_by: Vec::new(),
                include_archived: false,
                limit: QueryLimit::new(500).expect("valid limit"),
                offset: 0,
            }
        } else {
            return Err(ServerError::BadRequest(format!(
                "`{payments_table}` has neither `{group_by_column}` nor a `row_ref` column to `{budget_table}`"
            )));
        };
        let payments_res = self
            .run_and_record_table_query(payments_spec, &table_map, bundle)
            .await?;

        // 3. Deterministic group comparison summary.
        let mut by_group: BTreeMap<String, (f64, f64)> = BTreeMap::new();
        for row in &budget_res.rows {
            let group_key = json_group_key(row.get(group_by_column.as_str()));
            let budgeted = json_number(row.get("budgeted"));
            by_group.entry(group_key).or_insert((0.0, 0.0)).0 += budgeted;
        }
        for row in &payments_res.rows {
            let group_key = json_group_key(row.get(group_by_column.as_str()));
            let actual = json_number(row.get("actual"));
            by_group.entry(group_key).or_insert((0.0, 0.0)).1 += actual;
        }
        let comparison: Vec<Value> = by_group
            .into_iter()
            .map(|(group, (budgeted, actual))| {
                let variance = budgeted - actual;
                json!({
                    "group": group,
                    "budgeted": budgeted,
                    "actual": actual,
                    "variance": variance,
                    "over_budget": actual > budgeted,
                })
            })
            .collect();
        bundle.prompt_sections.push(format!(
            "Deterministic Budget vs Actual Comparison:\n{}",
            serde_json::to_string_pretty(&comparison).unwrap_or_default()
        ));
        bundle
            .raw_results
            .extra
            .insert("budget_vs_actual".to_owned(), Value::Array(comparison));

        Ok(())
    }

    async fn gather_self_patterns(
        &self,
        from_date: NaiveDate,
        to_date: NaiveDate,
        include_tables: &[TableSlug],
        table_map: &BTreeMap<TableSlug, TableSchema>,
        bundle: &mut RetrievedBundle,
    ) -> Result<(), ServerError> {
        let entries = self
            .memory
            .list_entries_in_date_range(from_date, to_date, MAX_PATTERN_ENTRIES)
            .await?;
        let mut entry_lines = Vec::new();
        for entry in entries {
            let detail = self.memory.get_entry_detail(&entry.entry_id).await?;
            let view = EntryView::from_record(
                detail.entry.clone(),
                detail.outgoing_links,
                detail.backlinks,
            );
            entry_lines.push(format!(
                "[entry:{}] {} ({}, created {}): {}",
                entry.entry_id,
                entry.title,
                entry.entry_type,
                entry.created_at.date_naive(),
                entry.body.trim()
            ));
            bundle.register_entry(detail.entry);
            bundle.raw_results.entries.push(view);
            bundle.summary.entries_loaded += 1;
        }
        bundle.prompt_sections.push(format!(
            "Dated Entries & Reflections ({from_date} to {to_date}):\n{}",
            if entry_lines.is_empty() {
                "(none)".to_owned()
            } else {
                entry_lines.join("\n")
            }
        ));

        let trigger_stats = self
            .memory
            .trigger_stats_in_range(from_date, to_date)
            .await?;
        for trigger in &trigger_stats.triggers {
            if let Some(ref lr) = trigger.linked_row
                && let Some(schema) = table_map.get(&lr.table)
            {
                bundle.register_table_schema(schema.clone());
            }
            for eid in &trigger.linked_entities {
                if let Ok(entry) = self.memory.get_entry(eid).await {
                    bundle.register_entry(entry);
                }
            }
            if let Some(ref eid) = trigger.context_entity_id
                && let Ok(entry) = self.memory.get_entry(eid).await
            {
                bundle.register_entry(entry);
            }
        }
        let stats_value = serde_json::to_value(&trigger_stats).unwrap_or(Value::Null);
        bundle.prompt_sections.push(format!(
            "Trigger Completion & Dismissal Stats:\n{}",
            serde_json::to_string_pretty(&stats_value).unwrap_or_default()
        ));
        bundle
            .raw_results
            .extra
            .insert("trigger_stats".to_owned(), stats_value);

        for slug in include_tables {
            let record = self.memory.get_table(slug).await?;
            let schema = record.schema;
            let filters = build_date_filters(&schema, Some(from_date), Some(to_date));
            let spec = QuerySpec {
                from: slug.clone(),
                joins: Vec::new(),
                filters,
                group_by: Vec::new(),
                select: Vec::new(),
                order_by: Vec::new(),
                include_archived: false,
                limit: QueryLimit::new(500).expect("valid limit"),
                offset: 0,
            };
            let local_map = BTreeMap::from([(schema.slug.clone(), schema)]);
            self.run_and_record_table_query(spec, &local_map, bundle)
                .await?;
        }

        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn synthesize_or_fallback(
        &self,
        runtime: &super::Runtime,
        task: LlmTask,
        goal: &str,
        today: NaiveDate,
        query_sensitive: bool,
        allow_raw_fallback: bool,
        bundle: RetrievedBundle,
    ) -> Result<WorldAnalysisResponse, ServerError> {
        let sensitive_data_touched = bundle.is_sensitive() || query_sensitive;
        let all_citations = bundle.all_citations();
        let model = match runtime.router.chat_for(task, sensitive_data_touched) {
            Ok(model) => model,
            Err(LlmError::SensitiveModelRequired) => {
                if allow_raw_fallback {
                    return Ok(WorldAnalysisResponse {
                        answer: None,
                        citations: all_citations,
                        retrieval_summary: bundle.summary,
                        sensitive_data_touched: true,
                        synthesis_skipped_reason: Some("sensitive_model_required".to_owned()),
                        raw_results: bundle.raw_results,
                    });
                }
                return Err(ServerError::SensitiveModelRequired(format!(
                    "retrieved sensitive data requires a configured `allow_sensitive: true` model on the `{task}` route"
                )));
            }
            Err(err) => return Err(err.into()),
        };

        let retrieved_data = if bundle.prompt_sections.is_empty() {
            "(no data retrieved)".to_owned()
        } else {
            bundle.prompt_sections.join("\n\n")
        };
        let request = synthesize_request(&SynthesisContext {
            goal,
            today,
            retrieved_data: &retrieved_data,
            instructions: runtime.settings.instructions.assistant.as_deref(),
        });
        let reply = model.complete(&request).await?;
        let parsed = parse_synthesis_answer(&reply.text)?;
        let citations = filter_verified_citations(
            &parsed.answer,
            parsed.cited_ids.as_deref(),
            &bundle.citations,
        );

        Ok(WorldAnalysisResponse {
            answer: Some(parsed.answer),
            citations,
            retrieval_summary: bundle.summary,
            sensitive_data_touched,
            synthesis_skipped_reason: None,
            raw_results: bundle.raw_results,
        })
    }
}

fn build_planner_request(
    catalog: &EntryTypeCatalog,
    tables: &[&TableSchema],
    today: NaiveDate,
    as_of: Option<NaiveDate>,
    question: &str,
    instructions: Option<&str>,
) -> mnemosyne_llm::ChatRequest {
    let tracked_lists: Vec<Vec<&str>> = catalog
        .types()
        .iter()
        .map(|t| t.tracked_fields.iter().map(|f| f.name.as_str()).collect())
        .collect();
    let entity_types: Vec<CaptureEntityType<'_>> = catalog
        .types()
        .iter()
        .zip(tracked_lists.iter())
        .map(|(t, tracked)| CaptureEntityType {
            name: t.name.as_str(),
            description: t.description.as_str(),
            identifiable: t.identifiable,
            tracked_fields: tracked.as_slice(),
        })
        .collect();

    let col_type_strings: Vec<Vec<String>> = tables
        .iter()
        .map(|schema| {
            schema
                .columns
                .iter()
                .map(|col| format!("{:?}", col.column_type))
                .collect()
        })
        .collect();
    let planner_tables: Vec<PlannerTable<'_>> = tables
        .iter()
        .zip(col_type_strings.iter())
        .map(|(schema, types)| PlannerTable {
            slug: schema.slug.as_str(),
            title: schema.title.as_str(),
            description: schema.description.as_str(),
            sensitive: schema.sensitive,
            columns: schema
                .columns
                .iter()
                .zip(types.iter())
                .map(|(col, type_str)| CaptureTableColumn {
                    name: col.name.as_str(),
                    column_type: type_str.clone(),
                    required: col.required && !col.deprecated,
                    description: col.description.as_deref(),
                })
                .collect(),
        })
        .collect();

    plan_retrieval_request(&PlannerContext {
        entity_types: &entity_types,
        tables: &planner_tables,
        today,
        as_of,
        question,
        instructions,
    })
}

fn lookup_query_text(lookup: &EntityLookup) -> String {
    match lookup {
        EntityLookup::EntryId(id) => id.to_string(),
        EntityLookup::Mention(m) => m.clone(),
        EntityLookup::Detailed { mention, .. } => mention.clone(),
    }
}

fn build_date_filters(
    schema: &TableSchema,
    from_date: Option<NaiveDate>,
    to_date: Option<NaiveDate>,
) -> Vec<FilterSpec> {
    if from_date.is_none() && to_date.is_none() {
        return Vec::new();
    }
    let preferred_date_col = [
        "date",
        "paid_on",
        "payment_date",
        "logged_on",
        "occurred_on",
    ]
    .into_iter()
    .find_map(|name| {
        schema
            .columns
            .iter()
            .find(|col| col.name.as_str() == name && matches!(col.column_type, ColumnType::Date))
    })
    .or_else(|| {
        schema
            .columns
            .iter()
            .find(|col| matches!(col.column_type, ColumnType::Date))
    });

    let mut filters = Vec::new();
    if let Some(date_col) = preferred_date_col {
        let col_ref = ColumnRef {
            table: Some(schema.slug.clone()),
            column: ColumnOrSystem::User(date_col.name.clone()),
        };
        if let Some(from) = from_date {
            filters.push(FilterSpec::Gte {
                column: col_ref.clone(),
                value: Value::String(from.format("%Y-%m-%d").to_string()),
            });
        }
        if let Some(to) = to_date {
            filters.push(FilterSpec::Lte {
                column: col_ref,
                value: Value::String(to.format("%Y-%m-%d").to_string()),
            });
        }
    } else {
        let col_ref = ColumnRef {
            table: Some(schema.slug.clone()),
            column: ColumnOrSystem::System(SystemColumn::CreatedAt),
        };
        if let Some(from) = from_date {
            filters.push(FilterSpec::Gte {
                column: col_ref.clone(),
                value: Value::String(format!("{from}T00:00:00Z")),
            });
        }
        if let Some(to) = to_date {
            filters.push(FilterSpec::Lte {
                column: col_ref,
                value: Value::String(format!("{to}T23:59:59Z")),
            });
        }
    }
    filters
}

fn json_group_key(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => "(null)".to_owned(),
        Some(other) => other.to_string(),
    }
}

fn json_number(value: Option<&Value>) -> f64 {
    match value {
        Some(Value::Number(num)) => num.as_f64().unwrap_or(0.0),
        Some(Value::Object(obj)) => obj.get("amount").and_then(Value::as_f64).unwrap_or(0.0),
        _ => 0.0,
    }
}

/// Validates model-returned citation IDs strictly against retrieved records,
/// also matching inline `[row:...]` and `[entry:...]` tags in `answer`.
fn filter_verified_citations(
    answer: &str,
    cited_ids: Option<&[String]>,
    verified: &BTreeMap<String, Citation>,
) -> Vec<Citation> {
    let mut keys: BTreeSet<String> = BTreeSet::new();

    if let Some(ids) = cited_ids {
        for raw in ids {
            let trimmed = raw.trim().trim_matches(|ch| ch == '[' || ch == ']');
            if verified.contains_key(trimmed) {
                keys.insert(trimmed.to_owned());
            } else if trimmed.starts_with("row_") {
                let prefixed = format!("row:{trimmed}");
                if verified.contains_key(&prefixed) {
                    keys.insert(prefixed);
                }
            } else if trimmed.starts_with("ent_") {
                let prefixed = format!("entry:{trimmed}");
                if verified.contains_key(&prefixed) {
                    keys.insert(prefixed);
                }
            }
        }
    }

    for prefix in ["[row:", "[entry:"] {
        let mut cursor = answer;
        while let Some(start) = cursor.find(prefix) {
            let after_bracket = &cursor[start + 1..];
            if let Some(end) = after_bracket.find(']') {
                let tag = &after_bracket[..end];
                if verified.contains_key(tag) {
                    keys.insert(tag.to_owned());
                }
                cursor = &after_bracket[end + 1..];
            } else {
                break;
            }
        }
    }

    // If the model omitted `cited_ids` and didn't include inline tags,
    // preserve provenance from the verified retrieved set.
    if keys.is_empty() && cited_ids.is_none() {
        return verified.values().cloned().collect();
    }

    keys.into_iter()
        .filter_map(|k| verified.get(&k).cloned())
        .collect()
}

#[cfg(test)]
mod tests {
    use chrono::Utc;
    use mnemosyne_core::{ClaimAttribution, EntryTypeName, LifecycleStatus};
    use mnemosyne_tables::{
        ColumnDef, ColumnName, TableReviewPolicy, TableSchemaFields, TableStatus,
    };

    use super::*;

    fn sample_table(slug: &str, sensitive: bool) -> TableSchema {
        TableSchema::from_fields(TableSchemaFields {
            slug: TableSlug::new(slug).unwrap(),
            title: mnemosyne_core::Line::new("Sample").unwrap(),
            description: String::new(),
            sensitive,
            review_policy: TableReviewPolicy::PendingReview,
            columns: vec![ColumnDef {
                name: ColumnName::new("note").unwrap(),
                column_type: ColumnType::Text,
                required: false,
                default_value: None,
                description: None,
                deprecated: false,
            }],
            status: TableStatus::Active,
        })
        .unwrap()
    }

    fn sample_entry(entry_type: &str, sensitive: bool) -> EntryRecord {
        EntryRecord {
            entry_id: EntryId::from_parts(1_735_000_000_000, [0x11; 10]),
            slug: None,
            entry_type: EntryTypeName::new(entry_type).unwrap(),
            is_entity: false,
            title: "Test".to_owned(),
            status: LifecycleStatus::Active,
            sensitive,
            attribution: ClaimAttribution::StatedByOwner,
            author: None,
            stale_after: None,
            fields: BTreeMap::new(),
            sources: Vec::new(),
            aliases: Vec::new(),
            body: String::new(),
            token_count: 1,
            merged_into: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    #[test]
    fn is_sensitive_data_present_checks_tables_and_entries() {
        let non_sens_tbl = sample_table("payments", false);
        let sens_tbl = sample_table("salary-history", true);
        let non_sens_entry = sample_entry("decision", false);
        let sens_flag_entry = sample_entry("person", true);
        let sens_type_entry = sample_entry("sensitive", false);

        assert!(!is_sensitive_data_present(
            &[&non_sens_tbl],
            &[&non_sens_entry]
        ));
        assert!(is_sensitive_data_present(&[&sens_tbl], &[&non_sens_entry]));
        assert!(is_sensitive_data_present(
            &[&non_sens_tbl],
            &[&sens_flag_entry]
        ));
        assert!(is_sensitive_data_present(
            &[&non_sens_tbl],
            &[&sens_type_entry]
        ));
    }

    #[test]
    fn filter_verified_citations_rejects_forged_ids() {
        let real_row = RowId::from_parts(1_735_000_000_000, [0x01; 10]);
        let fake_row = RowId::from_parts(1_735_000_000_000, [0x02; 10]);
        let table = TableSlug::new("renovation-payments").unwrap();
        let mut verified = BTreeMap::new();
        verified.insert(
            format!("row:{real_row}"),
            Citation::Row {
                id: real_row.clone(),
                table: table.clone(),
                label: None,
            },
        );

        let cited = vec![format!("row:{real_row}"), format!("row:{fake_row}")];
        let result = filter_verified_citations(
            &format!("Paid $100 [row:{real_row}] [row:{fake_row}]."),
            Some(&cited),
            &verified,
        );
        assert_eq!(result.len(), 1);
        assert!(matches!(&result[0], Citation::Row { id, .. } if id == &real_row));
    }
}
